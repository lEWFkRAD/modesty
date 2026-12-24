#!/usr/bin/env python3
"""personal-data MCP for Modesty: Jeff's messages, photos, and files.

Zero-dependency stdio MCP (same plumbing as team_wiki_mcp.py). Runs on
onyx as modesty-owner; reaches the Mac mini over key-auth SSH
(owner@100.64.0.23), where Jeff's iMessage database and Photos
library live, along with his contacts, calendar and reminders. Everything
is read-only except `imessage_send`, which is only offered when
MODESTY_PERSONAL_ENABLE_SEND=1 and must be listed in the harness policy's
`confirm_plugin_tools` so each message is approved by Jeff first.

All remote queries, searches, and file transfers pass structured JSON over
stdin to a fixed remote Python helper (no shell interpolation, strict
parameterized SQLite, and realpath confinement).
"""
from __future__ import annotations

import json
import os
import re
import shlex
import subprocess
import sys
import time
import uuid
from pathlib import Path
from typing import Any

MINI = os.environ.get("MODESTY_PERSONAL_MINI_SSH", "owner@100.64.0.23")
SSH_OPTS = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=8"]
CHAT_DB = "/Users/owner/Library/Messages/chat.db"
PHOTOS_DB = "/Users/owner/Pictures/Photos Library.photoslibrary/database/Photos.sqlite"
PHOTOS_ORIGINALS = "/Users/owner/Pictures/Photos Library.photoslibrary/originals"
ALLOWED_MINI_FILE_ROOTS = [
    "/Users/owner/Documents",
    "/Users/owner/Desktop",
    "/Users/owner/Downloads",
]
CONTACTS_GLOB = "/Users/owner/Library/Application Support/AddressBook/Sources/*/AddressBook-v22.abcddb"
CALENDAR_DB = "/Users/owner/Library/Group Containers/group.com.apple.calendar/Calendar.sqlitedb"
REMINDERS_GLOB = "/Users/owner/Library/Group Containers/group.com.apple.reminders/Container_v1/Stores/Data-*.sqlite"
SEND_ENABLED = os.environ.get("MODESTY_PERSONAL_ENABLE_SEND", "").strip() == "1"
MAX_MESSAGE_CHARS = 2000
CONTACT_CACHE_SECS = 600
INBOX = Path.home() / ".modesty" / "personal-inbox"
MAX_FETCH_BYTES = 60 * 1024 * 1024

TOOLS = [
    {
        "name": "imessage_recent",
        "description": (
            "Jeff's most recent iMessages/SMS from the Mac mini, newest first: "
            "when, who (or 'me'), and the text. Read-only."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {"limit": {"type": "integer", "description": "How many (default 20, max 50)"}},
            "additionalProperties": False,
        },
    },
    {
        "name": "imessage_search",
        "description": "Search Jeff's message history for a word or phrase. Read-only.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": {"type": "string"},
                "limit": {"type": "integer", "description": "Max results (default 20, max 50)"},
            },
            "required": ["query"],
            "additionalProperties": False,
        },
    },
    {
        "name": "imessage_chats",
        "description": "Jeff's conversations, most recently active first, with participant info.",
        "inputSchema": {
            "type": "object",
            "properties": {"limit": {"type": "integer", "description": "How many (default 20, max 50)"}},
            "additionalProperties": False,
        },
    },
    {
        "name": "photos_recent",
        "description": (
            "Jeff's most recent photos from the Photos library on the Mac mini: "
            "id, date, filename, dimensions. Use photo_fetch with an id to get the file."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {"limit": {"type": "integer", "description": "How many (default 20, max 50)"}},
            "additionalProperties": False,
        },
    },
    {
        "name": "photo_fetch",
        "description": (
            "Copy one photo (by the id from photos_recent) from the Mac mini to "
            "onyx and return its local path, ready to attach or inspect."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {"id": {"type": "integer", "description": "The asset id from photos_recent"}},
            "required": ["id"],
            "additionalProperties": False,
        },
    },
    {
        "name": "files_search",
        "description": (
            "Find Jeff's files by name across onyx and the Mac mini "
            "(Documents, Desktop, Downloads). Returns machine and path."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "Filename substring to look for"},
                "limit": {"type": "integer", "description": "Max results (default 30, max 60)"},
            },
            "required": ["query"],
            "additionalProperties": False,
        },
    },
    {
        "name": "file_fetch",
        "description": (
            "Copy a file found by files_search from the Mac mini to onyx and "
            "return its local path. (onyx paths are already local; use them directly.)"
        ),
        "inputSchema": {
            "type": "object",
            "properties": {"path": {"type": "string", "description": "The mini path from files_search"}},
            "required": ["path"],
            "additionalProperties": False,
        },
    },
    {
        "name": "contacts_search",
        "description": (
            "Look up people in Jeff's contacts by name, company, phone number, or "
            "email. Returns names with their phone numbers and emails. Read-only."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": {"type": "string"},
                "limit": {"type": "integer", "description": "Max results (default 10, max 30)"},
            },
            "required": ["query"],
            "additionalProperties": False,
        },
    },
    {
        "name": "calendar_events",
        "description": (
            "Jeff's Apple Calendar events (all accounts synced to the Mac mini), "
            "soonest first, with repeating events expanded. Read-only."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "days_ahead": {"type": "integer", "description": "Days forward from today (default 7, max 60)"},
                "days_back": {"type": "integer", "description": "Days back from today (default 0, max 30)"},
                "query": {"type": "string", "description": "Only events whose title or location contains this"},
                "limit": {"type": "integer", "description": "Max results (default 40, max 100)"},
            },
            "additionalProperties": False,
        },
    },
    {
        "name": "reminders_list",
        "description": "Jeff's Apple Reminders, due-soonest first. Open ones unless include_completed. Read-only.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "include_completed": {"type": "boolean"},
                "limit": {"type": "integer", "description": "Max results (default 30, max 100)"},
            },
            "additionalProperties": False,
        },
    },
]

