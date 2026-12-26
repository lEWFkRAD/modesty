#!/usr/bin/env python3
"""Pillar 3 — Ambient OS Sentinel for the Modesty + Basalt + Melange Sovereign Stack.

Pure Python standard-library daemon (ZERO external pip dependencies) using Linux
`inotify_init1` / `inotify_add_watch` via `ctypes` libc + `select`:

  - Code Watch (`~/modesty`, `~/basalt-tir-rsi`):
      3s debounce, ignores `.git/`, `target/`, `build/`, `__pycache__/`, `.modesty/`, `/tmp/`,
      max 1 check/min per repo. Non-mutating `py_compile` (to temporary cfile) for `.py`,
      isolated `cargo check --offline --locked` in `bwrap` for `.rs`, with a build cache per repo
      under `~/.cache/modesty-sentinel/` that no other build uses.
  - Ledger Watch (`~/contoso-ledger` if present):
      Read-only `bean-check --no-cache` inside `bwrap` (with safe read-only fallback when
      running inside a nested sandbox). Tags alerts `scope: "accounting"`, `no_rsi_export: true`.
  - Fleet & Service Health (every 5 min):
      Read-only `systemctl --user is-failed` and optional HTTP health probes.

Safety invariants:
  - ZERO silent disk mutation in any watched workspace.
  - ZERO automatic service restarts.
  - Yields whenever Basalt `/v1/status` reports `active > 0`.
  - Deduplicates alerts by `issue_hash` for 15 minutes.
  - Pushes reproduced cases to `POST http://127.0.0.1:8790/api/webhook/sentinel`,
    gracefully logging locally to `~/.modesty/sentinel_log.jsonl` when unreachable.
"""
from __future__ import annotations

import argparse
import ctypes
import ctypes.util
import errno
import hashlib
import json
import os
import re
import select
import shutil
import signal
import sqlite3
import struct
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from decimal import Decimal, InvalidOperation
from pathlib import Path
from typing import Any

HOME = Path.home()
MODESTY_DIR = HOME / ".modesty"
SENTINEL_LOG_JSONL = MODESTY_DIR / "sentinel_log.jsonl"
SENTINEL_STATE_DB = MODESTY_DIR / "sentinel_state.db"
SESSIONS_DB = MODESTY_DIR / "sessions.db"
CARGO_CACHE_DIR = Path(os.environ.get("XDG_CACHE_HOME") or HOME / ".cache") / "modesty-sentinel" / "cargo-check"
DEFAULT_TOKEN_FILE = Path(
    os.environ.get(
        "MODESTY_BASALT_TOKEN_FILE",
        str(HOME / "model-tests" / "basalt-inkling-20261121" / ".tir_kernel_token"),
    )
)

DEFAULT_CODE_REPOS = [
    HOME / "modesty",
    HOME / "basalt-tir-rsi",
]
DEFAULT_LEDGER_DIR = HOME / "contoso-ledger"
DEFAULT_BASALT_URL = "http://127.0.0.1:8010"
DEFAULT_WEBHOOK_URL = "http://127.0.0.1:8790/api/webhook/sentinel"

DEBOUNCE_SECONDS = 3.0
REPO_COOLDOWN_SECONDS = 60.0
AUTO_RESOLVED_NOTE = "auto-resolved: check passed on latest sentinel sweep"

DEDUP_WINDOW_SECONDS = 15 * 60
DEDUP_MAX_WINDOW_SECONDS = 24 * 60 * 60
HEALTH_INTERVAL_SECONDS = 5 * 60

RUST_CHECK_TIMEOUT_SECONDS = 120
# A full check of this workspace fills about 0.8 GB; the rest is room for old builds after lock file and compiler updates.
CARGO_CACHE_MAX_BYTES = 4 * 1024**3
CARGO_CACHE_MAX_AGE_SECONDS = 7 * 24 * 60 * 60
# Cut-off runs in a row that did not finish even one crate before the check is reported as stuck.
RUST_CHECK_MAX_STALLED_RUNS = 3

IGNORED_DIR_NAMES = frozenset({
    ".git",
    "target",
    "build",
    "__pycache__",
    ".modesty",
    "tmp",
    "node_modules",
    ".venv",
    "venv",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".archive",
    "dist",
    "out",
})

# Linux inotify constants (<sys/inotify.h>)
IN_MODIFY = 0x00000002
IN_CLOSE_WRITE = 0x00000008
IN_MOVED_TO = 0x00000080
IN_CREATE = 0x00000100
IN_DELETE = 0x00000200
IN_DELETE_SELF = 0x00000400
IN_IGNORED = 0x00008000
IN_ISDIR = 0x40000000
IN_Q_OVERFLOW = 0x00004000
IN_NONBLOCK = 0x00000800
IN_CLOEXEC = 0x00080000

WATCH_MASK = IN_CLOSE_WRITE | IN_MOVED_TO | IN_CREATE | IN_MODIFY | IN_DELETE_SELF
EVENT_HEADER_FMT = "iIII"
EVENT_HEADER_SIZE = struct.calcsize(EVENT_HEADER_FMT)

_LEDGER_QUOTED_RE = re.compile(r'"[^"\n]*"')
_LEDGER_AMOUNT_CCY_RE = re.compile(r"[-+]?\d[\d,]*(?:\.\d+)?\s+[A-Z]{2,6}\b")
_LEDGER_DOLLAR_RE = re.compile(r"\$\s*[-+]?\d[\d,]*(?:\.\d+)?")
_LEDGER_RESIDUAL_RE = re.compile(r"(?i)(residual\s+)[-+]?\d[\d,]*(?:\.\d+)?")
_LEDGER_ACCOUNT_RE = re.compile(r"\b(?:Assets|Liabilities|Equity|Income|Expenses)(?::[A-Za-z0-9_-]+)+")


def redact_ledger_text(text: str, ledger_root: Path | None = None) -> str:
    """Redact amounts, currency figures, account trees, and quoted payees/narrations from ledger diagnostics."""
    if not text:
        return ""
    cleaned = text
    if ledger_root is not None:
        cleaned = cleaned.replace(str(ledger_root), "<ledger>")
    cleaned = _LEDGER_QUOTED_RE.sub('"[REDACTED]"', cleaned)
    cleaned = _LEDGER_ACCOUNT_RE.sub("[REDACTED_ACCOUNT]", cleaned)
    cleaned = _LEDGER_AMOUNT_CCY_RE.sub("[REDACTED_AMOUNT]", cleaned)
    cleaned = _LEDGER_DOLLAR_RE.sub("[REDACTED_AMOUNT]", cleaned)
    cleaned = _LEDGER_RESIDUAL_RE.sub(r"\1[REDACTED_AMOUNT]", cleaned)
    return cleaned


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def compute_issue_hash(watcher: str, target: str, summary: str) -> str:
    norm = re.sub(r"\s+", " ", summary.strip().lower())
    raw = f"{watcher}|{target}|{norm}".encode("utf-8")
    return hashlib.sha256(raw).hexdigest()[:16]


def compute_systemd_unit_issue_hash(unit: str) -> str:
    """Stable per-unit issue hash derived from (fleet, systemd-user, unit)."""
    return compute_issue_hash("fleet", "systemd-user", unit)


_RUST_PROGRESS_PREFIXES = (
    "Compiling ",
    "Checking ",
    "Finished ",
    "Downloading ",
    "Updating ",
    "Blocking ",
    "Fresh ",
    "Running ",
    "Doc-tests ",
)


def extract_first_rust_error(output: str) -> str:
    """Return the first real Rust compiler error line, skipping cargo progress noise."""
    lines = [ln.strip() for ln in (output or "").splitlines() if ln.strip()]
    for ln in lines:
        if ln.startswith("error[") or ln.startswith("error:"):
            return ln[:200]
    for ln in lines:
        if not ln.startswith(_RUST_PROGRESS_PREFIXES):
            return ln[:200]
    return "cargo check failed"


