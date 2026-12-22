#!/usr/bin/env python3
"""Zero-dependency Dropbox API v2 MCP connector for Modesty."""
from __future__ import annotations

import os
from typing import Any

from _mcp_common import (
    clamp_int,
    http_json_request,
    run_mcp_server,
    tool_spec,
    truncate_text,
    validate_path_segment,
)

DEFAULT_API_URL = "https://api.dropboxapi.com/2"


def _api_base() -> str:
    return (os.environ.get("DROPBOX_API_URL") or DEFAULT_API_URL).rstrip("/")


def _token() -> str:
    token = (os.environ.get("DROPBOX_ACCESS_TOKEN") or "").strip()
    if not token:
        raise RuntimeError("DROPBOX_ACCESS_TOKEN is required")
    return token


def _dropbox_request(
    method: str,
    path: str,
    *,
    json_body: dict[str, Any] | None = None,
) -> Any:
    return http_json_request(
        method,
        f"{_api_base()}{path}",
        headers={"Authorization": f"Bearer {_token()}"},
        json_body=json_body,
    )


def _validate_dropbox_path(value: Any, field: str = "path") -> str:
    """Validate a Dropbox path: '' for root, otherwise must start with '/'.

    Each segment is checked with validate_path_segment so traversal,
    query/fragment injection, and empty segments are rejected.
    """
    if value is None:
        return ""
    raw = str(value).strip()
    if raw == "":
        return ""
    if raw == "/":
        return raw
    if not raw.startswith("/"):
        raise ValueError(f"{field} must start with '/' or be '' for root")
    for part in raw[1:].split("/"):
        if part in ("", ".", ".."):
            raise ValueError(f"{field} contains an invalid segment: {part!r}")
        validate_path_segment(part, field)
    return raw


def _entry_summary(entry: Any) -> dict[str, Any]:
    if not isinstance(entry, dict):
        return {"entry": entry}
    result = dict(entry)
    result.setdefault("type", result.get(".tag"))
    result.setdefault("path", result.get("path_display") or result.get("path_lower"))
    return result


def _metadata_summary(metadata: Any) -> dict[str, Any]:
    if not isinstance(metadata, dict):
        return {"metadata": metadata}
    kind = None
    if len(metadata) == 1 and isinstance(metadata.get("file"), dict):
        kind, metadata = "file", metadata["file"]
    elif len(metadata) == 1 and isinstance(metadata.get("folder"), dict):
        kind, metadata = "folder", metadata["folder"]
    result = dict(metadata)
    result.setdefault("type", result.get(".tag") or kind)
    result.setdefault("path", result.get("path_display") or result.get("path_lower"))
    result.setdefault("is_dir", result.get(".tag") == "folder" or kind == "folder")
    return result


TOOLS = [
    tool_spec(
        "dropbox_whoami",
        "Get the current Dropbox account (health check).",
        properties={},
        required=[],
        read_only=True,
    ),
    tool_spec(
        "dropbox_list_folder",
        "List entries in a Dropbox folder (non-recursive).",
        properties={
            "path": {"type": "string", "description": "Folder path starting with '/', or '' for root."},
            "limit": {"type": "integer", "description": "Maximum entries to return (1-2000)."},
        },
        required=["path"],
        read_only=True,
    ),
    tool_spec(
        "dropbox_get_metadata",
        "Get metadata for a Dropbox file or folder.",
        properties={
            "path": {"type": "string", "description": "File or folder path starting with '/'."},
        },
        required=["path"],
        read_only=True,
    ),
    tool_spec(
        "dropbox_search",
        "Search Dropbox files and folders by query.",
        properties={
            "query": {"type": "string", "description": "Search query."},
        },
        required=["query"],
        read_only=True,
    ),
    tool_spec(
        "dropbox_create_folder",
        "Create a new Dropbox folder.",
        properties={
            "path": {"type": "string", "description": "New folder path starting with '/'."},
        },
        required=["path"],
        read_only=False,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "dropbox_whoami":
        res = _dropbox_request("POST", "/users/get_current_account")
        if not isinstance(res, dict):
            return {"result": res}
        name_obj = res.get("name") if isinstance(res.get("name"), dict) else {}
        display_name = (
            name_obj.get("display_name")
            or (res.get("name") if isinstance(res.get("name"), str) else None)
            or res.get("display_name")
        )
        account_id = res.get("account_id") or res.get("id")
        email = res.get("email_address") or res.get("email")
        return {
            "id": account_id,
            "account_id": account_id,
            "name": display_name,
            "email_address": email,
            "email": email,
            "profile_photo_url": res.get("profile_photo_url"),
        }

    if name == "dropbox_list_folder":
        path = _validate_dropbox_path(args.get("path"), "path")
        body: dict[str, Any] = {"path": path, "recursive": False}
        if args.get("limit") is not None:
            body["limit"] = clamp_int(args.get("limit"), 100, 1, 2000)
        res = _dropbox_request("POST", "/files/list_folder", json_body=body)
        if isinstance(res, list):
            return [_entry_summary(entry) for entry in res]
        if isinstance(res, dict):
            return [_entry_summary(entry) for entry in (res.get("entries") or [])]
        return {"result": res}

    if name == "dropbox_get_metadata":
        path = _validate_dropbox_path(args.get("path"), "path")
        res = _dropbox_request("POST", "/files/get_metadata", json_body={"path": path})
        return _metadata_summary(res)

    if name == "dropbox_search":
        query = truncate_text(str(args.get("query") or "").strip(), 1000)
        if not query:
            raise ValueError("provide 'query' for dropbox_search")
        res = _dropbox_request("POST", "/files/search_v2", json_body={"query": query})
        if isinstance(res, list):
            return [_metadata_summary(item) for item in res]
        if isinstance(res, dict):
            matches = res.get("matches") or res.get("results") or []
            summaries: list[dict[str, Any]] = []
            for match in matches:
                if isinstance(match, dict) and isinstance(match.get("metadata"), dict):
                    summaries.append(_metadata_summary(match["metadata"]))
                else:
                    summaries.append(_metadata_summary(match))
            return summaries
        return {"result": res}

    if name == "dropbox_create_folder":
        path = _validate_dropbox_path(args.get("path"), "path")
        if not path or path == "/":
            raise ValueError("path must be a non-root folder path starting with '/'")
        res = _dropbox_request(
            "POST",
            "/files/create_folder_v2",
            json_body={"path": path, "autorename": False},
        )
        if isinstance(res, dict) and isinstance(res.get("metadata"), dict):
            return _metadata_summary(res["metadata"])
        return _metadata_summary(res)

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-dropbox", TOOLS, _call_tool)