SEND_TOOL = {
    "name": "imessage_send",
    "description": (
        "Send one iMessage from Jeff's account to one person. This goes out to a "
        "real person as Jeff, so Jeff approves every message before it is sent. "
        "`to` is a phone number or email (use contacts_search to find it)."
    ),
    "inputSchema": {
        "type": "object",
        "properties": {
            "to": {"type": "string", "description": "Phone number (with country code) or iMessage email"},
            "text": {"type": "string", "description": "The message, plain text"},
        },
        "required": ["to", "text"],
        "additionalProperties": False,
    },
}
if SEND_ENABLED:
    TOOLS.append(SEND_TOOL)

# Tools that only read. The fetch tools copy a file onto this machine and
# imessage_send reaches another person, so none of those claim to be read-only.
_NOT_READ_ONLY = {"photo_fetch", "file_fetch", "imessage_send"}
for _spec in TOOLS:
    _spec["annotations"] = {"readOnlyHint": _spec["name"] not in _NOT_READ_ONLY}

_REMOTE_SQL_SCRIPT = (
    "import json, sqlite3, sys, urllib.parse\n"
    "req = json.load(sys.stdin)\n"
    "db = req['db']\n"
    "sql = req['sql']\n"
    "params = req.get('params') or []\n"
    "uri = 'file:' + urllib.parse.quote(db, safe='/') + '?mode=ro'\n"
    "conn = sqlite3.connect(uri, uri=True, timeout=10.0)\n"
    "conn.row_factory = sqlite3.Row\n"
    "try:\n"
    "    rows = [dict(r) for r in conn.execute(sql, params).fetchall()]\n"
    "finally:\n"
    "    conn.close()\n"
    "json.dump({'ok': True, 'rows': rows}, sys.stdout, ensure_ascii=False)\n"
)

# Same as above, across every database a glob matches (contacts and reminders
# keep one store per account). A store that fails to open is skipped.
_REMOTE_MULTI_SQL_SCRIPT = (
    "import glob, json, sqlite3, sys, urllib.parse\n"
    "req = json.load(sys.stdin)\n"
    "params = req.get('params') or []\n"
    "rows, opened, errors = [], 0, []\n"
    "for db in sorted(glob.glob(req['glob'])):\n"
    "    uri = 'file:' + urllib.parse.quote(db, safe='/') + '?mode=ro'\n"
    "    try:\n"
    "        conn = sqlite3.connect(uri, uri=True, timeout=10.0)\n"
    "        conn.row_factory = sqlite3.Row\n"
    "        try:\n"
    "            rows.extend(dict(r) for r in conn.execute(req['sql'], params).fetchall())\n"
    "            opened += 1\n"
    "        finally:\n"
    "            conn.close()\n"
    "    except sqlite3.Error as e:\n"
    "        errors.append(str(e))\n"
    "json.dump({'ok': True, 'rows': rows, 'opened': opened, 'errors': errors}, sys.stdout, ensure_ascii=False)\n"
)

# The recipient and text reach AppleScript as arguments, never as script text.
_SEND_APPLESCRIPT = (
    "on run argv\n"
    "  set theTo to item 1 of argv\n"
    "  set theText to item 2 of argv\n"
    "  tell application \"Messages\"\n"
    "    set theService to 1st account whose service type = iMessage\n"
    "    send theText to participant theTo of theService\n"
    "  end tell\n"
    "end run\n"
)

_REMOTE_SEND_SCRIPT = (
    "import json, subprocess, sys\n"
    "req = json.load(sys.stdin)\n"
    "r = subprocess.run(['/usr/bin/osascript', '-e', req['script'], req['to'], req['text']],\n"
    "                   capture_output=True, timeout=40)\n"
    "json.dump({'rc': r.returncode, 'err': r.stderr.decode('utf-8', 'replace')[:500]}, sys.stdout)\n"
)

