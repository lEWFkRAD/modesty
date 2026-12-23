#!/usr/bin/env python3
"""Self-healing Procedural Macro Memory ("Ghosthand Muscle Memory").

Caches verified semantic action sequences (AT-SPI target_text clicks, keys,
hotkeys, typing, scroll) keyed by `(workspace, active_app, normalized_goal)`.
Replays matching goals in <15ms (0 VLM calls) and automatically invalidates +
falls back to the streaming VLM reflex loop if any step fails or UI drifts.
"""
from __future__ import annotations

import json
import os
import re
import threading
import time
from pathlib import Path
from typing import Any

# Tests must set GHOSTHAND_MACROS_FILE, or they share (and clear) the live file.
DEFAULT_MACROS_PATH = Path(os.environ.get("GHOSTHAND_MACROS_FILE") or Path.home() / ".modesty" / "ghosthand_macros.json")
_PORTABLE_ACTIONS = {"type", "key", "hotkey", "scroll", "sleep"}
_CLICK_ACTIONS = {"click", "double_click", "right_click"}


def normalize_goal(goal: str) -> str:
    s = re.sub(r"[^a-z0-9\s]+", " ", (goal or "").lower())
    return re.sub(r"\s+", " ", s).strip()


def normalize_app(app_name: str | None) -> str:
    s = re.sub(r"[^a-z0-9]+", "", (app_name or "any").lower())
    return s[:32] or "any"


def extract_portable_steps(raw_steps: list[dict[str, Any]]) -> list[dict[str, Any]] | None:
    """Convert executed action payloads into window-position-independent portable steps.

    Returns None if any click lacks a semantic `target_text` (raw-pixel clicks are too
    brittle across window moves to replay blindly without vision).
    """
    if not raw_steps or len(raw_steps) > 10:
        return None
    out: list[dict[str, Any]] = []
    for st in raw_steps:
        if not isinstance(st, dict):
            return None
        act = str(st.get("action") or "").strip().lower()
        if act in _CLICK_ACTIONS:
            lbl = str(st.get("target_text") or "").strip()
            if not lbl:
                return None
            out.append({"action": act, "target_text": lbl, "instruction": f"{act} {lbl}"})
        elif act in _PORTABLE_ACTIONS:
            clean = {"action": act}
            for k in ("text", "key", "keys", "ticks", "ms"):
                if k in st:
                    clean[k] = st[k]
            out.append(clean)
        else:
            return None
    return out


class MacroMemory:
    """Thread-safe persisted procedural macro store with LRU eviction."""

    def __init__(self, path: Path | str = DEFAULT_MACROS_PATH, max_entries: int = 128) -> None:
        self.path = Path(path)
        self.max_entries = max(8, int(max_entries))
        self._lock = threading.Lock()
        self._entries: dict[str, dict[str, Any]] = {}
        self.hits: int = 0
        self.invalidations: int = 0
        self._load()

    @staticmethod
    def make_key(workspace: str, app_name: str | None, goal: str) -> str:
        ws = (workspace or "ghost").lower()
        return f"{ws}|{normalize_app(app_name)}|{normalize_goal(goal)}"

    def _load(self) -> None:
        try:
            if self.path.is_file():
                data = json.loads(self.path.read_text(encoding="utf-8"))
                if isinstance(data, dict) and isinstance(data.get("entries"), dict):
                    self._entries = data["entries"]
        except Exception:
            self._entries = {}

    def _save_locked(self) -> None:
        try:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            tmp = self.path.with_suffix(".tmp")
            tmp.write_text(json.dumps({"v": 1, "entries": self._entries}, indent=2), encoding="utf-8")
            tmp.replace(self.path)
        except Exception:
            pass

    def lookup(self, workspace: str, app_name: str | None, goal: str) -> list[dict[str, Any]] | None:
        g = normalize_goal(goal)
        if not g:
            return None
        key = self.make_key(workspace, app_name, g)
        with self._lock:
            rec = self._entries.get(key)
            if rec is None:
                return None
            rec["hits"] = int(rec.get("hits") or 0) + 1
            rec["last_used"] = time.time()
            self.hits += 1
            return [dict(s) for s in (rec.get("steps") or [])]

    def record(self, workspace: str, app_name: str | None, goal: str, raw_steps: list[dict[str, Any]]) -> bool:
        g = normalize_goal(goal)
        if not g:
            return False
        portable = extract_portable_steps(raw_steps)
        if not portable:
            return False
        key = self.make_key(workspace, app_name, g)
        now = time.time()
        with self._lock:
            self._entries[key] = {
                "goal": g,
                "workspace": (workspace or "ghost").lower(),
                "app": normalize_app(app_name),
                "steps": portable,
                "created_at": now,
                "last_used": now,
                "hits": int((self._entries.get(key) or {}).get("hits") or 0),
            }
            if len(self._entries) > self.max_entries:
                oldest = sorted(self._entries.items(), key=lambda kv: float(kv[1].get("last_used") or 0.0))
                for k, _ in oldest[: len(self._entries) - self.max_entries]:
                    self._entries.pop(k, None)
            self._save_locked()
        return True

    def invalidate(self, workspace: str, app_name: str | None, goal: str) -> bool:
        key = self.make_key(workspace, app_name, goal)
        with self._lock:
            removed = self._entries.pop(key, None) is not None
            if removed:
                self.invalidations += 1
                self._save_locked()
            return removed

    def clear(self) -> int:
        with self._lock:
            n = len(self._entries)
            self._entries.clear()
            self._save_locked()
            return n

    def summary(self) -> dict[str, Any]:
        with self._lock:
            return {
                "count": len(self._entries),
                "hits": self.hits,
                "invalidations": self.invalidations,
            }
