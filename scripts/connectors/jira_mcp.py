#!/usr/bin/env python3
"""Zero-dependency Jira Cloud REST API v3 MCP connector for Modesty."""
from __future__ import annotations

import base64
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


def _base_url() -> str:
    base = os.environ.get("JIRA_BASE_URL", "").strip().rstrip("/")
    if not base:
        raise RuntimeError(
            "JIRA_BASE_URL is not set (configure the Jira connector in Modesty)"
        )
    return base


def _email() -> str:
    email = os.environ.get("JIRA_EMAIL", "").strip()
    if not email:
        raise RuntimeError(
            "JIRA_EMAIL is not set (configure the Jira connector in Modesty)"
        )
    return email


def _api_token() -> str:
    token = os.environ.get("JIRA_API_TOKEN", "").strip()
    if not token:
        raise RuntimeError(
            "JIRA_API_TOKEN is not set (configure the Jira connector in Modesty)"
        )
    return token


def _auth_header() -> str:
    raw = f"{_email()}:{_api_token()}".encode("utf-8")
    return "Basic " + base64.b64encode(raw).decode("ascii")


def _jira_request(
    method: str,
    path: str,
    *,
    params: dict[str, Any] | None = None,
    body: Any = None,
) -> Any:
    return http_json_request(
        method,
        f"{_base_url()}/rest/api/3{path}",
        headers={
            "Authorization": _auth_header(),
            "Accept": "application/json",
        },
        params=params,
        json_body=body,
    )


def _adf_text(text: str) -> dict[str, Any]:
    return {
        "type": "doc",
        "version": 1,
        "content": [
            {
                "type": "paragraph",
                "content": [{"type": "text", "text": text}],
            }
        ],
    }