_REMOTE_SEARCH_SCRIPT = (
    "import datetime, json, os, sys\n"
    "req = json.load(sys.stdin)\n"
    "q = str(req.get('query') or '').lower()\n"
    "limit = max(1, min(int(req.get('limit') or 60), 200))\n"
    "roots = req.get('roots') or []\n"
    "out = []\n"
    "for root in roots:\n"
    "    root_real = os.path.realpath(os.path.expanduser(root))\n"
    "    if not os.path.isdir(root_real):\n"
    "        continue\n"
    "    base_depth = root_real.rstrip(os.sep).count(os.sep)\n"
    "    for dirpath, dirnames, filenames in os.walk(root_real, followlinks=False):\n"
    "        depth = dirpath.rstrip(os.sep).count(os.sep) - base_depth\n"
    "        dirnames[:] = [d for d in dirnames if not d.startswith('.')]\n"
    "        if depth >= 4:\n"
    "            dirnames[:] = []\n"
    "        for fn in filenames:\n"
    "            if q in fn.lower():\n"
    "                full = os.path.join(dirpath, fn)\n"
    "                try:\n"
    "                    st = os.lstat(full)\n"
    "                    if not os.path.isfile(full) or os.path.islink(full):\n"
    "                        continue\n"
    "                    mod = datetime.datetime.fromtimestamp(st.st_mtime).strftime('%Y-%m-%d')\n"
    "                    out.append({'path': full, 'bytes': int(st.st_size), 'modified': mod})\n"
    "                    if len(out) >= limit:\n"
    "                        break\n"
    "                except OSError:\n"
    "                    continue\n"
    "        if len(out) >= limit:\n"
    "            break\n"
    "    if len(out) >= limit:\n"
    "        break\n"
    "json.dump({'ok': True, 'files': out}, sys.stdout, ensure_ascii=False)\n"
)

_REMOTE_FETCH_SCRIPT = (
    "import json, os, stat, sys\n"
    "req = json.load(sys.stdin)\n"
    "raw_path = str(req.get('path') or '')\n"
    "roots = [os.path.realpath(os.path.expanduser(r)) for r in (req.get('roots') or [])]\n"
    "max_bytes = int(req.get('max_bytes') or 0)\n"
    "if not raw_path or '\\x00' in raw_path:\n"
    "    sys.stderr.write('ERR:INVALID_PATH\\n'); sys.exit(2)\n"
    "real = os.path.realpath(raw_path)\n"
    "allowed = any(real == r or real.startswith(r + os.sep) for r in roots)\n"
    "if not allowed:\n"
    "    sys.stderr.write('ERR:OUTSIDE_ALLOWED_ROOTS\\n'); sys.exit(3)\n"
    "try:\n"
    "    fd = os.open(real, os.O_RDONLY)\n"
    "except FileNotFoundError:\n"
    "    sys.stderr.write('ERR:ABSENT\\n'); sys.exit(4)\n"
    "except OSError as e:\n"
    "    sys.stderr.write(f'ERR:OPEN:{e}\\n'); sys.exit(5)\n"
    "try:\n"
    "    st = os.fstat(fd)\n"
    "    if not stat.S_ISREG(st.st_mode):\n"
    "        sys.stderr.write('ERR:NOT_REGULAR_FILE\\n'); sys.exit(6)\n"
    "    if max_bytes > 0 and st.st_size > max_bytes:\n"
    "        sys.stderr.write(f'ERR:TOO_LARGE:{st.st_size}\\n'); sys.exit(7)\n"
    "    rem = max_bytes if max_bytes > 0 else st.st_size\n"
    "    with os.fdopen(fd, 'rb') as f:\n"
    "        fd = -1\n"
    "        while True:\n"
    "            chunk = f.read(65536)\n"
    "            if not chunk:\n"
    "                break\n"
    "            rem -= len(chunk)\n"
    "            if rem < 0:\n"
    "                sys.stderr.write('ERR:TOO_LARGE_STREAM\\n'); sys.exit(7)\n"
    "            sys.stdout.buffer.write(chunk)\n"
    "    sys.stdout.buffer.flush()\n"
    "finally:\n"
    "    if fd >= 0:\n"
    "        os.close(fd)\n"
)


def _send(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def _run(cmd: list[str], *, input_bytes: bytes | None = None, timeout: int = 45) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, input=input_bytes, capture_output=True, timeout=timeout)


def _ssh_python(script: str, payload: dict[str, Any], *, timeout: int = 45) -> subprocess.CompletedProcess:
    """Invoke python3 on the Mac mini with a fixed script and JSON on stdin (no shell interpolation)."""
    raw_in = json.dumps(payload, ensure_ascii=False).encode("utf-8")
    # Pass script as a single-quoted constant argument; user data goes ONLY via stdin JSON.
    # ssh joins argv with spaces and hands it to the remote login shell, so the
    # script must be shell-quoted or zsh will mangle it (globs, word-splitting).
    remote_cmd = " ".join(["python3", "-I", "-c", shlex.quote(script)])
    return _run(
        ["ssh", *SSH_OPTS, MINI, remote_cmd],
        input_bytes=raw_in,
        timeout=timeout,
    )


def _ssh_sql(db: str, sql: str, params: list[Any] | None = None) -> list[dict[str, Any]]:
    """Run a read-only parameterized sqlite query on the mini and return JSON rows."""
    r = _ssh_python(_REMOTE_SQL_SCRIPT, {"db": db, "sql": sql, "params": params or []})
    err = r.stderr.decode("utf-8", "replace").strip()
    out = r.stdout.decode("utf-8", "replace").strip()
    if "authorization denied" in err.lower() or "unable to open" in err.lower() or "operation not permitted" in err.lower():
        raise RuntimeError(
            "macOS privacy (TCC) is blocking SSH access to this database. "
            "One-time fix for Jeff on the Mac mini: System Settings > "
            "Privacy & Security > Full Disk Access > add "
            "/usr/libexec/sshd-keygen-wrapper (press Cmd+Shift+G to type "
            "the path), toggle it on, then ask again."
        )
    if r.returncode != 0 or not out:
        raise RuntimeError(f"mini sqlite failed: {err or f'exit {r.returncode}'}")
    data = json.loads(out)
    return list(data.get("rows") or [])


