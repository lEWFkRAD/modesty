#!/usr/bin/env python3
"""Zero-dependency Sentry REST API MCP connector for Modesty."""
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
    return (os.environ.get("SENTRY_API_URL") or "https://sentry.io/api/0").strip().rstrip("/")


def _token() -> str:
    tok = os.environ.get("SENTRY_AUTH_TOKEN", "").strip()
    if not tok:
        raise RuntimeError(
            "SENTRY_AUTH_TOKEN is not set (configure the Sentry connector in Modesty)"
        )
    return tok


def _org() -> str:
    org = os.environ.get("SENTRY_ORG", "").strip()
    if not org:
        raise RuntimeError(
            "SENTRY_ORG is not set (configure the Sentry connector in Modesty)"
        )
    return validate_path_segment(org, "org")


def _sentry_request(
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


def _issue_id(args: dict[str, Any]) -> str:
    return validate_path_segment(str(args.get("issue_id") or ""), "issue_id")


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "sentry_whoami",
        "Verify the Sentry token and list organizations accessible to it.",
        read_only=True,
    ),
    tool_spec(
        "sentry_list_issues",
        "List Sentry issues for the configured organization.",
        properties={
            "query": {"type": "string", "description": "Optional Sentry issue search query."},
            "limit": {"type": "integer", "description": "Max issues (1-100, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "sentry_get_issue",
        "Get details for a specific Sentry issue.",
        properties={
            "issue_id": {"type": "string", "description": "Sentry issue ID or short ID."},
        },
        required=["issue_id"],
        read_only=True,
    ),
    tool_spec(
        "sentry_list_events",
        "List events for a specific Sentry issue.",
        properties={
            "issue_id": {"type": "string", "description": "Sentry issue ID or short ID."},
            "limit": {"type": "integer", "description": "Max events (1-100, default 20).", "default": 20},
        },
        required=["issue_id"],
        read_only=True,
    ),
    tool_spec(
        "sentry_resolve_issue",
        "Resolve a Sentry issue.",
        properties={
            "issue_id": {"type": "string", "description": "Sentry issue ID or short ID."},
        },
        required=["issue_id"],
        read_only=False,
    ),
    tool_spec(
        "sentry_list_releases",
        "List releases for the configured organization.",
        properties={
            "limit": {"type": "integer", "description": "Max releases (1-100, default 20).", "default": 20},
        },
        read_only=True,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "sentry_whoami":
        items = _sentry_request("GET", "/organizations/")
        if not isinstance(items, list):
            return items
        return [
            {
                "id": org.get("id"),
                "slug": org.get("slug"),
                "name": org.get("name"),
                "access": org.get("access"),
            }
            for org in items
            if isinstance(org, dict)
        ]

    if name == "sentry_list_issues":
        limit = clamp_int(args.get("limit"), 20, 1, 100)
        items = _sentry_request(
            "GET",
            f"/organizations/{_org()}/issues/",
            params={
                "query": args.get("query"),
                "statsPeriod": "14d",
                "limit": limit,
            },
        )
        return [
            {
                "id": issue.get("id"),
                "shortId": issue.get("shortId"),
                "title": truncate_text(str(issue.get("title") or ""), 2000),
                "culprit": truncate_text(str(issue.get("culprit") or ""), 2000),
                "level": issue.get("level"),
                "status": issue.get("status"),
                "permalink": issue.get("permalink"),
                "firstSeen": issue.get("firstSeen"),
                "lastSeen": issue.get("lastSeen"),
                "count": issue.get("count"),
                "project": (issue.get("project") or {}).get("slug")
                if isinstance(issue.get("project"), dict)
                else issue.get("project"),
            }
            for issue in (items if isinstance(items, list) else [])
            if isinstance(issue, dict)
        ]

    if name == "sentry_get_issue":
        issue = _sentry_request(
            "GET", f"/organizations/{_org()}/issues/{_issue_id(args)}"
        )
        if not isinstance(issue, dict):
            return issue
        return {
            "id": issue.get("id"),
            "shortId": issue.get("shortId"),
            "title": truncate_text(str(issue.get("title") or ""), 2000),
            "culprit": truncate_text(str(issue.get("culprit") or ""), 2000),
            "level": issue.get("level"),
            "status": issue.get("status"),
            "permalink": issue.get("permalink"),
            "firstSeen": issue.get("firstSeen"),
            "lastSeen": issue.get("lastSeen"),
            "count": issue.get("count"),
            "project": (issue.get("project") or {}).get("slug")
            if isinstance(issue.get("project"), dict)
            else issue.get("project"),
        }

    if name == "sentry_list_events":
        limit = clamp_int(args.get("limit"), 20, 1, 100)
        items = _sentry_request(
            "GET",
            f"/organizations/{_org()}/issues/{_issue_id(args)}/events/",
            params={"limit": limit},
        )
        return [
            {
                "id": event.get("id"),
                "eventID": event.get("eventID"),
                "title": truncate_text(str(event.get("title") or ""), 2000),
                "level": event.get("level"),
                "platform": event.get("platform"),
                "dateCreated": event.get("dateCreated"),
                "dateReceived": event.get("dateReceived"),
            }
            for event in (items if isinstance(items, list) else [])
            if isinstance(event, dict)
        ]

    if name == "sentry_resolve_issue":
        res = _sentry_request(
            "PUT",
            f"/organizations/{_org()}/issues/{_issue_id(args)}/",
            body={"status": "resolved"},
        )
        if not isinstance(res, dict):
            return res
        return {
            "id": res.get("id"),
            "shortId": res.get("shortId"),
            "title": truncate_text(str(res.get("title") or ""), 2000),
            "status": res.get("status"),
            "permalink": res.get("permalink"),
        }

    if name == "sentry_list_releases":
        limit = clamp_int(args.get("limit"), 20, 1, 100)
        items = _sentry_request(
            "GET",
            f"/organizations/{_org()}/releases/",
            params={"limit": limit},
        )
        return [
            {
                "version": release.get("version"),
                "dateReleased": release.get("dateReleased"),
                "dateCreated": release.get("dateCreated"),
                "projects": [
                    {
                        "id": project.get("id"),
                        "slug": project.get("slug"),
                        "name": project.get("name"),
                    }
                    for project in (release.get("projects") or [])
                    if isinstance(project, dict)
                ]
                if isinstance(release.get("projects"), list)
                else [],
            }
            for release in (items if isinstance(items, list) else [])
            if isinstance(release, dict)
        ]

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-sentry", TOOLS, _call_tool)