def reconcile_recovered_cases(
    sessions_db: Path | str,
    *,
    source: str,
    active_issue_hashes: set[str] | frozenset[str] | None = None,
    passed_targets: set[str] | frozenset[str] | None = None,
    resolution_note: str = AUTO_RESOLVED_NOTE,
    now_iso: str | None = None,
) -> list[str]:
    """Mark open sentinel_cases for a swept source as resolved once their check passes.

    When active_issue_hashes is provided, an open case for the source is considered recovered
    if its issue_hash is not in that set (the sweep no longer observes the issue). When
    passed_targets is provided, an open case whose repo_path matches a target that passed
    its check is also resolved. Rows are never deleted. Returns the list of resolved case ids.
    """
    db_path = Path(sessions_db)
    if not db_path.exists():
        return []
    resolved_ids: list[str] = []
    ts = now_iso or utc_now_iso()
    try:
        conn = sqlite3.connect(str(db_path), timeout=5.0)
    except sqlite3.Error:
        return []
    try:
        conn.execute("PRAGMA busy_timeout = 5000")
        has_table = conn.execute(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sentinel_cases'"
        ).fetchone()
        if not has_table:
            return []
        rows = conn.execute(
            "SELECT id, issue_hash, repo_path FROM sentinel_cases "
            "WHERE status = 'open' AND LOWER(source) = LOWER(?)",
            (source,),
        ).fetchall()
        for case_id, issue_hash, repo_path in rows:
            recovered = False
            if passed_targets is not None and repo_path is not None and repo_path in passed_targets:
                recovered = True
            elif active_issue_hashes is not None and issue_hash not in active_issue_hashes:
                recovered = True
            if not recovered:
                continue
            cur = conn.execute(
                "UPDATE sentinel_cases SET status = 'resolved', resolution_note = ?, updated_at = ? "
                "WHERE id = ? AND status = 'open'",
                (resolution_note, ts, case_id),
            )
            if cur.rowcount:
                resolved_ids.append(case_id)
        conn.commit()
    except sqlite3.Error:
        try:
            conn.rollback()
        except sqlite3.Error:
            pass
        return resolved_ids
    finally:
        conn.close()
    return resolved_ids


def is_ignored_path(path: Path) -> bool:
    s = str(path)
    if s.startswith("/tmp/") or s == "/tmp":
        return True
    for part in path.parts:
        if part in IGNORED_DIR_NAMES:
            return True
    return False


# ---------------------------------------------------------------------------
# Pure-stdlib ctypes Linux inotify Wrapper
# ---------------------------------------------------------------------------


class InotifyWatcher:
    """Zero-dependency Linux inotify watcher using ctypes libc + select."""

    def __init__(self, max_watches: int = 4096) -> None:
        libc_name = ctypes.util.find_library("c") or "libc.so.6"
        self._libc = ctypes.CDLL(libc_name, use_errno=True)
        self._libc.inotify_init1.argtypes = [ctypes.c_int]
        self._libc.inotify_init1.restype = ctypes.c_int
        self._libc.inotify_add_watch.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_uint32]
        self._libc.inotify_add_watch.restype = ctypes.c_int
        self._libc.inotify_rm_watch.argtypes = [ctypes.c_int, ctypes.c_int]
        self._libc.inotify_rm_watch.restype = ctypes.c_int

        fd = self._libc.inotify_init1(IN_NONBLOCK | IN_CLOEXEC)
        if fd < 0:
            err = ctypes.get_errno()
            raise OSError(err, os.strerror(err), "inotify_init1")
        self.fd: int = fd
        self.max_watches = max_watches
        self.wd_to_path: dict[int, Path] = {}
        self.path_to_wd: dict[Path, int] = {}

    def add_dir(self, directory: Path, *, ignore_filter: bool = True) -> bool:
        if len(self.wd_to_path) >= self.max_watches:
            return False
        if not directory.is_dir():
            return False
        if ignore_filter and is_ignored_path(directory):
            return False
        resolved = directory.resolve()
        if resolved in self.path_to_wd:
            return True
        wd = self._libc.inotify_add_watch(self.fd, os.fsencode(str(resolved)), WATCH_MASK)
        if wd < 0:
            err = ctypes.get_errno()
            if err in (errno.ENOSPC, errno.ENOMEM, errno.EACCES, errno.ENOENT):
                return False
            raise OSError(err, os.strerror(err), str(resolved))
        self.wd_to_path[wd] = resolved
        self.path_to_wd[resolved] = wd
        return True

    def add_tree(self, root: Path, max_depth: int = 6) -> int:
        added = 0
        if not root.is_dir():
            return 0
        root_resolved = root.resolve()
        root_depth = len(root_resolved.parts)
        for cur, dirs, _files in os.walk(root_resolved):
            cur_path = Path(cur)
            if len(cur_path.parts) - root_depth > max_depth:
                dirs[:] = []
                continue
            dirs[:] = [d for d in dirs if d not in IGNORED_DIR_NAMES and not d.startswith(".git")]
            if self.add_dir(cur_path):
                added += 1
            if len(self.wd_to_path) >= self.max_watches:
                break
        return added

    def poll_events(self, timeout: float = 0.5) -> list[tuple[Path, int]]:
        events: list[tuple[Path, int]] = []
        rlist, _, _ = select.select([self.fd], [], [], timeout)
        if not rlist:
            return events
        try:
            buf = os.read(self.fd, 65536)
        except BlockingIOError:
            return events
        offset = 0
        n = len(buf)
        while offset + EVENT_HEADER_SIZE <= n:
            wd, mask, _cookie, length = struct.unpack_from(EVENT_HEADER_FMT, buf, offset)
            offset += EVENT_HEADER_SIZE
            name_bytes = buf[offset : offset + length].split(b"\x00", 1)[0]
            offset += length
            if mask & IN_Q_OVERFLOW:
                continue
            if mask & (IN_IGNORED | IN_DELETE_SELF):
                removed_path = self.wd_to_path.pop(wd, None)
                if removed_path is not None and self.path_to_wd.get(removed_path) == wd:
                    self.path_to_wd.pop(removed_path, None)
                continue
            base = self.wd_to_path.get(wd)
            if base is None:
                continue
            name = os.fsdecode(name_bytes) if name_bytes else ""
            full = (base / name) if name else base
            if (mask & IN_ISDIR) and (mask & (IN_CREATE | IN_MOVED_TO)):
                if not is_ignored_path(full):
                    self.add_dir(full)
            events.append((full, mask))
        return events

    def close(self) -> None:
        if self.fd >= 0:
            try:
                os.close(self.fd)
            except OSError:
                pass
            self.fd = -1


# ---------------------------------------------------------------------------
# Priority Yield (Basalt Active Check) & Deduplication Store
# ---------------------------------------------------------------------------


def is_basalt_active(basalt_url: str, token_file: Path = DEFAULT_TOKEN_FILE) -> bool:
    """Return True if Basalt /v1/status reports active > 0 (Sentinel yields GPU/CPU priority)."""
    url = basalt_url.rstrip("/") + "/v1/status"
    headers = {"Accept": "application/json"}
    if token_file.exists():
        try:
            tok = token_file.read_text(encoding="utf-8").strip()
            if tok:
                headers["Authorization"] = f"Bearer {tok}"
        except OSError:
            pass
    req = urllib.request.Request(url, headers=headers, method="GET")
    try:
        with urllib.request.urlopen(req, timeout=2.5) as resp:
            payload = json.loads(resp.read().decode("utf-8", errors="replace"))
        if not isinstance(payload, dict):
            return False
        if isinstance(payload.get("active"), int) and payload["active"] > 0:
            return True
        act = payload.get("activity")
        if isinstance(act, dict) and isinstance(act.get("in_flight"), int) and act["in_flight"] > 0:
            return True
        slots = payload.get("slots")
        if isinstance(slots, dict) and isinstance(slots.get("active"), int) and slots["active"] > 0:
            return True
        live = payload.get("live")
        if isinstance(live, dict):
            lslots = live.get("slots")
            if isinstance(lslots, dict) and isinstance(lslots.get("active"), int) and lslots["active"] > 0:
                return True
            if isinstance(live.get("queued"), int) and live["queued"] > 0:
                return True
        if payload.get("busy") is True:
            return True
        return False
    except Exception:
        return False