def _ssh_sql_all(db_glob: str, sql: str, params: list[Any] | None = None) -> list[dict[str, Any]]:
    """Run one read-only query against every database matching a glob on the mini."""
    r = _ssh_python(_REMOTE_MULTI_SQL_SCRIPT, {"glob": db_glob, "sql": sql, "params": params or []})
    out = r.stdout.decode("utf-8", "replace").strip()
    if r.returncode != 0 or not out:
        err = r.stderr.decode("utf-8", "replace").strip()
        raise RuntimeError(f"mini sqlite failed: {err or f'exit {r.returncode}'}")
    data = json.loads(out)
    if not data.get("opened"):
        errors = "; ".join(data.get("errors") or []) or "no database found"
        raise RuntimeError(f"could not open that data on the Mac mini: {errors}")
    return list(data.get("rows") or [])


def _int_arg(args: dict[str, Any], key: str, default: int, low: int, cap: int) -> int:
    try:
        n = int(args.get(key) if args.get(key) is not None else default)
    except Exception:
        n = default
    return max(low, min(n, cap))


def _limit(args: dict[str, Any], default: int, cap: int) -> int:
    try:
        n = int(args.get("limit") or default)
    except Exception:
        n = default
    return max(1, min(n, cap))


def _escape_like(value: str) -> str:
    return value.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")


def _sanitize_local_filename(raw_name: str) -> str:
    base = os.path.basename(raw_name.replace("\\", "/")).strip()
    safe = re.sub(r"[^A-Za-z0-9._-]+", "_", base).strip("._")
    if not safe:
        safe = "file"
    if len(safe) > 120:
        stem, ext = os.path.splitext(safe)
        safe = stem[: 120 - len(ext[:16])] + ext[:16]
    return safe


WHEN = "datetime(m.date/1000000000 + 978307200, 'unixepoch', 'localtime')"


def _tool_imessage_recent(args: dict[str, Any]) -> dict[str, Any]:
    n = _limit(args, 20, 50)
    rows = _ssh_sql(
        CHAT_DB,
        f"SELECT {WHEN} AS when_sent, m.is_from_me AS from_me, "
        "COALESCE(h.id, c.chat_identifier, '') AS who, "
        "m.text AS text FROM message m "
        "LEFT JOIN handle h ON h.ROWID = m.handle_id "
        "LEFT JOIN chat_message_join cmj ON cmj.message_id = m.ROWID "
        "LEFT JOIN chat c ON c.ROWID = cmj.chat_id "
        "ORDER BY m.date DESC LIMIT ?",
        [n],
    )
    for row in rows:
        if row.get("text") is None:
            row["text"] = "(rich message or attachment; no plain text stored)"
    _add_names(rows, "who")
    return {"ok": True, "messages": rows}


def _tool_imessage_search(args: dict[str, Any]) -> dict[str, Any]:
    query = str(args.get("query") or "").strip()
    if not query:
        return {"ok": False, "error": "query is required"}
    n = _limit(args, 20, 50)
    pattern = f"%{_escape_like(query)}%"
    rows = _ssh_sql(
        CHAT_DB,
        f"SELECT {WHEN} AS when_sent, m.is_from_me AS from_me, "
        "COALESCE(h.id, '') AS who, m.text AS text FROM message m "
        "LEFT JOIN handle h ON h.ROWID = m.handle_id "
        "WHERE m.text LIKE ? ESCAPE '\\' ORDER BY m.date DESC LIMIT ?",
        [pattern, n],
    )
    _add_names(rows, "who")
    return {"ok": True, "messages": rows}


def _tool_imessage_chats(args: dict[str, Any]) -> dict[str, Any]:
    n = _limit(args, 20, 50)
    rows = _ssh_sql(
        CHAT_DB,
        "SELECT c.display_name AS name, c.chat_identifier AS identifier, "
        "datetime(MAX(m.date)/1000000000 + 978307200, 'unixepoch', 'localtime') AS last_active, "
        "COUNT(m.ROWID) AS message_count FROM chat c "
        "JOIN chat_message_join cmj ON cmj.chat_id = c.ROWID "
        "JOIN message m ON m.ROWID = cmj.message_id "
        "GROUP BY c.ROWID ORDER BY MAX(m.date) DESC LIMIT ?",
        [n],
    )
    _add_names(rows, "identifier")
    return {"ok": True, "chats": rows}


