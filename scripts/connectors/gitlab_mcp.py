#!/usr/bin/env python3
"""Zero-dependency GitLab REST API v4 MCP connector for Modesty."""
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


def _api_base() -> str:
    return (os.environ.get("GITLAB_API_URL") or "https://gitlab.com/api/v4").strip().rstrip("/")


def _token() -> str:
    tok = os.environ.get("GITLAB_TOKEN", "").strip()
    if not tok:
        raise RuntimeError(
            "GITLAB_TOKEN is not set (configure the GitLab connector in Modesty)"
        )
    return tok


def _gl_request(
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
            "PRIVATE-TOKEN": _token(),
            "Accept": "application/json",
        },
        params=params,
        json_body=body,
    )


def _resolve_project(args: dict[str, Any]) -> str:
    """Return a URL-encoded project identifier (numeric id or group/project path)."""
    raw = str(args.get("project") or os.environ.get("GITLAB_DEFAULT_PROJECT") or "").strip()
    if not raw:
        raise ValueError("provide 'project' as a numeric ID or 'group/project' path")
    if raw.isdigit():
        return validate_path_segment(raw, "project")
    # Validate each segment, then encode the whole path so '/' becomes %2F.
    parts = raw.split("/")
    if len(parts) < 2 or any(not p.strip() for p in parts):
        raise ValueError("project path must be 'group/project' (or a numeric ID)")
    for part in parts:
        validate_path_segment(part, "project")
    return urllib.parse.quote(raw, safe="")


def _iid(args: dict[str, Any], key: str = "iid") -> int:
    return clamp_int(args.get(key), 1, 1, 10_000_000)


