#!/usr/bin/env python3
"""Zero-dependency read-only MCP server for searching frozen Hermes state.db archives.

Opens SQLite archives strictly read-only (`mode=ro`) so historical 2026 Hermes
conversations remain searchable on demand without bloating Modesty's `sessions.db`.

Environment variables:
  HERMES_ARCHIVE_DB   Path (or os.pathsep-separated paths) to frozen state.db file(s).
                      Defaults to ~/.hermes/state.db if present.
"""
from __future__ import annotations

import json
import os
import sqlite3
import sys
from pathlib import Path
from typing import Any

SERVER_NAME = "hermes-archive"
SERVER_VERSION = "0.1.0"
PROTOCOL_VERSION = "2025-06-18"
MAX_SNIPPET_CHARS = 320
MAX_MESSAGE_CHARS = 2000

TOOLS: list[dict[str, Any]] = [
    {
        "name": "hermes_archive_status",
        "description": "Report configured read-only Hermes state.db archive files and session/message counts.",
        "annotations": {"readOnlyHint": True},
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
    },
    {
        "name": "hermes_archive_search",
        "description": "Full-text search historical Hermes transcripts using messages_fts (read-only, bounded).",
        "annotations": {"readOnlyHint": True},
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "FTS5 search query."},
                "limit": {"type": "integer", "description": "Max matches (1-25, default 10).", "default": 10},
                "role": {"type": "string", "description": "Optional role filter (user, assistant)."},
            },
            "required": ["query"],
            "additionalProperties": False,
        },
    },
    {
        "name": "hermes_archive_read_session",
        "description": "Read bounded user/assistant turns from a historical Hermes session_id (omits raw tool blobs by default).",
        "annotations": {"readOnlyHint": True},
        "inputSchema": {
            "type": "object",
            "properties": {
                "session_id": {"type": "string", "description": "Historical Hermes session ID."},
                "max_messages": {"type": "integer", "description": "Max messages to return (1-60, default 25).", "default": 25},
                "include_tools": {"type": "boolean", "description": "Include tool messages (default false).", "default": False},
            },
            "required": ["session_id"],
            "additionalProperties": False,
        },
    },
]


def resolve_db_paths(explicit: list[str] | None = None) -> list[Path]:
    if explicit is not None:
        return [Path(p).expanduser() for p in explicit if p]
    raw = (os.environ.get("HERMES_ARCHIVE_DB") or "").strip()
    if raw:
        return [Path(p.strip()).expanduser() for p in raw.split(os.pathsep) if p.strip()]
    default = Path.home() / ".hermes" / "state.db"
    return [default] if default.is_file() else []


def _open_ro(path: Path) -> sqlite3.Connection:
    uri = f"file:{path.as_posix()}?mode=ro"
    con = sqlite3.connect(uri, uri=True, timeout=5.0)
    con.row_factory = sqlite3.Row
    con.execute("PRAGMA query_only = ON")
    return con


def tool_status(db_paths: list[Path]) -> dict[str, Any]:
    archives = []
    for p in db_paths:
        if not p.is_file():
            archives.append({"path": str(p), "exists": False})
            continue
        con = _open_ro(p)
        try:
            sess_count = con.execute("SELECT COUNT(*) FROM sessions").fetchone()[0]
            msg_count = con.execute("SELECT COUNT(*) FROM messages").fetchone()[0]
            bounds = con.execute("SELECT MIN(started_at), MAX(started_at) FROM sessions").fetchone()
            archives.append({
                "path": str(p),
                "exists": True,
                "sessions": int(sess_count),
                "messages": int(msg_count),
                "earliest": bounds[0],
                "latest": bounds[1],
            })
        finally:
            con.close()
    return {"ok": True, "archives": archives}