def _tool_photos_recent(args: dict[str, Any]) -> dict[str, Any]:
    n = _limit(args, 20, 50)
    rows = _ssh_sql(
        PHOTOS_DB,
        "SELECT Z_PK AS id, "
        "datetime(ZDATECREATED + 978307200, 'unixepoch', 'localtime') AS taken, "
        "ZFILENAME AS filename, ZWIDTH AS width, ZHEIGHT AS height, "
        "ZKIND AS kind FROM ZASSET "
        "WHERE ZTRASHEDSTATE = 0 ORDER BY ZDATECREATED DESC LIMIT ?",
        [n],
    )
    return {"ok": True, "photos": rows}


def _fetch_from_mini(remote_path: str, allowed_roots: list[str]) -> dict[str, Any]:
    INBOX.mkdir(parents=True, exist_ok=True)
    try:
        os.chmod(INBOX, 0o700)
    except OSError:
        pass
    r = _ssh_python(
        _REMOTE_FETCH_SCRIPT,
        {"path": remote_path, "roots": allowed_roots, "max_bytes": MAX_FETCH_BYTES},
        timeout=120,
    )
    err = r.stderr.decode("utf-8", "replace").strip()
    if r.returncode != 0:
        if "ERR:ABSENT" in err:
            raise FileNotFoundError(remote_path)
        if "ERR:OUTSIDE_ALLOWED_ROOTS" in err:
            raise PermissionError("Refused: path is outside allowed Mac mini directories")
        if "ERR:TOO_LARGE" in err:
            raise RuntimeError(f"file too large to fetch (limit {MAX_FETCH_BYTES} bytes): {err}")
        raise RuntimeError(f"remote fetch failed: {err or f'exit {r.returncode}'}")
    data = r.stdout
    if len(data) > MAX_FETCH_BYTES:
        raise RuntimeError(f"file too large to fetch ({len(data)} bytes)")
    safe_name = _sanitize_local_filename(remote_path)
    dest = INBOX / f"{uuid.uuid4().hex[:8]}_{safe_name}"
    fd = os.open(dest, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "wb") as f:
            fd = -1
            f.write(data)
    finally:
        if fd >= 0:
            os.close(fd)
    return {"ok": True, "path": str(dest), "bytes": len(data)}


def _tool_photo_fetch(args: dict[str, Any]) -> dict[str, Any]:
    try:
        asset_id = int(args.get("id") or 0)
    except Exception:
        return {"ok": False, "error": "id must be an integer"}
    if asset_id <= 0:
        return {"ok": False, "error": "id is required"}
    rows = _ssh_sql(
        PHOTOS_DB,
        "SELECT ZFILENAME AS filename FROM ZASSET WHERE Z_PK = ?",
        [asset_id],
    )
    if not rows:
        return {"ok": False, "error": f"no photo with id {asset_id}"}
    filename = str(rows[0].get("filename") or "")
    if not filename or "/" in filename or "\\" in filename or ".." in filename or "\x00" in filename:
        return {"ok": False, "error": "invalid photo filename in catalog"}
    remote = f"{PHOTOS_ORIGINALS}/{filename[0]}/{filename}"
    try:
        out = _fetch_from_mini(remote, [PHOTOS_ORIGINALS])
    except FileNotFoundError:
        return {
            "ok": False,
            "error": (
                "That photo's original file is not on the Mac mini. The mini's "
                "Photos library is a metadata catalog (dates and names read "
                "fine); the image files themselves live in iCloud and on "
                "Jeff's phone. Send it from the phone app's photo library "
                "instead."
            ),
        }
    out["filename"] = filename
    return out


def _tool_files_search(args: dict[str, Any]) -> dict[str, Any]:
    query = str(args.get("query") or "").strip()
    if not query:
        return {"ok": False, "error": "query is required"}
    n = _limit(args, 30, 60)
    results: list[dict[str, Any]] = []
    # onyx local roots (pure Python walk — no shell/find pattern issues)
    q_low = query.lower()
    for sub in ("Documents", "Desktop", "Downloads"):
        root = Path.home() / sub
        if not root.is_dir():
            continue
        root_real = os.path.realpath(str(root))
        base_depth = root_real.rstrip(os.sep).count(os.sep)
        for dirpath, dirnames, filenames in os.walk(root_real, followlinks=False):
            depth = dirpath.rstrip(os.sep).count(os.sep) - base_depth
            dirnames[:] = [d for d in dirnames if not d.startswith(".")]
            if depth >= 4:
                dirnames[:] = []
            for fn in filenames:
                if q_low in fn.lower():
                    full = os.path.join(dirpath, fn)
                    try:
                        if os.path.islink(full) or not os.path.isfile(full):
                            continue
                        st = os.lstat(full)
                        import datetime as _dt
                        mod = _dt.datetime.fromtimestamp(st.st_mtime).strftime("%Y-%m-%d")
                        results.append(
                            {"machine": "onyx", "path": full, "bytes": int(st.st_size), "modified": mod}
                        )
                    except OSError:
                        continue
            if len(results) >= n * 2:
                break
    # mini roots via safe stdin-JSON remote python3
    r = _ssh_python(
        _REMOTE_SEARCH_SCRIPT,
        {"query": query, "limit": n, "roots": ALLOWED_MINI_FILE_ROOTS},
        timeout=40,
    )
    if r.returncode == 0 and r.stdout.strip():
        try:
            payload = json.loads(r.stdout.decode("utf-8", "replace"))
            for item in payload.get("files") or []:
                results.append(
                    {
                        "machine": "mac-mini",
                        "path": item.get("path", ""),
                        "bytes": int(item.get("bytes") or 0),
                        "modified": item.get("modified", ""),
                    }
                )
        except Exception:
            pass
    return {"ok": True, "files": results[:n], "total": len(results)}


