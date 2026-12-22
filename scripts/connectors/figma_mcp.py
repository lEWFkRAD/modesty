#!/usr/bin/env python3
"""Zero-dependency Figma REST API v1 MCP connector for Modesty."""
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


def _api_base() -> str:
    return (
        os.environ.get("FIGMA_API_URL") or "https://www.figma.com/api/v1"
    ).strip().rstrip("/")


def _token() -> str:
    tok = os.environ.get("FIGMA_TOKEN", "").strip()
    if not tok:
        raise RuntimeError(
            "FIGMA_TOKEN is not set (configure the Figma connector in Modesty)"
        )
    return tok


def _figma_request(
    method: str,
    path: str,
    *,
    params: dict[str, Any] | None = None,
    body: Any = None,
) -> Any:
    return http_json_request(
        method,
        f"{_api_base()}{path}",
        headers={
            "Authorization": f"Bearer {_token()}",
            "Accept": "application/json",
        },
        params=params,
        json_body=body,
    )


def _file_key(args: dict[str, Any]) -> str:
    return validate_path_segment(args.get("file_key"), "file_key")


def _ids(args: dict[str, Any]) -> str:
    """Return comma-joined, validated node ids from a string or list."""
    raw = args.get("ids")
    if isinstance(raw, (list, tuple)):
        parts = [str(item).strip() for item in raw]
    else:
        parts = [part.strip() for part in str(raw or "").split(",")]
    parts = [part for part in parts if part]
    if not parts:
        raise ValueError("ids is required (comma-separated node IDs, e.g. '1:2,3:4')")
    for part in parts:
        validate_path_segment(part, "ids")
    return ",".join(parts)


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "figma_whoami",
        "Verify the Figma token and return the authenticated user profile.",
        read_only=True,
    ),
    tool_spec(
        "figma_get_file",
        "Get Figma file metadata (name, last modified, version, thumbnail URL).",
        properties={
            "file_key": {"type": "string", "description": "Figma file key."},
        },
        required=["file_key"],
        read_only=True,
    ),
    tool_spec(
        "figma_get_file_nodes",
        "Get specific nodes from a Figma file by node ID.",
        properties={
            "file_key": {"type": "string", "description": "Figma file key."},
            "ids": {
                "type": "string",
                "description": "Comma-separated node IDs (e.g. '1:2,3:4').",
            },
            "depth": {
                "type": "integer",
                "description": "Optional node depth to traverse (1-100).",
            },
        },
        required=["file_key", "ids"],
        read_only=True,
    ),
    tool_spec(
        "figma_list_file_versions",
        "List versions of a Figma file.",
        properties={
            "file_key": {"type": "string", "description": "Figma file key."},
            "page_size": {
                "type": "integer",
                "description": "Max versions to return (1-100).",
            },
            "branch_id": {
                "type": "string",
                "description": "Optional branch ID to filter versions by.",
            },
        },
        required=["file_key"],
        read_only=True,
    ),
    tool_spec(
        "figma_get_image",
        "Get PNG image URLs for Figma nodes (URLs only, no binary download).",
        properties={
            "file_key": {"type": "string", "description": "Figma file key."},
            "ids": {
                "type": "string",
                "description": "Comma-separated node IDs (e.g. '1:2,3:4').",
            },
        },
        required=["file_key", "ids"],
        read_only=True,
    ),
    tool_spec(
        "figma_create_comment",
        "Post a comment on a Figma file.",
        properties={
            "file_key": {"type": "string", "description": "Figma file key."},
            "message": {"type": "string", "description": "Comment text."},
            "node_id": {
                "type": "string",
                "description": "Optional node ID the comment is attached to.",
            },
            "x": {"type": "number", "description": "Optional comment X position."},
            "y": {"type": "number", "description": "Optional comment Y position."},
        },
        required=["file_key", "message"],
        read_only=False,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "figma_whoami":
        u = _figma_request("GET", "/me")
        if not isinstance(u, dict):
            return u
        return {
            "id": u.get("id"),
            "email": u.get("email"),
            "handle": u.get("handle"),
            "img_url": u.get("img_url"),
        }

    if name == "figma_get_file":
        res = _figma_request("GET", f"/files/{_file_key(args)}")
        if not isinstance(res, dict):
            return res
        return {
            "name": res.get("name"),
            "last_modified": res.get("last_modified"),
            "version": res.get("version"),
            "thumbnail_url": res.get("thumbnail_url"),
            "editor_type": res.get("editor_type"),
            "role": res.get("role"),
        }

    if name == "figma_get_file_nodes":
        params: dict[str, Any] = {"ids": _ids(args)}
        if args.get("depth") is not None:
            params["depth"] = clamp_int(args.get("depth"), 1, 1, 100)
        res = _figma_request(
            "GET", f"/files/{_file_key(args)}/nodes", params=params
        )
        if not isinstance(res, dict):
            return res
        return {"nodes": res.get("nodes") or {}, "err": res.get("err")}

    if name == "figma_list_file_versions":
        params = {}
        if args.get("page_size") is not None:
            params["page_size"] = clamp_int(args.get("page_size"), 30, 1, 100)
        if args.get("branch_id"):
            params["branch_id"] = validate_path_segment(
                args.get("branch_id"), "branch_id"
            )
        res = _figma_request(
            "GET", f"/files/{_file_key(args)}/versions", params=params or None
        )
        items = res.get("versions") if isinstance(res, dict) else None
        if not isinstance(items, list):
            return []
        out: list[dict[str, Any]] = []
        for v in items:
            if not isinstance(v, dict):
                continue
            user = v.get("user") if isinstance(v.get("user"), dict) else {}
            out.append(
                {
                    "id": v.get("id"),
                    "key": v.get("key"),
                    "label": v.get("label"),
                    "description": truncate_text(
                        str(v.get("description") or ""), 2000
                    ),
                    "created_at": v.get("created_at"),
                    "user_id": user.get("id"),
                    "user_name": user.get("name"),
                    "thumbnail_url": v.get("thumbnail_url"),
                }
            )
        return out

    if name == "figma_get_image":
        res = _figma_request(
            "GET",
            f"/images/{_file_key(args)}",
            params={"ids": _ids(args), "format": "png", "scale": 1},
        )
        if not isinstance(res, dict):
            return {"images": {}}
        images = res.get("images")
        return {"images": images if isinstance(images, dict) else {}}

    if name == "figma_create_comment":
        message = str(args.get("message") or "").strip()
        if not message:
            raise ValueError("message is required")
        body: dict[str, Any] = {"message": message}
        client_meta: dict[str, Any] = {}
        if args.get("node_id"):
            client_meta["node_id"] = validate_path_segment(
                args.get("node_id"), "node_id"
            )
        if args.get("x") is not None:
            client_meta["x"] = args["x"]
        if args.get("y") is not None:
            client_meta["y"] = args["y"]
        if client_meta:
            body["client_meta"] = client_meta
        res = _figma_request(
            "POST", f"/files/{_file_key(args)}/comments", body=body
        )
        if not isinstance(res, dict):
            return res
        return {
            "id": res.get("id"),
            "file_key": res.get("file_key"),
            "message": res.get("message"),
            "created_at": res.get("created_at"),
            "node_id": res.get("node_id"),
        }

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-figma", TOOLS, _call_tool)