def _state(args: dict[str, Any]) -> str:
    state = str(args.get("state") or "opened").strip().lower()
    if state not in ("opened", "closed", "all"):
        raise ValueError("state must be opened, closed, or all")
    return state


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "gl_whoami",
        "Verify the GitLab token and return the authenticated user profile.",
        read_only=True,
    ),
    tool_spec(
        "gl_list_projects",
        "List GitLab projects visible to the authenticated token.",
        properties={
            "search": {"type": "string", "description": "Optional project name search."},
            "membership": {"type": "boolean", "description": "Only projects the user is a member of.", "default": False},
            "limit": {"type": "integer", "description": "Max projects (1-100, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "gl_get_project",
        "Get GitLab project metadata (visibility, default branch, web URL).",
        properties={
            "project": {"type": "string", "description": "Numeric project ID or 'group/project' path."},
        },
        required=["project"],
        read_only=True,
    ),
    tool_spec(
        "gl_list_issues",
        "List issues in a GitLab project.",
        properties={
            "project": {"type": "string", "description": "Numeric project ID or 'group/project' path."},
            "state": {"type": "string", "description": "opened, closed, or all (default opened).", "default": "opened"},
            "labels": {"type": "string", "description": "Optional comma-separated label names."},
            "limit": {"type": "integer", "description": "Max issues (1-100, default 20).", "default": 20},
        },
        required=["project"],
        read_only=True,
    ),
    tool_spec(
        "gl_get_issue",
        "Get details for a specific GitLab issue.",
        properties={
            "project": {"type": "string", "description": "Numeric project ID or 'group/project' path."},
            "iid": {"type": "integer", "description": "Issue IID within the project."},
        },
        required=["project", "iid"],
        read_only=True,
    ),
    tool_spec(
        "gl_list_merge_requests",
        "List merge requests in a GitLab project.",
        properties={
            "project": {"type": "string", "description": "Numeric project ID or 'group/project' path."},
            "state": {"type": "string", "description": "opened, closed, or all (default opened).", "default": "opened"},
            "limit": {"type": "integer", "description": "Max merge requests (1-100, default 20).", "default": 20},
        },
        required=["project"],
        read_only=True,
    ),
    tool_spec(
        "gl_get_merge_request",
        "Get details for a specific GitLab merge request.",
        properties={
            "project": {"type": "string", "description": "Numeric project ID or 'group/project' path."},
            "iid": {"type": "integer", "description": "Merge request IID within the project."},
        },
        required=["project", "iid"],
        read_only=True,
    ),
    tool_spec(
        "gl_create_issue",
        "Create a new issue in a GitLab project.",
        properties={
            "project": {"type": "string", "description": "Numeric project ID or 'group/project' path."},
            "title": {"type": "string", "description": "Issue title."},
            "description": {"type": "string", "description": "Issue Markdown description."},
            "labels": {"type": "array", "items": {"type": "string"}, "description": "Optional labels."},
        },
        required=["project", "title"],
        read_only=False,
    ),
    tool_spec(
        "gl_comment_issue",
        "Post a note on a GitLab issue.",
        properties={
            "project": {"type": "string", "description": "Numeric project ID or 'group/project' path."},
            "iid": {"type": "integer", "description": "Issue IID within the project."},
            "note": {"type": "string", "description": "Comment Markdown text."},
        },
        required=["project", "iid", "note"],
        read_only=False,
    ),
    tool_spec(
        "gl_create_merge_request",
        "Open a new merge request in a GitLab project.",
        properties={
            "project": {"type": "string", "description": "Numeric project ID or 'group/project' path."},
            "title": {"type": "string", "description": "Merge request title."},
            "source_branch": {"type": "string", "description": "Source branch name."},
            "target_branch": {"type": "string", "description": "Target branch name (e.g. main).", "default": "main"},
            "description": {"type": "string", "description": "Merge request Markdown description."},
        },
        required=["project", "title", "source_branch"],
        read_only=False,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "gl_whoami":
        u = _gl_request("GET", "/user")
        return {
            "id": u.get("id"),
            "username": u.get("username"),
            "name": u.get("name"),
            "email": u.get("email"),
            "web_url": u.get("web_url"),
            "state": u.get("state"),
        }

    if name == "gl_list_projects":
        limit = clamp_int(args.get("limit"), 20, 1, 100)
        items = _gl_request(
            "GET",
            "/projects",
            params={
                "search": args.get("search"),
                "membership": bool(args.get("membership", False)),
                "per_page": limit,
            },
        )
        return [
            {
                "id": p.get("id"),
                "name": p.get("name"),
                "name_with_namespace": p.get("name_with_namespace"),
                "path_with_namespace": p.get("path_with_namespace"),
                "visibility": p.get("visibility"),
                "default_branch": p.get("default_branch"),
                "web_url": p.get("web_url"),
                "last_activity_at": p.get("last_activity_at"),
            }
            for p in (items if isinstance(items, list) else [])
        ]

    if name == "gl_get_project":
        p = _gl_request("GET", f"/projects/{_resolve_project(args)}")
        return {
            "id": p.get("id"),
            "name": p.get("name"),
            "name_with_namespace": p.get("name_with_namespace"),
            "path_with_namespace": p.get("path_with_namespace"),
            "description": p.get("description"),
            "visibility": p.get("visibility"),
            "default_branch": p.get("default_branch"),
            "web_url": p.get("web_url"),
        }

    if name == "gl_list_issues":
        limit = clamp_int(args.get("limit"), 20, 1, 100)
        items = _gl_request(
            "GET",
            f"/projects/{_resolve_project(args)}/issues",
            params={"state": _state(args), "labels": args.get("labels"), "per_page": limit},
        )
        return [
            {
                "iid": i.get("iid"),
                "title": i.get("title"),
                "state": i.get("state"),
                "author": (i.get("author") or {}).get("username"),
                "labels": i.get("labels") or [],
                "web_url": i.get("web_url"),
            }
            for i in (items if isinstance(items, list) else [])
        ]

    if name == "gl_get_issue":
        issue = _gl_request(
            "GET", f"/projects/{_resolve_project(args)}/issues/{_iid(args)}"
        )
        return {
            "iid": issue.get("iid"),
            "title": issue.get("title"),
            "state": issue.get("state"),
            "author": (issue.get("author") or {}).get("username"),
            "labels": issue.get("labels") or [],
            "body": truncate_text(str(issue.get("description") or ""), 6000),
            "web_url": issue.get("web_url"),
        }

    if name == "gl_list_merge_requests":
        limit = clamp_int(args.get("limit"), 20, 1, 100)
        items = _gl_request(
            "GET",
            f"/projects/{_resolve_project(args)}/merge_requests",
            params={"state": _state(args), "per_page": limit},
        )
        return [
            {
                "iid": mr.get("iid"),
                "title": mr.get("title"),
                "state": mr.get("state"),
                "source_branch": mr.get("source_branch"),
                "target_branch": mr.get("target_branch"),
                "author": (mr.get("author") or {}).get("username"),
                "web_url": mr.get("web_url"),
            }
            for mr in (items if isinstance(items, list) else [])
        ]

    if name == "gl_get_merge_request":
        mr = _gl_request(
            "GET", f"/projects/{_resolve_project(args)}/merge_requests/{_iid(args)}"
        )
        return {
            "iid": mr.get("iid"),
            "title": mr.get("title"),
            "state": mr.get("state"),
            "source_branch": mr.get("source_branch"),
            "target_branch": mr.get("target_branch"),
            "author": (mr.get("author") or {}).get("username"),
            "body": truncate_text(str(mr.get("description") or ""), 6000),
            "web_url": mr.get("web_url"),
        }

    if name == "gl_create_issue":
        payload: dict[str, Any] = {
            "title": str(args.get("title") or "").strip(),
            "description": str(args.get("description") or ""),
        }
        if args.get("labels"):
            payload["labels"] = ",".join(str(x) for x in args["labels"])
        res = _gl_request(
            "POST", f"/projects/{_resolve_project(args)}/issues", body=payload
        )
        return {"iid": res.get("iid"), "web_url": res.get("web_url"), "state": res.get("state")}

    if name == "gl_comment_issue":
        res = _gl_request(
            "POST",
            f"/projects/{_resolve_project(args)}/issues/{_iid(args)}/notes",
            body={"body": str(args.get("note") or "")},
        )
        return {"id": res.get("id"), "web_url": res.get("web_url")}

    if name == "gl_create_merge_request":
        res = _gl_request(
            "POST",
            f"/projects/{_resolve_project(args)}/merge_requests",
            body={
                "title": str(args.get("title") or "").strip(),
                "source_branch": str(args.get("source_branch") or "").strip(),
                "target_branch": str(args.get("target_branch") or "main").strip(),
                "description": str(args.get("description") or ""),
            },
        )
        return {"iid": res.get("iid"), "web_url": res.get("web_url"), "state": res.get("state")}

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-gitlab", TOOLS, _call_tool)