def _tool_file_fetch(args: dict[str, Any]) -> dict[str, Any]:
    path = str(args.get("path") or "").strip()
    if not path or "\x00" in path:
        return {"ok": False, "error": "path is required"}
    norm = os.path.normpath(path)
    if not any(norm == root or norm.startswith(root + "/") for root in ALLOWED_MINI_FILE_ROOTS):
        return {
            "ok": False,
            "error": "file_fetch is confined to Mac mini Documents, Desktop, or Downloads paths",
        }
    return _fetch_from_mini(path, ALLOWED_MINI_FILE_ROOTS)


# ---------------------------------------------------------------------------
# Contacts
# ---------------------------------------------------------------------------

_EMAIL_RE = re.compile(r"^[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}$")
_contact_cache: dict[str, Any] = {"at": 0.0, "index": {}}


def _handle_key(handle: str) -> str:
    """Fold a phone number or email so the same person matches however it is written."""
    h = str(handle or "").strip()
    if "@" in h:
        return h.lower()
    digits = re.sub(r"\D", "", h)
    return digits[-10:] if len(digits) >= 7 else ""


def _contact_name(row: dict[str, Any]) -> str:
    name = " ".join(str(row.get(k) or "").strip() for k in ("first", "last")).strip()
    return name or str(row.get("org") or "").strip()


def _contact_index() -> dict[str, str]:
    """Phone/email -> contact name, cached briefly so message lists cost one lookup."""
    now = time.monotonic()
    if _contact_cache["index"] and now - _contact_cache["at"] < CONTACT_CACHE_SECS:
        return _contact_cache["index"]
    rows = _ssh_sql_all(
        CONTACTS_GLOB,
        "SELECT r.ZFIRSTNAME AS first, r.ZLASTNAME AS last, r.ZORGANIZATION AS org, "
        "p.ZFULLNUMBER AS handle FROM ZABCDPHONENUMBER p JOIN ZABCDRECORD r ON r.Z_PK = p.ZOWNER "
        "UNION ALL "
        "SELECT r.ZFIRSTNAME, r.ZLASTNAME, r.ZORGANIZATION, e.ZADDRESS "
        "FROM ZABCDEMAILADDRESS e JOIN ZABCDRECORD r ON r.Z_PK = e.ZOWNER",
    )
    index: dict[str, str] = {}
    for row in rows:
        key, name = _handle_key(row.get("handle") or ""), _contact_name(row)
        if key and name:
            index.setdefault(key, name)
    _contact_cache.update(at=now, index=index)
    return index


def _add_names(rows: list[dict[str, Any]], field: str) -> None:
    """Add a `name` beside a phone/email when it is in contacts. Never fails the caller."""
    try:
        index = _contact_index()
    except Exception:
        return
    for row in rows:
        name = index.get(_handle_key(str(row.get(field) or "")))
        if name:
            row["name"] = name


def _tool_contacts_search(args: dict[str, Any]) -> dict[str, Any]:
    query = str(args.get("query") or "").strip()
    if not query:
        return {"ok": False, "error": "query is required"}
    n = _limit(args, 10, 30)
    pattern = f"%{_escape_like(query)}%"
    digits = re.sub(r"\D", "", query)
    # A query with no digits must not match every phone number.
    phone_pattern = f"%{digits}%" if len(digits) >= 3 else "\x00"
    bare_number = (
        "replace(replace(replace(replace(replace(replace(p.ZFULLNUMBER,"
        "' ',''),'-',''),'(',''),')',''),'+',''),'.','')"
    )
    rows = _ssh_sql_all(
        CONTACTS_GLOB,
        "SELECT r.ZFIRSTNAME AS first, r.ZLASTNAME AS last, r.ZORGANIZATION AS org, "
        "(SELECT group_concat(p.ZFULLNUMBER, ', ') FROM ZABCDPHONENUMBER p WHERE p.ZOWNER = r.Z_PK) AS phones, "
        "(SELECT group_concat(e.ZADDRESS, ', ') FROM ZABCDEMAILADDRESS e WHERE e.ZOWNER = r.Z_PK) AS emails "
        "FROM ZABCDRECORD r WHERE "
        "(COALESCE(r.ZFIRSTNAME,'') || ' ' || COALESCE(r.ZLASTNAME,'')) LIKE ? ESCAPE '\\' "
        "OR COALESCE(r.ZORGANIZATION,'') LIKE ? ESCAPE '\\' "
        "OR EXISTS (SELECT 1 FROM ZABCDEMAILADDRESS e WHERE e.ZOWNER = r.Z_PK AND e.ZADDRESS LIKE ? ESCAPE '\\') "
        f"OR EXISTS (SELECT 1 FROM ZABCDPHONENUMBER p WHERE p.ZOWNER = r.Z_PK AND {bare_number} LIKE ?) "
        "ORDER BY r.ZLASTNAME, r.ZFIRSTNAME LIMIT ?",
        [pattern, pattern, pattern, phone_pattern, n],
    )
    people = [
        {
            "name": _contact_name(row),
            "company": row.get("org") or "",
            "phones": row.get("phones") or "",
            "emails": row.get("emails") or "",
        }
        for row in rows
        if _contact_name(row)
    ]
    return {"ok": True, "contacts": people[:n]}