class DedupStore:
    """SQLite-backed issue_hash deduplication table with exponential backoff (supports ':memory:' for self-test)."""

    def __init__(
        self,
        db_path: Path | str,
        window_seconds: int = DEDUP_WINDOW_SECONDS,
        max_window_seconds: int = DEDUP_MAX_WINDOW_SECONDS,
    ) -> None:
        self.window_seconds = window_seconds
        self.max_window_seconds = max(window_seconds, max_window_seconds)
        if isinstance(db_path, Path):
            db_path.parent.mkdir(parents=True, exist_ok=True)
        self.conn = sqlite3.connect(str(db_path), timeout=5.0)
        self.conn.execute(
            """
            CREATE TABLE IF NOT EXISTS seen_issues (
                issue_hash TEXT PRIMARY KEY,
                last_sent_ts REAL NOT NULL,
                hit_count INTEGER NOT NULL DEFAULT 1,
                emit_count INTEGER NOT NULL DEFAULT 1
            )
            """
        )
        # Safe online migration for existing sentinel_state.db files created before emit_count.
        cols = {row[1] for row in self.conn.execute("PRAGMA table_info(seen_issues)").fetchall()}
        if "emit_count" not in cols:
            self.conn.execute(
                "ALTER TABLE seen_issues ADD COLUMN emit_count INTEGER NOT NULL DEFAULT 1"
            )
        self.conn.commit()

    def effective_window(self, emit_count: int) -> int:
        """Exponential backoff window (15m -> 1h -> 4h -> 16h -> 24h cap) for persistent issues."""
        exp = max(0, int(emit_count) - 1)
        scaled = self.window_seconds * (4 ** min(exp, 6))
        return min(self.max_window_seconds, scaled)

    def is_suppressed(self, issue_hash: str, now: float | None = None) -> bool:
        t = time.time() if now is None else now
        row = self.conn.execute(
            "SELECT last_sent_ts, emit_count FROM seen_issues WHERE issue_hash = ?",
            (issue_hash,),
        ).fetchone()
        if row is not None:
            last_sent_ts = float(row[0])
            emit_count = int(row[1] or 1)
            if (t - last_sent_ts) < self.effective_window(emit_count):
                self.conn.execute(
                    "UPDATE seen_issues SET hit_count = hit_count + 1 WHERE issue_hash = ?",
                    (issue_hash,),
                )
                self.conn.commit()
                return True
        return False

    def record_sent(self, issue_hash: str, now: float | None = None) -> None:
        t = time.time() if now is None else now
        self.conn.execute(
            """
            INSERT INTO seen_issues (issue_hash, last_sent_ts, hit_count, emit_count)
            VALUES (?, ?, 1, 1)
            ON CONFLICT(issue_hash) DO UPDATE SET
                last_sent_ts = excluded.last_sent_ts,
                hit_count = hit_count + 1,
                emit_count = emit_count + 1
            """,
            (issue_hash, t),
        )
        self.conn.commit()

    def clear(self, issue_hash: str) -> None:
        self.conn.execute("DELETE FROM seen_issues WHERE issue_hash = ?", (issue_hash,))
        self.conn.commit()

    def should_emit(self, issue_hash: str, now: float | None = None) -> bool:
        if self.is_suppressed(issue_hash, now=now):
            return False
        self.record_sent(issue_hash, now=now)
        return True

    def close(self) -> None:
        self.conn.close()


# ---------------------------------------------------------------------------
# Non-Mutating Watch Checks (Code, Ledger, Fleet)
# ---------------------------------------------------------------------------


