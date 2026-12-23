#!/usr/bin/env python3
"""Named voice routines: "Ghosthand, remember this as morning setup", later "Ghosthand, morning setup".

A routine keeps the commands as they were spoken, not where they clicked. Replaying sends each
one down the normal voice path, so every guard that applies to a spoken command applies here too.
"""
from __future__ import annotations

import difflib
import json
import os
import re
import threading
import time
from pathlib import Path
from typing import Any

MAX_STEPS = 12
MAX_ROUTINES = 64

_NUMBERS = {"two": 2, "three": 3, "four": 4, "five": 5, "six": 6, "seven": 7, "eight": 8, "nine": 9, "ten": 10}
_SAVE_RE = re.compile(
    r"^remember\s+(?:this|that|these|those|it|what\s+i(?:\s+just)?\s+did|"
    r"(?:the\s+|my\s+)?last\s+(?:(?P<n>\d+|" + "|".join(_NUMBERS) + r")\s*)?(?P<one>command|step|thing)?s?)"
    r"\s+(?:as|is)\s+(?P<name>.+)$",
    re.IGNORECASE,
)
_LIST_RE = re.compile(
    r"^(?:list|show|tell\s+me|what\s+are|what)\s+(?:me\s+)?(?:my\s+|all\s+my\s+|the\s+)?routines(?:\s+(?:do\s+i\s+have|are\s+there))?$",
    re.IGNORECASE,
)
_RUN_PREFIX_RE = re.compile(r"^(?:run|do|start|play|begin)\s+", re.IGNORECASE)
_FORGET_RE = re.compile(r"^(?:forget|delete|remove)\s+(?P<name>.+)$", re.IGNORECASE)
# A name that starts like a command would hide that command.
_COMMAND_WORDS = frozenset(
    "click press tap hit open close type write dictate select choose scroll copy paste undo redo save stop cancel "
    "abort halt escape enter double right page forget remember delete remove list run do start play begin focus "
    "switch show highlight point what where read explain describe in on hands hud gaze".split()
)


def clean_name(name: str) -> str:
    s = re.sub(r"[^a-z0-9' ]+", " ", (name or "").lower())
    s = re.sub(r"\s+", " ", s).strip()
    s = re.sub(r"^(?:my|the|a|an)\s+", "", s)
    s = re.sub(r"^routine\s+(?:called|named)\s+", "", s)
    return re.sub(r"\s+routine$", "", s)


def _squash(name: str) -> str:
    return re.sub(r"[^a-z0-9]+", "", clean_name(name))


def name_problem(name: str) -> str | None:
    """Why `name` can't be used, in words to say aloud."""
    n = clean_name(name)
    words = n.split()
    if len(_squash(n)) < 4 or len(words) > 6:
        return "Please pick a name of one to six words."
    if words[0] in _COMMAND_WORDS:
        return f"A name can't start with {words[0]}, because that's a command."
    return None


def parse_save(cmd: str) -> tuple[str, int | None] | None:
    """"remember the last two as x" -> ("x", 2). The count is None for "remember this as x"."""
    m = _SAVE_RE.match((cmd or "").strip(" .!?"))
    if not m:
        return None
    n = (m.group("n") or "").lower()
    count = _NUMBERS.get(n) or (int(n) if n.isdigit() else None)
    if count is None and m.group("one") and not re.search(r"(?:command|step|thing)s\b", cmd, re.IGNORECASE):
        count = 1
    return clean_name(m.group("name")), count


def is_list_request(cmd: str) -> bool:
    return bool(_LIST_RE.match((cmd or "").strip(" .!?")))


class RoutineStore:
    """Routines on disk, readable only by their owner because steps can hold typed text."""

    def __init__(self, path: Path | str | None = None) -> None:
        default = os.environ.get("GHOSTHAND_ROUTINES_FILE") or Path.home() / ".modesty" / "ghosthand_routines.json"
        self.path = Path(path or default)
        self._lock = threading.Lock()
        self._items: dict[str, dict[str, Any]] = {}
        self.error: str | None = None
        try:
            data = json.loads(self.path.read_text(encoding="utf-8"))
            self._items = {k: v for k, v in data["routines"].items() if isinstance(v.get("steps"), list)}
        except FileNotFoundError:
            pass
        except (OSError, ValueError, KeyError, AttributeError, TypeError) as err:
            self.error = f"could not read {self.path}: {err}"  # never overwrite a file we could not read

    def _save_locked(self, items: dict[str, dict[str, Any]]) -> None:
        if self.error:
            raise OSError(self.error)
        self.path.parent.mkdir(parents=True, exist_ok=True)
        tmp = self.path.with_suffix(".tmp")
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump({"v": 1, "routines": items}, fh, indent=2)
        tmp.replace(self.path)
        self._items = items

    def put(self, name: str, steps: list[dict[str, Any]]) -> bool:
        """Save a routine. Returns True if it replaced one with the same name."""
        key = _squash(name)
        with self._lock:
            replaced = key in self._items
            if not replaced and len(self._items) >= MAX_ROUTINES:
                raise OSError("too many routines")
            self._save_locked({**self._items, key: {"name": clean_name(name), "steps": steps, "saved_at": time.time()}})
            return replaced

    def delete(self, name: str) -> bool:
        key = _squash(name)
        with self._lock:
            if key not in self._items:
                return False
            self._save_locked({k: v for k, v in self._items.items() if k != key})
            return True

    def names(self) -> list[str]:
        with self._lock:
            return [v["name"] for v in self._items.values()]

    def has(self, name: str) -> bool:
        """Whether a routine has exactly this name."""
        with self._lock:
            return _squash(name) in self._items

    def find(self, cmd: str) -> dict[str, Any] | None:
        """The routine `cmd` asks for, if any. Allows a small mishearing ("mourning setup")."""
        text = (cmd or "").strip(" .!?")
        with self._lock:
            for said in (text, _RUN_PREFIX_RE.sub("", text)):
                key = _squash(said)
                if key in self._items:
                    return self._items[key]
                close = [k for k in self._items if len(k) >= 8 and difflib.SequenceMatcher(None, k, key).ratio() >= 0.88]
                if len(close) == 1 and clean_name(said).split()[:1] and clean_name(said).split()[0] not in _COMMAND_WORDS:
                    return self._items[close[0]]
        return None

    def find_to_forget(self, cmd: str) -> str | None:
        """Only an exact name: a near match must not delete anything."""
        m = _FORGET_RE.match((cmd or "").strip(" .!?"))
        if not m:
            return None
        with self._lock:
            item = self._items.get(_squash(m.group("name")))
        return item["name"] if item else None