# ---------------------------------------------------------------------------
# Calendar and reminders
# ---------------------------------------------------------------------------

# Apple stores these as seconds since 2001-01-01 UTC. All-day events run from
# local midnight to 23:59:59 on their last day, so they show as dates only.
_OCC_START = "COALESCE(oc.occurrence_start_date, oc.occurrence_date)"
_OCC_END = f"COALESCE(oc.occurrence_end_date, {_OCC_START} + (ci.end_date - ci.start_date))"


def _tool_calendar_events(args: dict[str, Any]) -> dict[str, Any]:
    ahead = _int_arg(args, "days_ahead", 7, 0, 60)
    back = _int_arg(args, "days_back", 0, 0, 30)
    n = _limit(args, 40, 100)
    query = str(args.get("query") or "").strip()
    pattern = f"%{_escape_like(query)}%" if query else "%"
    rows = _ssh_sql(
        CALENDAR_DB,
        "SELECT CASE WHEN ci.all_day = 1 "
        f"THEN date({_OCC_START} + 978307200, 'unixepoch', 'localtime') "
        f"ELSE datetime({_OCC_START} + 978307200, 'unixepoch', 'localtime') END AS starts, "
        "CASE WHEN ci.all_day = 1 "
        f"THEN date({_OCC_END} + 978307200, 'unixepoch', 'localtime') "
        f"ELSE datetime({_OCC_END} + 978307200, 'unixepoch', 'localtime') END AS ends, "
        "ci.all_day AS all_day, ci.summary AS title, c.title AS calendar, "
        "COALESCE(l.title, '') AS location "
        "FROM OccurrenceCache oc "
        "JOIN CalendarItem ci ON ci.ROWID = oc.event_id "
        "LEFT JOIN Calendar c ON c.ROWID = ci.calendar_id "
        "LEFT JOIN Location l ON l.ROWID = ci.location_id "
        "WHERE COALESCE(ci.hidden, 0) = 0 "
        f"AND {_OCC_START} + 978307200 >= CAST(strftime('%s', 'now', 'localtime', 'start of day', ?, 'utc') AS INTEGER) "
        f"AND {_OCC_START} + 978307200 < CAST(strftime('%s', 'now', 'localtime', 'start of day', ?, 'utc') AS INTEGER) "
        "AND (COALESCE(ci.summary, '') LIKE ? ESCAPE '\\' OR COALESCE(l.title, '') LIKE ? ESCAPE '\\') "
        f"GROUP BY oc.event_id, {_OCC_START} ORDER BY {_OCC_START} LIMIT ?",
        [f"-{back} days", f"+{ahead + 1} days", pattern, pattern, n],
    )
    for row in rows:
        row["all_day"] = bool(row.get("all_day"))
    return {"ok": True, "events": rows, "window": {"days_back": back, "days_ahead": ahead}}


def _tool_reminders_list(args: dict[str, Any]) -> dict[str, Any]:
    n = _limit(args, 30, 100)
    include_completed = bool(args.get("include_completed"))
    rows = _ssh_sql_all(
        REMINDERS_GLOB,
        "SELECT r.ZTITLE AS title, COALESCE(l.ZNAME, '') AS list, "
        "CASE WHEN r.ZDUEDATE IS NULL THEN NULL WHEN r.ZALLDAY = 1 "
        "THEN date(r.ZDUEDATE + 978307200, 'unixepoch', 'localtime') "
        "ELSE datetime(r.ZDUEDATE + 978307200, 'unixepoch', 'localtime') END AS due, "
        "r.ZCOMPLETED AS completed, r.ZFLAGGED AS flagged "
        "FROM ZREMCDREMINDER r LEFT JOIN ZREMCDBASELIST l ON l.Z_PK = r.ZLIST "
        "WHERE COALESCE(r.ZMARKEDFORDELETION, 0) = 0 AND r.ZTITLE IS NOT NULL "
        "AND (? = 1 OR COALESCE(r.ZCOMPLETED, 0) = 0) LIMIT 500",
        [1 if include_completed else 0],
    )
    for row in rows:
        row["completed"] = bool(row.get("completed"))
        row["flagged"] = bool(row.get("flagged"))
    # Stores are queried one at a time, so order and trim here: dated first, soonest first.
    rows.sort(key=lambda r: (r.get("due") is None, r.get("due") or "", r.get("title") or ""))
    return {"ok": True, "reminders": rows[:n]}


# ---------------------------------------------------------------------------
# Sending
# ---------------------------------------------------------------------------


def _normalize_recipient(raw: str) -> str | None:
    """Return a phone number or email Messages can address, or None if it is neither."""
    value = str(raw or "").strip()
    if _EMAIL_RE.match(value):
        return value
    if re.fullmatch(r"\+?[\d\s().-]+", value):
        digits = re.sub(r"\D", "", value)
        if 10 <= len(digits) <= 15:
            # A bare ten-digit number is a US number on Jeff's account.
            if not value.startswith("+") and len(digits) == 10:
                return "+1" + digits
            return "+" + digits
    return None