def _bwrap_available() -> str | None:
    bwrap = shutil.which("bwrap")
    if not bwrap:
        return None
    try:
        res = subprocess.run(
            [bwrap, "--ro-bind", "/", "/", "--unshare-net", "--", "/bin/true"],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
        return bwrap if res.returncode == 0 else None
    except Exception:
        return None


def _bwrap_sensitive_overlays(*, hide_ledger: bool = True) -> list[str]:
    """Hide credential/private directories inside bwrap via empty tmpfs overlays."""
    overlays: list[str] = []
    targets = [
        HOME / ".ssh",
        HOME / ".gnupg",
        HOME / ".aws",
        HOME / ".kube",
        MODESTY_DIR,
    ]
    if hide_ledger:
        targets.append(DEFAULT_LEDGER_DIR)
    for p in targets:
        if p.is_dir():
            overlays.extend(["--tmpfs", str(p)])
    return overlays


def _bwrap_minimal_env_args(extra: dict[str, str] | None = None) -> list[str]:
    base_path = os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin")
    cargo_bin = str(HOME / ".cargo" / "bin")
    if cargo_bin not in base_path.split(":"):
        base_path = f"{cargo_bin}:{base_path}"
    args = [
        "--clearenv",
        "--setenv", "PATH", base_path,
        "--setenv", "HOME", str(HOME),
        "--setenv", "LANG", os.environ.get("LANG", "C.UTF-8"),
    ]
    for k in ("CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN"):
        v = os.environ.get(k)
        if v:
            args.extend(["--setenv", k, v])
    if extra:
        for k, v in extra.items():
            args.extend(["--setenv", k, v])
    return args


def check_python_file_readonly(py_file: Path) -> dict[str, Any]:
    """Compile a Python file into a temporary directory so ZERO .pyc/__pycache__ touches workspace."""
    if not py_file.exists() or py_file.suffix != ".py":
        return {"ok": True, "skipped": True}
    with tempfile.TemporaryDirectory(prefix="sentinel_pyc_") as tmpdir:
        cfile = Path(tmpdir) / "check.pyc"
        cmd = [
            sys.executable,
            "-I",
            "-B",
            "-c",
            "import py_compile, sys; py_compile.compile(sys.argv[1], cfile=sys.argv[2], doraise=True)",
            str(py_file),
            str(cfile),
        ]
        try:
            res = subprocess.run(cmd, capture_output=True, text=True, timeout=15, check=False)
        except subprocess.TimeoutExpired:
            return {
                "ok": False,
                "tool": "py_compile",
                "reproduced_in_sandbox": True,
                "summary": f"Python syntax check timed out in {py_file.name} (>15s)",
                "details": f"py_compile timed out after 15s for {py_file}",
            }
        if res.returncode == 0:
            return {"ok": True, "tool": "py_compile", "reproduced_in_sandbox": True}
        err_text = (res.stderr or res.stdout).strip()
        return {
            "ok": False,
            "tool": "py_compile",
            "reproduced_in_sandbox": True,
            "summary": f"Python syntax error in {py_file.name}: {err_text.splitlines()[-1][:200] if err_text else 'compile failed'}",
            "details": err_text[-800:],
        }


_RUST_SOURCE_ERROR_RE = re.compile(r"^\S.*:\d+:\d+: error", re.MULTILINE)
# Missing or unreadable crate metadata, or a compiler crash. Rust may name a source line for these, but a damaged
# cache causes them too.
_RUST_CACHE_DAMAGE_RE = re.compile(
    r"error\[E(?:0460|0461|0462|0463|0514|0519|0786)\]|internal compiler error|compiler unexpectedly panicked"
)
_CARGO_BUILD_STEP_FAILED = (
    "could not compile",
    "failed to run custom build command",
    "could not execute process",
)


def _cargo_cache_for_repo(repo_dir: Path) -> Path:
    resolved = str(repo_dir.resolve())
    return CARGO_CACHE_DIR / f"{repo_dir.name}-{hashlib.sha256(resolved.encode('utf-8')).hexdigest()[:12]}"


def _tree_exceeds(root: Path, max_bytes: int) -> bool:
    """True when the tree uses more disk than max_bytes, or hides part of itself from being measured."""
    unreadable: list[OSError] = []
    used = 0
    for cur, _dirs, files in os.walk(root, onerror=unreadable.append):
        for name in files:
            try:
                used += os.lstat(os.path.join(cur, name)).st_blocks * 512
            except FileNotFoundError:
                continue
            except OSError as exc:
                unreadable.append(exc)
        if used > max_bytes:
            return True
    return bool(unreadable)


class _CargoCache:
    """The build cache of one watched repo. Use it only while holding its lock.

    Build scripts and proc macros run during the check and can write anything into `target`, and a later
    check may run what they left there. So a later check gets the same sandbox and no more rights, `target`
    is the only part they can write, the lock and the state sit beside it out of their reach, this process
    never follows links inside it or runs anything from it, and it is thrown away after a week.
    """

    def __init__(self, root: Path) -> None:
        self.root = root
        self.target = root / "target"
        self.state_file = root / "state.json"
        self.stalled_runs = 0
        self.rebuilt_after_failure = False
        self.created = 0.0

    def open(self) -> None:
        try:
            state = json.loads(self.state_file.read_text(encoding="utf-8"))
            self.created = float(state["created"])
            self.stalled_runs = int(state["stalled_runs"])
            self.rebuilt_after_failure = bool(state["rebuilt_after_failure"])
        except (FileNotFoundError, ValueError, KeyError, TypeError):
            self.created = 0.0
        age = time.time() - self.created
        if not self.target.is_dir() or not 0 <= age < CARGO_CACHE_MAX_AGE_SECONDS:
            self.reset()
        self.enforce_size_cap()

    def save(self) -> None:
        tmp = self.root / "state.json.tmp"
        tmp.write_text(
            json.dumps(
                {
                    "created": self.created,
                    "stalled_runs": self.stalled_runs,
                    "rebuilt_after_failure": self.rebuilt_after_failure,
                }
            ),
            encoding="utf-8",
        )
        os.replace(tmp, self.state_file)

    def reset(self) -> None:
        """Start again from an empty target dir, whatever a build script left in the old one."""
        old = self.root / "old"
        for path in (old, self.target):
            if path.exists():
                # A build script can remove its own write permission; neither command follows links in the tree.
                subprocess.run(["chmod", "-R", "u+rwX", "--", str(path)], capture_output=True, check=False)
                if path == self.target:
                    os.rename(path, old)
                subprocess.run(["rm", "-rf", "--", str(old)], capture_output=True, check=True)
        self.target.mkdir(mode=0o700)
        self.created = time.time()
        self.save()

    def enforce_size_cap(self) -> None:
        if _tree_exceeds(self.target, CARGO_CACHE_MAX_BYTES):
            self.reset()


def check_rust_repo_readonly(repo_dir: Path) -> dict[str, Any]:
    """Run `cargo check --offline --locked` inside hardened bwrap with this repo's own build cache.

    A result with `skipped` says nothing about the code. `retry` asks the caller to run the check again:
    a cut-off run keeps the crates it finished, so the next run carries on from there.
    """
    cargo = shutil.which("cargo") or str(HOME / ".cargo" / "bin" / "cargo")
    if not Path(cargo).exists() or not (repo_dir / "Cargo.toml").exists():
        return {"ok": True, "skipped": True}

    bwrap = _bwrap_available()
    if not bwrap:
        # Refuse unsandboxed cargo check so untrusted build.rs/proc-macros cannot run without isolation.
        return {
            "ok": True,
            "skipped": True,
            "reason": "bwrap unavailable; refusing unsandboxed cargo check",
        }

    import fcntl  # Linux only, like bwrap; the rest of this file still imports elsewhere.

    cache = _CargoCache(_cargo_cache_for_repo(repo_dir))
    try:
        cache.root.mkdir(mode=0o700, parents=True, exist_ok=True)
        with open(cache.root / "lock", "w", encoding="utf-8") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return {"ok": True, "skipped": True, "retry": True, "reason": "another check of this repo is running"}
            cache.open()
            try:
                return _run_cargo_check(repo_dir, cargo, bwrap, cache)
            finally:
                cache.enforce_size_cap()
    except (OSError, subprocess.CalledProcessError) as exc:
        return {
            "ok": False,
            "tool": "cargo check --offline",
            "reproduced_in_sandbox": False,
            "summary": f"Rust check could not run in {repo_dir.name}: build cache unusable",
            "details": f"{cache.root}: {exc}",
        }


def _run_cargo_check(repo_dir: Path, cargo: str, bwrap: str, cache: _CargoCache) -> dict[str, Any]:
    target = str(cache.target)
    with tempfile.TemporaryDirectory(prefix="sentinel_cargo_tmp_") as tmp_dir:
        cmd = [
            bwrap,
            "--ro-bind", "/", "/",
            "--proc", "/proc",
            "--dev", "/dev",
            "--tmpfs", "/tmp",
            *_bwrap_sensitive_overlays(hide_ledger=True),
            "--bind", target, target,
            "--bind", tmp_dir, tmp_dir,
            "--unshare-net",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--new-session",
            "--die-with-parent",
            *_bwrap_minimal_env_args(
                {
                    "CARGO_TARGET_DIR": target,
                    "CARGO_NET_OFFLINE": "true",
                    "TMPDIR": tmp_dir,
                }
            ),
            "--chdir", str(repo_dir),
            "--",
            # One job: the service has half a core, so more jobs only use more memory and lose more work when cut off.
            cargo, "check", "--offline", "--locked", "--message-format=short", "--jobs=1",
        ]
        proc = subprocess.Popen(
            cmd,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            errors="replace",
        )
        cut_off = False
        try:
            out, err = proc.communicate(timeout=RUST_CHECK_TIMEOUT_SECONDS)
        except subprocess.TimeoutExpired:
            cut_off = True
            proc.kill()
            # Reads until every process in the sandbox is gone, so none still writes once the lock is released.
            out, err = proc.communicate()

    result: dict[str, Any] = {"tool": "cargo check --offline", "reproduced_in_sandbox": True}
    if proc.returncode == 0:
        cache.stalled_runs = 0
        cache.rebuilt_after_failure = False
        cache.save()
        return {"ok": True, **result}

    output = (err or out).strip()
    source_error = _RUST_SOURCE_ERROR_RE.search(output) is not None
    # A killed run (time limit, memory limit, service stop) says nothing about the code.
    killed = cut_off or proc.returncode < 0 or proc.returncode in (137, 143)
    if killed or (not source_error and re.search(r"\(signal: (?:9|15)\b", output)):
        # Cargo names each crate it starts, so a second name means the first one is finished and kept.
        started = sum(ln.strip().startswith(("Compiling ", "Checking ")) for ln in output.splitlines())
        cache.stalled_runs = 0 if started > 1 else cache.stalled_runs + 1
        cache.save()
        if cache.stalled_runs < RUST_CHECK_MAX_STALLED_RUNS:
            return {"ok": True, "skipped": True, "retry": True, "reason": "check was cut off; the next run continues it"}
        return {
            "ok": False,
            **result,
            "summary": f"Rust check timed out in {repo_dir.name} (no progress in {RUST_CHECK_MAX_STALLED_RUNS} runs)",
            "details": f"cargo check --offline was cut off without finishing a crate in {repo_dir}\n{output[-800:]}",
        }

    cache.stalled_runs = 0
    build_step_failed = any(text in output for text in _CARGO_BUILD_STEP_FAILED)
    cache_suspect = build_step_failed and (not source_error or _RUST_CACHE_DAMAGE_RE.search(output) is not None)
    if cache_suspect and not cache.rebuilt_after_failure:
        # A damaged cache looks like this. If the same thing happens with a clean one, it is the code.
        cache.rebuilt_after_failure = True
        cache.reset()
        return {"ok": True, "skipped": True, "retry": True, "reason": "build cache looked damaged; it was cleared"}
    cache.save()
    return {
        "ok": False,
        **result,
        "summary": f"Rust check failed in {repo_dir.name}: {extract_first_rust_error(output)}",
        "details": output[-1200:],
    }


def _find_bean_check() -> str | None:
    found = shutil.which("bean-check")
    if found:
        return found
    venv_bc = DEFAULT_LEDGER_DIR / ".venv" / "bin" / "bean-check"
    if venv_bc.exists() and os.access(venv_bc, os.X_OK):
        return str(venv_bc)
    return None


def verify_beancount_pure_python(bc_file: Path) -> dict[str, Any]:
    """Read-only pure-Python Beancount balance & syntax verifier (safe fallback when bean-check/bwrap unavailable)."""
    txn_re = re.compile(r"^(\d{4}-\d{2}-\d{2})\s+([*!]|txn)\b")
    posting_re = re.compile(r"^\s+([A-Z][A-Za-z0-9:_-]+)(?:\s+([-+]?\d+(?:,\d{3})*(?:\.\d+)?)\s+([A-Z][A-Z0-9._'-]{0,23}))?\s*(?:;.*)?$")
    errors: list[str] = []

    current_line = 0
    current_date = ""
    postings: list[tuple[str, Decimal | None, str | None]] = []

    def flush_txn() -> None:
        if not current_date or not postings:
            return
        elided = sum(1 for _, amt, _ in postings if amt is None)
        if elided > 1:
            errors.append(f"{bc_file.name}:{current_line}: transaction has {elided} elided postings (max 1 allowed)")
            return
        if elided == 1:
            return  # Auto-balanced by single elided leg
        totals: dict[str, Decimal] = {}
        for _acct, amt, ccy in postings:
            if amt is not None and ccy is not None:
                totals[ccy] = totals.get(ccy, Decimal("0")) + amt
        for ccy, total in totals.items():
            if abs(total) > Decimal("0.005"):
                errors.append(
                    f"{bc_file.name}:{current_line}: transaction does not balance for {ccy} (residual {total:+.2f})"
                )

    try:
        lines = bc_file.read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError as exc:
        return {"ok": False, "tool": "beancount_readonly", "reproduced_in_sandbox": True, "summary": f"unreadable ledger: {exc}", "details": str(exc)}

    for idx, raw_line in enumerate(lines, start=1):
        stripped = raw_line.strip()
        if not stripped or stripped.startswith(";"):
            continue
        m_txn = txn_re.match(raw_line)
        if m_txn:
            flush_txn()
            current_line = idx
            current_date = m_txn.group(1)
            postings = []
            continue
        if raw_line[0].isspace() and current_date:
            m_post = posting_re.match(raw_line)
            if m_post:
                acct, amt_str, ccy = m_post.group(1), m_post.group(2), m_post.group(3)
                amt: Decimal | None = None
                if amt_str is not None:
                    try:
                        amt = Decimal(amt_str.replace(",", ""))
                    except InvalidOperation:
                        errors.append(f"{bc_file.name}:{idx}: invalid posting amount")
                        continue
                postings.append((acct, amt, ccy))
            continue
        # Other top-level directive (open, close, option, commodity, include, balance, etc.)
        flush_txn()
        current_date = ""
        postings = []

    flush_txn()

    if not errors:
        return {"ok": True, "tool": "beancount_readonly_fallback", "reproduced_in_sandbox": True}
    sanitized_errors = [redact_ledger_text(e, bc_file.parent)[:200] for e in errors[:10]]
    return {
        "ok": False,
        "tool": "beancount_readonly_fallback",
        "reproduced_in_sandbox": True,
        "summary": sanitized_errors[0],
        "details": "\n".join(sanitized_errors),
    }


def check_beancount_readonly(bc_file: Path) -> dict[str, Any]:
    """Validate a Beancount file inside read-only bwrap (`bean-check --no-cache`), with safe nested-sandbox fallback."""
    if not bc_file.exists():
        return {"ok": True, "skipped": True}
    bean_check = _find_bean_check()
    bwrap = _bwrap_available()

    if bean_check:
        if bwrap:
            bc_parent = str(bc_file.resolve().parent)
            cmd = [
                bwrap,
                "--ro-bind", "/", "/",
                "--proc", "/proc",
                "--dev", "/dev",
                "--tmpfs", "/tmp",
                *_bwrap_sensitive_overlays(hide_ledger=False),
                "--ro-bind", bc_parent, bc_parent,
                "--unshare-net",
                "--unshare-pid",
                "--unshare-ipc",
                "--unshare-uts",
                "--new-session",
                "--die-with-parent",
                *_bwrap_minimal_env_args(),
                "--",
                bean_check, "--no-cache", str(bc_file.resolve()),
            ]
            used_sandbox = True
        else:
            # Safe fallback when running in a nested sandbox without userns:
            # `--no-cache` guarantees bean-check writes ZERO cache files to disk.
            cmd = [bean_check, "--no-cache", str(bc_file)]
            used_sandbox = False

        try:
            res = subprocess.run(cmd, capture_output=True, text=True, timeout=30, check=False)
        except subprocess.TimeoutExpired:
            return {
                "ok": False,
                "tool": "bean-check",
                "reproduced_in_sandbox": used_sandbox,
                "summary": f"Beancount check timed out for {bc_file.name} (>30s)",
                "details": f"bean-check timed out after 30s on <ledger>/{bc_file.name}",
            }

        if res.returncode == 0:
            return {"ok": True, "tool": "bean-check", "reproduced_in_sandbox": used_sandbox}
        raw_err = (res.stderr or res.stdout).strip()
        # Sanitize ledger error lines: strip paths, amounts, and narrations to prevent PII exposure
        sanitized_lines: list[str] = []
        for ln in raw_err.splitlines()[:12]:
            ln_clean = redact_ledger_text(ln, bc_file.parent)
            sanitized_lines.append(ln_clean[:200])
        summary = sanitized_lines[0] if sanitized_lines else f"Beancount check failed for {bc_file.name}"
        return {
            "ok": False,
            "tool": "bean-check",
            "reproduced_in_sandbox": used_sandbox,
            "summary": summary,
            "details": "\n".join(sanitized_lines),
        }

    # Pure-Python fallback when bean-check binary is not installed
    return verify_beancount_pure_python(bc_file)


def check_fleet_and_services(
    basalt_url: str,
    *,
    sweep_status: dict[str, Any] | None = None,
) -> list[dict[str, Any]]:
    """Read-only check of failed systemd user units and optional fleet health (NEVER restarts services)."""
    findings: list[dict[str, Any]] = []
    systemctl = shutil.which("systemctl")
    if systemctl:
        try:
            lst = subprocess.run(
                [systemctl, "--user", "list-units", "--state=failed", "--no-legend", "--plain"],
                capture_output=True,
                text=True,
                timeout=8,
                check=False,
            )
            if lst.returncode == 0:
                if sweep_status is not None:
                    sweep_status["systemd_user_checked"] = True
                default_ignored = {
                    "update-notifier-release.service",
                    "update-notifier-crash.service",
                    "ubuntu-report.service",
                }
                env_ignored = {
                    u.strip()
                    for u in os.environ.get("MODESTY_SENTINEL_IGNORE_UNITS", "").split(",")
                    if u.strip()
                }
                ignored_units = default_ignored | env_ignored
                seen_units: set[str] = set()
                for ln in lst.stdout.splitlines():
                    stripped = ln.strip()
                    if not stripped:
                        continue
                    unit = stripped.split()[0]
                    if unit in ignored_units or unit in seen_units:
                        continue
                    seen_units.add(unit)
                    findings.append({
                        "watcher": "fleet",
                        "scope": "fleet",
                        "no_rsi_export": False,
                        "severity": "error",
                        "target": "systemd-user",
                        "summary": f"Failed systemd user unit: {unit}",
                        "details": stripped[:800],
                        "issue_hash": compute_systemd_unit_issue_hash(unit),
                        "reproduced_in_sandbox": True,
                    })
        except Exception:
            pass

    # Optional lightweight local Hermes check if configured
    hermes_url = os.environ.get("LOCAL_HERMES_URL", "").strip()
    if hermes_url:
        try:
            req = urllib.request.Request(hermes_url.rstrip("/") + "/health", method="GET")
            with urllib.request.urlopen(req, timeout=3.0) as resp:
                if resp.status >= 500:
                    findings.append({
                        "watcher": "fleet",
                        "scope": "fleet",
                        "no_rsi_export": False,
                        "severity": "warning",
                        "target": hermes_url,
                        "summary": f"Local Hermes health returned HTTP {resp.status}",
                        "details": f"GET {hermes_url}/health -> {resp.status}",
                        "reproduced_in_sandbox": True,
                    })
        except Exception as exc:
            findings.append({
                "watcher": "fleet",
                "scope": "fleet",
                "no_rsi_export": False,
                "severity": "warning",
                "target": hermes_url,
                "summary": f"Local Hermes health probe failed: {exc}",
                "details": str(exc),
                "reproduced_in_sandbox": True,
            })

    return findings


# ---------------------------------------------------------------------------
# Alert Formatting & Delivery
# ---------------------------------------------------------------------------


def build_webhook_payload(case: dict[str, Any]) -> dict[str, Any]:
    """Emit flat NewSentinelCase JSON matching crates/modesty-core/src/lib.rs."""
    watcher = str(case["watcher"])
    severity = str(case.get("severity") or "warning")
    scope = str(case.get("scope") or ("accounting" if watcher == "ledger" else watcher))
    no_rsi_export = bool(case.get("no_rsi_export", scope in ("accounting", "personal")))
    target = str(case.get("target") or "")
    summary = str(case.get("summary") or "")
    details = str(case.get("details") or "")

    if watcher == "ledger" or scope == "accounting" or no_rsi_export:
        summary = redact_ledger_text(summary)
        details = redact_ledger_text(details)

    issue_hash = str(case.get("issue_hash") or compute_issue_hash(watcher, target, summary))
    title = str(case.get("title") or "").strip() or f"[Sentinel:{watcher}] {summary or target or 'alert'}"[:180]
    proof = details[:1000] if details else summary
    repo_path = str(case.get("repo_path") or target).strip() or None
    diff = case.get("diff")
    if diff is not None:
        diff = str(diff)

    return {
        "title": title,
        "source": watcher,
        "scope": scope,
        "no_rsi_export": no_rsi_export,
        "summary": summary,
        "proof": proof,
        "issue_hash": issue_hash,
        "severity": severity,
        "repo_path": repo_path,
        "diff": diff,
    }


def emit_alert(
    case: dict[str, Any],
    *,
    dedup: DedupStore,
    webhook_url: str,
    log_path: Path | None = SENTINEL_LOG_JSONL,
    send_webhook: bool = True,
) -> dict[str, Any]:
    payload = build_webhook_payload(case)
    issue_hash = str(payload["issue_hash"])
    if dedup.is_suppressed(issue_hash):
        return {"emitted": False, "suppressed_duplicate": True, "issue_hash": issue_hash, "payload": payload}

    delivered = False
    webhook_error = None
    if send_webhook and webhook_url:
        req = urllib.request.Request(
            webhook_url,
            data=json.dumps(payload).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        try:
            with urllib.request.urlopen(req, timeout=5.0) as resp:
                delivered = 200 <= resp.status < 300
                if not delivered:
                    webhook_error = f"HTTP {resp.status}"
        except Exception as exc:
            webhook_error = str(exc)

    # Only mark sent in the dedup table if webhook succeeded OR webhook sending was disabled.
    if delivered or not (send_webhook and webhook_url):
        dedup.record_sent(issue_hash)

    watcher = str(case.get("watcher") or payload["source"])
    scope = str(case.get("scope") or ("accounting" if watcher == "ledger" else watcher))
    no_rsi_export = bool(case.get("no_rsi_export", scope in ("accounting", "personal")))
    ts = str(case.get("ts") or utc_now_iso())

    if log_path is not None:
        log_path.parent.mkdir(parents=True, exist_ok=True)
        record = {
            "ts": ts,
            "scope": scope,
            "no_rsi_export": no_rsi_export,
            "delivered": delivered,
            "webhook_error": webhook_error,
            "case": payload,
        }
        with log_path.open("a", encoding="utf-8") as f:
            f.write(json.dumps(record, ensure_ascii=False) + "\n")

    return {
        "emitted": True,
        "suppressed_duplicate": False,
        "delivered": delivered,
        "webhook_error": webhook_error,
        "issue_hash": issue_hash,
        "scope": scope,
        "no_rsi_export": no_rsi_export,
        "payload": payload,
    }


# ---------------------------------------------------------------------------
# Watch Orchestration (--once and continuous daemon)
# ---------------------------------------------------------------------------


def find_repo_for_path(path: Path, repos: list[Path]) -> Path | None:
    rp = path.resolve()
    for repo in repos:
        rr = repo.resolve()
        try:
            rp.relative_to(rr)
            return rr
        except ValueError:
            continue
    return None


def run_once_pass(
    *,
    code_repos: list[Path],
    ledger_dir: Path,
    basalt_url: str,
    webhook_url: str,
    dedup: DedupStore,
    log_path: Path | None,
    send_webhook: bool,
    sessions_db: Path | None = None,
) -> dict[str, Any]:
    if is_basalt_active(basalt_url):
        return {"yielded_to_basalt": True, "alerts": []}

    sessions_db_path = SESSIONS_DB if sessions_db is None else Path(sessions_db)
    alerts: list[dict[str, Any]] = []
    resolved_case_ids: list[str] = []

    # 1. Ledger Watch (if present)
    main_ledger = ledger_dir / "ledger" / "contoso.beancount"
    if main_ledger.exists():
        res = check_beancount_readonly(main_ledger)
        if not res.get("ok"):
            alerts.append(
                emit_alert(
                    {
                        "watcher": "ledger",
                        "scope": "accounting",
                        "no_rsi_export": True,
                        "severity": "error",
                        "target": main_ledger.name,
                        "summary": res["summary"],
                        "details": res.get("details", ""),
                        "reproduced_in_sandbox": res.get("reproduced_in_sandbox", False),
                    },
                    dedup=dedup,
                    webhook_url=webhook_url,
                    log_path=log_path,
                    send_webhook=send_webhook,
                )
            )

    # 2. Code Watch: check top-level Python scripts under each repo's `scripts/` directory (fast & non-mutating)
    passed_code_targets: set[str] = set()
    for repo in code_repos:
        if not repo.is_dir():
            continue
        scripts_dir = repo / "scripts"
        if scripts_dir.is_dir():
            for py_file in sorted(scripts_dir.glob("*.py")):
                res = check_python_file_readonly(py_file)
                if res.get("ok"):
                    passed_code_targets.add(str(py_file))
                    continue
                alerts.append(
                    emit_alert(
                        {
                            "watcher": "code",
                            "scope": "code",
                            "no_rsi_export": False,
                            "severity": "error",
                            "target": str(py_file),
                            "summary": res["summary"],
                            "details": res.get("details", ""),
                            "reproduced_in_sandbox": True,
                        },
                        dedup=dedup,
                        webhook_url=webhook_url,
                        log_path=log_path,
                        send_webhook=send_webhook,
                    )
                )
    if passed_code_targets:
        resolved_case_ids.extend(
            reconcile_recovered_cases(
                sessions_db_path,
                source="code",
                passed_targets=passed_code_targets,
            )
        )

    # 3. Fleet & Service Health
    sweep_status: dict[str, Any] = {}
    fleet_findings = check_fleet_and_services(basalt_url, sweep_status=sweep_status)
    for finding in fleet_findings:
        alerts.append(
            emit_alert(
                finding,
                dedup=dedup,
                webhook_url=webhook_url,
                log_path=log_path,
                send_webhook=send_webhook,
            )
        )
    if sweep_status.get("systemd_user_checked"):
        active_fleet_hashes = {
            str(build_webhook_payload(finding)["issue_hash"])
            for finding in fleet_findings
        }
        resolved_case_ids.extend(
            reconcile_recovered_cases(
                sessions_db_path,
                source="fleet",
                active_issue_hashes=active_fleet_hashes,
            )
        )

    return {
        "yielded_to_basalt": False,
        "alerts": alerts,
        "resolved_case_ids": resolved_case_ids,
    }


def run_daemon(
    *,
    code_repos: list[Path],
    ledger_dir: Path,
    basalt_url: str,
    webhook_url: str,
    dedup: DedupStore,
    debounce_s: float = DEBOUNCE_SECONDS,
    repo_cooldown_s: float = REPO_COOLDOWN_SECONDS,
    health_interval_s: float = HEALTH_INTERVAL_SECONDS,
    sessions_db: Path | None = None,
) -> int:
    stop_flag = False
    sessions_db_path = SESSIONS_DB if sessions_db is None else Path(sessions_db)

    def _handle_sig(_signum: int, _frame: Any) -> None:
        nonlocal stop_flag
        stop_flag = True

    signal.signal(signal.SIGTERM, _handle_sig)
    signal.signal(signal.SIGINT, _handle_sig)

    watcher = InotifyWatcher()
    watched_count = 0
    for repo in code_repos:
        if repo.is_dir():
            watched_count += watcher.add_tree(repo)
    if ledger_dir.is_dir():
        watched_count += watcher.add_tree(ledger_dir)

    print(
        f"[modesty-sentinel] started: {watched_count} dirs watched "
        f"(debounce={debounce_s}s, cooldown={repo_cooldown_s}s, dedup={dedup.window_seconds}s)",
        flush=True,
    )

    pending: dict[Path, float] = {}
    last_repo_check: dict[Path, float] = {}
    last_health_check = 0.0

    try:
        while not stop_flag:
            events = watcher.poll_events(timeout=0.5)
            now = time.monotonic()

            for ev_path, mask in events:
                if mask & IN_ISDIR:
                    continue
                if is_ignored_path(ev_path):
                    continue
                if ev_path.suffix in (".py", ".rs", ".beancount"):
                    pending[ev_path] = now

            # Flush debounced file events when idle
            ready_paths = [p for p, ts in pending.items() if (now - ts) >= debounce_s]
            if ready_paths:
                if is_basalt_active(basalt_url):
                    # Yield priority while Basalt is actively serving a request
                    continue
                for p in ready_paths:
                    pending.pop(p, None)
                    if not p.exists():
                        continue
                    # Ledger watch
                    if p.suffix == ".beancount" and ledger_dir.is_dir() and find_repo_for_path(p, [ledger_dir]):
                        last_t = last_repo_check.get(ledger_dir, 0.0)
                        if (now - last_t) < repo_cooldown_s:
                            # Re-queue so this edit is checked once cooldown expires
                            pending[p] = last_t + repo_cooldown_s - debounce_s
                            continue
                        last_repo_check[ledger_dir] = now
                        res = check_beancount_readonly(p)
                        if not res.get("ok"):
                            emit_alert(
                                {
                                    "watcher": "ledger",
                                    "scope": "accounting",
                                    "no_rsi_export": True,
                                    "severity": "error",
                                    "target": p.name,
                                    "summary": res["summary"],
                                    "details": res.get("details", ""),
                                    "reproduced_in_sandbox": res.get("reproduced_in_sandbox", False),
                                },
                                dedup=dedup,
                                webhook_url=webhook_url,
                            )
                        continue

                    # Code watch
                    repo = find_repo_for_path(p, code_repos)
                    if repo is None:
                        continue
                    last_t = last_repo_check.get(repo, 0.0)
                    if (now - last_t) < repo_cooldown_s:
                        # Re-queue so this edit is checked once cooldown expires
                        pending[p] = last_t + repo_cooldown_s - debounce_s
                        continue
                    last_repo_check[repo] = now

                    if p.suffix == ".py":
                        res = check_python_file_readonly(p)
                        target = str(p)
                    elif p.suffix == ".rs":
                        res = check_rust_repo_readonly(repo)
                        target = str(repo)
                    else:
                        continue

                    if not res.get("ok"):
                        emit_alert(
                            {
                                "watcher": "code",
                                "scope": "code",
                                "no_rsi_export": False,
                                "severity": "error",
                                "target": target,
                                "summary": res["summary"],
                                "details": res.get("details", ""),
                                "reproduced_in_sandbox": res.get("reproduced_in_sandbox", False),
                            },
                            dedup=dedup,
                            webhook_url=webhook_url,
                        )
                    elif res.get("retry"):
                        pending[p] = now + repo_cooldown_s - debounce_s
                    elif not res.get("skipped"):
                        reconcile_recovered_cases(
                            sessions_db_path,
                            source="code",
                            passed_targets={target},
                        )

            # Periodic Fleet & Service Health (every 5 min)
            if (now - last_health_check) >= health_interval_s:
                last_health_check = now
                if not is_basalt_active(basalt_url):
                    sweep_status: dict[str, Any] = {}
                    fleet_findings = check_fleet_and_services(
                        basalt_url, sweep_status=sweep_status
                    )
                    for finding in fleet_findings:
                        emit_alert(finding, dedup=dedup, webhook_url=webhook_url)
                    if sweep_status.get("systemd_user_checked"):
                        active_fleet_hashes = {
                            str(build_webhook_payload(finding)["issue_hash"])
                            for finding in fleet_findings
                        }
                        reconcile_recovered_cases(
                            sessions_db_path,
                            source="fleet",
                            active_issue_hashes=active_fleet_hashes,
                        )
    finally:
        watcher.close()

    return 0


# ---------------------------------------------------------------------------
# Self-Test (Verifies Detection, Dedup, Payload, Inotify, ZERO Disk Mutation)
# ---------------------------------------------------------------------------


def _snapshot_tree(root: Path) -> dict[str, tuple[int, int, str]]:
    snap: dict[str, tuple[int, int, str]] = {}
    for cur, dirs, files in os.walk(root):
        dirs.sort()
        for fn in sorted(files):
            p = Path(cur) / fn
            rel = str(p.relative_to(root))
            st = p.stat()
            h = hashlib.sha256(p.read_bytes()).hexdigest()
            snap[rel] = (st.st_size, st.st_mtime_ns, h)
    return snap


def run_self_test() -> int:
    results: dict[str, Any] = {"ok": False, "checks": {}}
    dedup = DedupStore(":memory:", window_seconds=DEDUP_WINDOW_SECONDS)
    try:
        with tempfile.TemporaryDirectory(prefix="modesty_sentinel_selftest_") as tmp:
            tmp_root = Path(tmp)
            ws_dir = tmp_root / "workspace"
            ws_dir.mkdir()
            inotify_dir = tmp_root / "inotify_probe"
            inotify_dir.mkdir()

            # 1. Seed intentional Python syntax error, valid Python file, and imbalanced .beancount
            broken_py = ws_dir / "broken_mod.py"
            broken_py.write_text("def broken(:\n    return 42\n", encoding="utf-8")

            ok_py = ws_dir / "ok_mod.py"
            ok_py.write_text("def healthy(x: int) -> int:\n    return x + 1\n", encoding="utf-8")

            bad_bc = ws_dir / "imbalanced.beancount"
            bad_bc.write_text(
                'option "operating_currency" "USD"\n'
                "2026-01-01 open Assets:Checking USD\n"
                "2026-01-01 open Expenses:Supplies USD\n\n"
                '2026-01-15 * "Office Depot" "Printer toner"\n'
                "  Expenses:Supplies   100.00 USD\n"
                "  Assets:Checking     -90.00 USD\n",
                encoding="utf-8",
            )

            # Capture exact pre-check workspace snapshot
            before_snap = _snapshot_tree(ws_dir)

            # 2. Verify real ctypes libc inotify_init1 + inotify_add_watch + select
            iw = InotifyWatcher()
            try:
                assert iw.add_dir(inotify_dir, ignore_filter=False), "inotify_add_watch failed"
                probe_file = inotify_dir / "trigger.py"
                probe_file.write_text("x = 1\n", encoding="utf-8")
                evs = iw.poll_events(timeout=1.0)
                seen_names = {p.name for p, _m in evs}
                assert "trigger.py" in seen_names, f"expected trigger.py in inotify events, got {seen_names}"
                results["checks"]["inotify_kernel_event"] = {"pass": True, "events_received": len(evs)}
            finally:
                iw.close()

            # 3. Code watch checks (non-mutating)
            bad_py_res = check_python_file_readonly(broken_py)
            ok_py_res = check_python_file_readonly(ok_py)
            assert bad_py_res["ok"] is False, f"expected syntax error detection, got {bad_py_res}"
            assert ok_py_res["ok"] is True, f"expected ok_mod.py to pass, got {ok_py_res}"
            results["checks"]["python_syntax_detection"] = {
                "pass": True,
                "detected_summary": bad_py_res["summary"],
            }

            # 4. Ledger watch check (read-only)
            bc_res = check_beancount_readonly(bad_bc)
            assert bc_res["ok"] is False, f"expected Beancount imbalance detection, got {bc_res}"
            results["checks"]["beancount_imbalance_detection"] = {
                "pass": True,
                "tool": bc_res["tool"],
                "detected_summary": bc_res["summary"],
            }

            # 5. Deduplication & Webhook Payload Generation
            code_case = {
                "watcher": "code",
                "scope": "code",
                "no_rsi_export": False,
                "severity": "error",
                "target": str(broken_py),
                "summary": bad_py_res["summary"],
                "details": bad_py_res["details"],
                "reproduced_in_sandbox": True,
            }
            ledger_case = {
                "watcher": "ledger",
                "scope": "accounting",
                "no_rsi_export": True,
                "severity": "error",
                "target": bad_bc.name,
                "summary": bc_res["summary"],
                "details": bc_res["details"],
                "reproduced_in_sandbox": bc_res.get("reproduced_in_sandbox", False),
            }

            first = emit_alert(code_case, dedup=dedup, webhook_url="", log_path=None, send_webhook=False)
            second = emit_alert(code_case, dedup=dedup, webhook_url="", log_path=None, send_webhook=False)
            ledger_emit = emit_alert(ledger_case, dedup=dedup, webhook_url="", log_path=None, send_webhook=False)

            assert first["emitted"] is True and first["suppressed_duplicate"] is False
            assert second["emitted"] is False and second["suppressed_duplicate"] is True
            assert first["issue_hash"] == second["issue_hash"]
            assert ledger_emit["emitted"] is True
            assert ledger_emit["scope"] == "accounting"
            assert ledger_emit["no_rsi_export"] is True
            lp = ledger_emit["payload"]
            for req_key in ("title", "source", "summary", "proof", "issue_hash", "severity", "repo_path", "diff"):
                assert req_key in lp, f"missing NewSentinelCase field: {req_key}"
            assert lp["source"] == "ledger"
            assert isinstance(lp["title"], str) and "[Sentinel:ledger]" in lp["title"]
            assert "Office Depot" not in lp["summary"] and "Office Depot" not in lp["proof"]
            assert "Printer toner" not in lp["summary"] and "Printer toner" not in lp["proof"]
            assert "100.00" not in lp["proof"] and "-90.00" not in lp["proof"]

            # Verify exponential backoff on persistent issues (15m -> 60m -> 240m ...)
            bo = DedupStore(":memory:", window_seconds=900, max_window_seconds=86400)
            try:
                assert bo.should_emit("persist-h", now=1000.0) is True
                assert bo.should_emit("persist-h", now=1500.0) is False  # < 15m
                assert bo.should_emit("persist-h", now=1901.0) is True   # > 15m -> 2nd emit (window now 60m)
                assert bo.should_emit("persist-h", now=3000.0) is False  # +18m < 60m
                assert bo.should_emit("persist-h", now=5502.0) is True   # > 60m -> 3rd emit
                bo.clear("persist-h")
                assert bo.should_emit("persist-h", now=5503.0) is True
            finally:
                bo.close()

            results["checks"]["dedup_15m_and_payload"] = {
                "pass": True,
                "code_issue_hash": first["issue_hash"],
                "second_suppressed": second["suppressed_duplicate"],
                "backoff_verified": True,
                "ledger_no_rsi_export": ledger_emit["no_rsi_export"],
                "flat_schema_keys": sorted(lp.keys()),
            }

            # 6. ZERO Disk Mutation Verification
            after_snap = _snapshot_tree(ws_dir)
            assert before_snap == after_snap, (
                f"DISK MUTATION DETECTED!\nBefore: {before_snap}\nAfter:  {after_snap}"
            )
            results["checks"]["zero_disk_mutation"] = {
                "pass": True,
                "files_verified": sorted(after_snap.keys()),
            }

        results["ok"] = True
        print(json.dumps(results, indent=2))
        return 0
    finally:
        dedup.close()


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Pillar 3 — Modesty Ambient OS Sentinel")
    ap.add_argument("--once", action="store_true", help="Run a single non-mutating check pass and exit")
    ap.add_argument("--self-test", action="store_true", help="Run isolated self-test verifying detection, dedup, payload, inotify, and zero disk mutation")
    ap.add_argument("--basalt-url", default=DEFAULT_BASALT_URL, help="Basalt server URL for active-request yielding")
    ap.add_argument("--webhook-url", default=DEFAULT_WEBHOOK_URL, help="Modesty sentinel webhook URL")
    ap.add_argument("--debounce", type=float, default=DEBOUNCE_SECONDS, help="Debounce window in seconds (default: 3.0)")
    ap.add_argument("--repo-cooldown", type=float, default=REPO_COOLDOWN_SECONDS, help="Min seconds between checks per repo (default: 60.0)")
    ap.add_argument("--no-webhook", action="store_true", help="Log alerts locally without POSTing to webhook")
    args = ap.parse_args(argv)

    if args.self_test:
        return run_self_test()

    dedup = DedupStore(SENTINEL_STATE_DB, window_seconds=DEDUP_WINDOW_SECONDS)
    try:
        if args.once:
            out = run_once_pass(
                code_repos=DEFAULT_CODE_REPOS,
                ledger_dir=DEFAULT_LEDGER_DIR,
                basalt_url=args.basalt_url,
                webhook_url=args.webhook_url,
                dedup=dedup,
                log_path=SENTINEL_LOG_JSONL,
                send_webhook=not args.no_webhook,
                sessions_db=SESSIONS_DB,
            )
            print(json.dumps(out, indent=2))
            return 0
        return run_daemon(
            code_repos=DEFAULT_CODE_REPOS,
            ledger_dir=DEFAULT_LEDGER_DIR,
            basalt_url=args.basalt_url,
            webhook_url=args.webhook_url,
            dedup=dedup,
            debounce_s=args.debounce,
            repo_cooldown_s=args.repo_cooldown,
            sessions_db=SESSIONS_DB,
        )
    finally:
        dedup.close()


if __name__ == "__main__":
    raise SystemExit(main())