def _issue_summary(issue: dict[str, Any]) -> dict[str, Any]:
    fields = issue.get("fields") if isinstance(issue.get("fields"), dict) else {}
    status = fields.get("status") if isinstance(fields.get("status"), dict) else {}
    issue_type = (
        fields.get("issuetype") if isinstance(fields.get("issuetype"), dict) else {}
    )
    return {
        "key": issue.get("key"),
        "summary": fields.get("summary"),
        "status": status.get("name"),
        "issue_type": issue_type.get("name"),
        "updated": issue.get("updated"),
    }


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "jira_whoami",
        "Verify Jira credentials and return the authenticated user profile.",
        read_only=True,
    ),
    tool_spec(
        "jira_list_projects",
        "List Jira projects accessible to the authenticated user.",
        read_only=True,
    ),
    tool_spec(
        "jira_search_issues",
        "Search Jira issues with a JQL query.",
        properties={
            "jql": {"type": "string", "description": "JQL query, e.g. 'project = PROJ ORDER BY updated DESC'."},
            "maxResults": {"type": "integer", "description": "Max results 1-100 (default 20).", "default": 20},
        },
        required=["jql"],
        read_only=True,
    ),
    tool_spec(
        "jira_get_issue",
        "Get a single Jira issue by key.",
        properties={
            "issue_key": {"type": "string", "description": "Jira issue key, e.g. 'PROJ-123'."},
        },
        required=["issue_key"],
        read_only=True,
    ),
    tool_spec(
        "jira_create_issue",
        "Create a Jira issue in a project.",
        properties={
            "project": {"type": "string", "description": "Project key, e.g. 'PROJ'."},
            "summary": {"type": "string", "description": "Issue summary/title."},
            "issueTypeName": {"type": "string", "description": "Issue type name, e.g. 'Task' or 'Bug'."},
            "description": {"type": "string", "description": "Plain-text description (sent as ADF)."},
        },
        required=["project", "summary", "issueTypeName"],
        read_only=False,
    ),
    tool_spec(
        "jira_comment_issue",
        "Add a comment to a Jira issue.",
        properties={
            "issue_key": {"type": "string", "description": "Jira issue key, e.g. 'PROJ-123'."},
            "body": {"type": "string", "description": "Plain-text comment body (sent as ADF)."},
        },
        required=["issue_key", "body"],
        read_only=False,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "jira_whoami":
        res = _jira_request("GET", "/myself")
        if not isinstance(res, dict):
            return {}
        return {
            "accountId": res.get("accountId"),
            "displayName": res.get("displayName"),
            "emailAddress": res.get("emailAddress"),
            "name": res.get("name"),
            "active": res.get("active"),
        }

    if name == "jira_list_projects":
        res = _jira_request("GET", "/project")
        if not isinstance(res, list):
            return []
        return [
            {
                "id": p.get("id"),
                "key": p.get("key"),
                "name": p.get("name"),
                "projectTypeKey": p.get("projectTypeKey"),
                "isArchived": p.get("isArchived"),
            }
            for p in res
            if isinstance(p, dict)
        ]

    if name == "jira_search_issues":
        jql = str(args.get("jql") or "").strip()
        if not jql:
            raise ValueError("jql is required")
        max_results = clamp_int(
            args.get("maxResults", args.get("limit")), 20, 1, 100
        )
        res = _jira_request(
            "GET",
            "/search/jql",
            params={"jql": jql, "maxResults": max_results},
        )
        if isinstance(res, dict):
            issues = res.get("issues")
            if isinstance(issues, list):
                return {
                    "total": res.get("total"),
                    "issues": [
                        _issue_summary(i) for i in issues if isinstance(i, dict)
                    ],
                }
            return {"total": res.get("total"), "issues": []}
        if isinstance(res, list):
            return [_issue_summary(i) for i in res if isinstance(i, dict)]
        return {"total": None, "issues": []}

    if name == "jira_get_issue":
        issue_key = validate_path_segment(str(args.get("issue_key") or ""), "issue_key")
        res = _jira_request("GET", f"/issue/{issue_key}")
        if not isinstance(res, dict):
            return {}
        fields = res.get("fields") if isinstance(res.get("fields"), dict) else {}
        status = fields.get("status") if isinstance(fields.get("status"), dict) else {}
        issue_type = (
            fields.get("issuetype") if isinstance(fields.get("issuetype"), dict) else {}
        )
        return {
            "key": res.get("key"),
            "id": res.get("id"),
            "summary": fields.get("summary"),
            "status": status.get("name"),
            "issue_type": issue_type.get("name"),
            "updated": res.get("updated"),
            "self": res.get("self"),
        }

    if name == "jira_create_issue":
        project = validate_path_segment(str(args.get("project") or ""), "project")
        summary = str(args.get("summary") or "").strip()
        if not summary:
            raise ValueError("summary is required")
        issue_type_name = str(args.get("issueTypeName") or "").strip()
        if not issue_type_name:
            raise ValueError("issueTypeName is required")
        description = str(args.get("description") or "").strip()
        body: dict[str, Any] = {
            "fields": {
                "project": {"key": project},
                "summary": summary,
                "issuetype": {"name": issue_type_name},
            }
        }
        if description:
            body["fields"]["description"] = _adf_text(description)
        res = _jira_request("POST", "/issue", body=body)
        if not isinstance(res, dict):
            return {}
        return {"id": res.get("id"), "key": res.get("key"), "self": res.get("self")}

    if name == "jira_comment_issue":
        issue_key = validate_path_segment(str(args.get("issue_key") or ""), "issue_key")
        body_text = str(args.get("body") or "").strip()
        if not body_text:
            raise ValueError("body is required")
        res = _jira_request(
            "POST",
            f"/issue/{issue_key}/comment",
            body={"body": _adf_text(body_text)},
        )
        if not isinstance(res, dict):
            return {}
        return {
            "id": res.get("id"),
            "issue_key": issue_key,
            "self": res.get("self"),
            "created": truncate_text(str(res.get("created") or "")),
        }

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-jira", TOOLS, _call_tool)