def _tool_imessage_send(args: dict[str, Any]) -> dict[str, Any]:
    if not SEND_ENABLED:
        return {"ok": False, "error": "sending is switched off (MODESTY_PERSONAL_ENABLE_SEND is not 1)"}
    to = _normalize_recipient(args.get("to") or "")
    if to is None:
        return {
            "ok": False,
            "error": "`to` must be one phone number (with country code) or one email; look it up with contacts_search",
        }
    text = str(args.get("text") or "")
    if not text.strip():
        return {"ok": False, "error": "text is required"}
    if len(text) > MAX_MESSAGE_CHARS or "\x00" in text:
        return {"ok": False, "error": f"text must be plain and at most {MAX_MESSAGE_CHARS} characters"}
    r = _ssh_python(_REMOTE_SEND_SCRIPT, {"script": _SEND_APPLESCRIPT, "to": to, "text": text}, timeout=60)
    out = r.stdout.decode("utf-8", "replace").strip()
    if r.returncode != 0 or not out:
        err = r.stderr.decode("utf-8", "replace").strip()
        return {"ok": False, "sent": False, "error": f"could not reach Messages on the Mac mini: {err or r.returncode}"}
    res = json.loads(out)
    if res.get("rc") != 0:
        err = str(res.get("err") or "").strip()
        if "-1743" in err or "not authorized" in err.lower() or "not allowed" in err.lower():
            return {
                "ok": False,
                "sent": False,
                "error": (
                    "macOS has not yet allowed remote control of Messages. One-time fix "
                    "for Jeff on the Mac mini: System Settings > Privacy & Security > "
                    "Automation > allow sshd-keygen-wrapper to control Messages (or click "
                    "OK on the prompt waiting on the mini's screen), then try again."
                ),
            }
        return {"ok": False, "sent": False, "error": f"Messages refused the send: {err or 'unknown error'}"}
    # Messages accepted it. Look for it in the history so the answer says what happened.
    status = "handed to Messages"
    try:
        time.sleep(2)
        rows = _ssh_sql(
            CHAT_DB,
            "SELECT m.is_sent AS is_sent, m.is_delivered AS is_delivered, m.error AS error "
            "FROM message m WHERE m.is_from_me = 1 AND m.text = ? "
            "AND m.date/1000000000 + 978307200 > CAST(strftime('%s', 'now') AS INTEGER) - 120 "
            "ORDER BY m.date DESC LIMIT 1",
            [text],
        )
        if rows:
            row = rows[0]
            if row.get("error"):
                status = f"Messages reports error {row['error']}: likely not delivered (is this person on iMessage?)"
            elif row.get("is_delivered"):
                status = "delivered"
            elif row.get("is_sent"):
                status = "sent"
    except Exception:
        pass
    return {"ok": True, "sent": True, "to": to, "status": status}


_DISPATCH = {
    "contacts_search": _tool_contacts_search,
    "calendar_events": _tool_calendar_events,
    "reminders_list": _tool_reminders_list,
    "imessage_send": _tool_imessage_send,
    "imessage_recent": _tool_imessage_recent,
    "imessage_search": _tool_imessage_search,
    "imessage_chats": _tool_imessage_chats,
    "photos_recent": _tool_photos_recent,
    "photo_fetch": _tool_photo_fetch,
    "files_search": _tool_files_search,
    "file_fetch": _tool_file_fetch,
}


def _call_tool(name: str, args: dict[str, Any]) -> dict[str, Any]:
    fn = _DISPATCH.get(name)
    if fn is None:
        return {"ok": False, "error": f"unknown tool: {name}"}
    try:
        return fn(args or {})
    except Exception as exc:
        return {"ok": False, "error": str(exc)}


def main() -> None:
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except Exception:
            continue
        msg_id = msg.get("id")
        method = msg.get("method")
        params = msg.get("params") or {}
        if msg_id is None:
            continue
        try:
            if method == "initialize":
                _send(
                    {
                        "jsonrpc": "2.0",
                        "id": msg_id,
                        "result": {
                            "protocolVersion": "2024-11-05",
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "modesty-personal-data", "version": "1.2.0"},
                        },
                    }
                )
            elif method == "tools/list":
                _send({"jsonrpc": "2.0", "id": msg_id, "result": {"tools": TOOLS}})
            elif method == "tools/call":
                out = _call_tool(str(params.get("name", "")), params.get("arguments") or {})
                _send(
                    {
                        "jsonrpc": "2.0",
                        "id": msg_id,
                        "result": {
                            "content": [
                                {"type": "text", "text": json.dumps(out, indent=2, ensure_ascii=False)}
                            ]
                        },
                    }
                )
            else:
                _send(
                    {
                        "jsonrpc": "2.0",
                        "id": msg_id,
                        "error": {"code": -32601, "message": f"Method not found: {method}"},
                    }
                )
        except Exception as exc:
            _send(
                {
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "error": {"code": -32000, "message": str(exc)},
                }
            )


if __name__ == "__main__":
    main()
