#!/usr/bin/env python3
"""Zero-dependency Google Drive REST API v3 MCP connector for Modesty."""
from __future__ import annotations

import os
import urllib.parse
from typing import Any

from _mcp_common import (
    clamp_int,
    http_json_request,
    run_mcp_server,
    tool_spec,
    truncate_text,
    validate_path_segment,
)

DEFAULT_API_BASE = "https://www.googleapis.com/drive/v3"
FOLDER_MIME_TYPE = "application/vnd.google-apps.folder"
FILE_FIELDS = "id,name,mimeType,size,modifiedTime,webViewLink"


def _api_base() -> str:
    return (
        os.environ.get("GOOGLE_DRIVE_API_URL") or DEFAULT_API_BASE
    ).strip().rstrip("/")


def _token() -> str:
    tok = os.environ.get("GOOGLE_ACCESS_TOKEN", "").strip()
    if not tok:
        raise RuntimeError(
            "GOOGLE_ACCESS_TOKEN is not set (configure the Google Drive connector in Modesty)"
        )
    return tok


def _headers() -> dict[str, str]:
    return {
        "Authorization": f"Bearer {_token()}",
        "Accept": "application/json",
        "Content-Type": "application/json",
    }


def _request(
    method: str,
    path: str,
    *,
    params: dict[str, Any] | None = None,
    body: Any = None,
) -> Any:
    return http_json_request(
        _api_base() + path,
        method,
        headers=_headers(),
        params=params,
        body=body,
    )


def _page_size(args: dict[str, Any]) -> int:
    value = args.get("pageSize", args.get("limit", args.get("maxResults", 20)))
    return clamp_int(value, 20, 1, 100)


def _summarize_file(file: Any) -> Any:
    if not isinstance(file, dict):
        return file
    summary: dict[str, Any] = {}
    for key in ("id", "name", "mimeType", "size", "modifiedTime", "webViewLink"):
        if key in file and file[key] is not None:
            summary[key] = file[key]
    return summary


def _summarize_files(res: Any) -> Any:
    if not isinstance(res, dict) or not isinstance(res.get("files"), list):
        return res
    result: dict[str, Any] = {"files": [_summarize_file(f) for f in res["files"]]}
    if res.get("nextPageToken") is not None:
        result["nextPageToken"] = res["nextPageToken"]
    return result


TOOLS = [
    tool_spec(
        "google_drive_whoami",
        "Get the authenticated Google Drive user (health check).",
        {},
        read_only=True,
    ),
    tool_spec(
        "google_drive_list_files",
        "List Google Drive files, optionally filtered by a Drive query (q).",
        {
            "q": {
                "type": "string",
                "description": "Optional Drive query, for example \"mimeType='application/vnd.google-apps.folder'\".",
            },
            "pageSize": {
                "type": "integer",
                "description": "Maximum number of files to return (1-100, default 20).",
            },
        },
        read_only=True,
    ),
    tool_spec(
        "google_drive_get_file",
        "Get Google Drive file metadata by file ID.",
        {
            "fileId": {"type": "string", "description": "Google Drive file ID."},
        },
        required=["fileId"],
        read_only=True,
    ),
    tool_spec(
        "google_drive_search_files",
        "Search Google Drive files by name.",
        {
            "query": {"type": "string", "description": "Text to search for in file names."},
            "pageSize": {
                "type": "integer",
                "description": "Maximum number of files to return (1-100, default 20).",
            },
        },
        required=["query"],
        read_only=True,
    ),
    tool_spec(
        "google_drive_create_folder",
        "Create a folder in Google Drive.",
        {
            "name": {"type": "string", "description": "Name of the folder to create."},
        },
        required=["name"],
        read_only=False,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "google_drive_whoami":
        res = _request("GET", "/about", params={"fields": "user"})
        if isinstance(res, dict) and isinstance(res.get("user"), dict):
            user = res["user"]
            return {
                key: truncate_text(str(user[key]), 2000)
                if isinstance(user.get(key), str)
                else user[key]
                for key in ("displayName", "emailAddress", "photoLink")
                if user.get(key) is not None
            }
        return res

    if name == "google_drive_list_files":
        params: dict[str, Any] = {"pageSize": _page_size(args)}
        q = args.get("q") or args.get("query") or args.get("search")
        if q:
            params["q"] = truncate_text(str(q), 8000)
        return _summarize_files(_request("GET", "/files", params=params))

    if name == "google_drive_get_file":
        file_id = validate_path_segment(args.get("fileId"), "fileId")
        return _request(
            "GET",
            f"/files/{urllib.parse.quote(file_id, safe='')}",
            params={"fields": FILE_FIELDS},
        )

    if name == "google_drive_search_files":
        query = args.get("query") or args.get("q") or args.get("name") or args.get("search")
        if not query:
            raise ValueError("query is required")
        escaped = str(query).replace("\\", "\\\\").replace("'", "\\'")
        params: dict[str, Any] = {
            "q": f"name contains '{escaped}'",
            "pageSize": _page_size(args),
        }
        return _summarize_files(_request("GET", "/files", params=params))

    if name == "google_drive_create_folder":
        folder_name = args.get("name")
        if not folder_name or not str(folder_name).strip():
            raise ValueError("name is required")
        res = _request(
            "POST",
            "/files",
            body={
                "name": truncate_text(str(folder_name), 1000),
                "mimeType": FOLDER_MIME_TYPE,
            },
        )
        if isinstance(res, dict):
            return _summarize_file(res)
        return res

    raise ValueError(f"unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-google-drive", TOOLS, _call_tool)