def tool_search(db_paths: list[Path], query: str, limit: int = 10, role: str | None = None) -> dict[str, Any]:
    q = query.strip()
    if not q:
        raise ValueError("query is required")
    lim = max(1, min(int(limit or 10), 25))
    role_filter = (role or "").strip().lower() or None

    hits: list[dict[str, Any]] = []
    for p in db_paths:
        if not p.is_file():
            continue
        con = _open_ro(p)
        try:
            sql = """
                SELECT m.id, m.session_id, m.role, m.timestamp,
                       COALESCE(s.title, '') AS title,
                       COALESCE(s.profile_name, '') AS profile_name,
                       substr(COALESCE(m.content, ''), 1, ?) AS snippet
                FROM messages_fts f
                JOIN messages m ON m.id = f.rowid
                LEFT JOIN sessions s ON s.id = m.session_id
                WHERE messages_fts MATCH ?
            """
            params: list[Any] = [MAX_SNIPPET_CHARS, q]
            if role_filter:
                sql += " AND lower(m.role) = ?"
                params.append(role_filter)
            else:
                sql += " AND lower(m.role) IN ('user', 'assistant')"
            sql += " ORDER BY m.timestamp DESC LIMIT ?"
            params.append(lim)
            for row in con.execute(sql, params):
                hits.append({
                    "archive": p.name,
                    "message_id": row["id"],
                    "session_id": row["session_id"],
                    "title": row["title"],
                    "profile": row["profile_name"],
                    "role": row["role"],
                    "timestamp": row["timestamp"],
                    "snippet": row["snippet"],
                })
        finally:
            con.close()
    hits.sort(key=lambda r: str(r.get("timestamp") or ""), reverse=True)
    return {"query": q, "count": len(hits[:lim]), "hits": hits[:lim]}


def tool_read_session(
    db_paths: list[Path],
    session_id: str,
    max_messages: int = 25,
    include_tools: bool = False,
) -> dict[str, Any]:
    sid = session_id.strip()
    if not sid:
        raise ValueError("session_id is required")
    lim = max(1, min(int(max_messages or 25), 60))

    for p in db_paths:
        if not p.is_file():
            continue
        con = _open_ro(p)
        try:
            srow = con.execute(
                "SELECT id, title, profile_name, model, started_at, ended_at, cwd FROM sessions WHERE id = ?",
                (sid,),
            ).fetchone()
            if srow is None:
                continue
            sql = "SELECT id, role, timestamp, tool_name, substr(COALESCE(content, ''), 1, ?) AS content FROM messages WHERE session_id = ?"
            params: list[Any] = [MAX_MESSAGE_CHARS, sid]
            if not include_tools:
                sql += " AND lower(role) IN ('user', 'assistant')"
            sql += " ORDER BY id ASC LIMIT ?"
            params.append(lim)
            msgs = [
                {
                    "id": r["id"],
                    "role": r["role"],
                    "timestamp": r["timestamp"],
                    "tool_name": r["tool_name"],
                    "content": r["content"],
                }
                for r in con.execute(sql, params)
            ]
            return {
                "found": True,
                "archive": p.name,
                "session": dict(srow),
                "message_count": len(msgs),
                "messages": msgs,
            }
        finally:
            con.close()
    return {"found": False, "session_id": sid}


def handle_rpc(msg: dict[str, Any], db_paths: list[Path]) -> dict[str, Any] | None:
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "notifications/initialized":
        return None
    if method == "initialize":
        return {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
            },
        }
    if method == "ping":
        return {"jsonrpc": "2.0", "id": req_id, "result": {}}
    if method == "tools/list":
        return {"jsonrpc": "2.0", "id": req_id, "result": {"tools": TOOLS}}
    if method == "tools/call":
        name = str(params.get("name") or "")
        args = params.get("arguments") or {}
        if not isinstance(args, dict):
            args = {}
        try:
            if name == "hermes_archive_status":
                payload = tool_status(db_paths)
            elif name == "hermes_archive_search":
                payload = tool_search(
                    db_paths,
                    query=str(args.get("query") or ""),
                    limit=int(args.get("limit") or 10),
                    role=args.get("role"),
                )
            elif name == "hermes_archive_read_session":
                payload = tool_read_session(
                    db_paths,
                    session_id=str(args.get("session_id") or ""),
                    max_messages=int(args.get("max_messages") or 25),
                    include_tools=bool(args.get("include_tools", False)),
                )
            else:
                raise ValueError(f"unknown tool: {name}")
            is_err = False
        except Exception as exc:
            payload = {"error": str(exc)}
            is_err = True
        return {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "isError": is_err,
                "content": [{"type": "text", "text": json.dumps(payload, ensure_ascii=False)}],
            },
        }
    if req_id is None:
        return None
    return {"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": f"Method not found: {method}"}}


def main() -> int:
    db_paths = resolve_db_paths()
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            resp = {"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": "Parse error"}}
        else:
            resp = handle_rpc(msg, db_paths)
        if resp is not None:
            sys.stdout.write(json.dumps(resp, ensure_ascii=False) + "\n")
            sys.stdout.flush()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
