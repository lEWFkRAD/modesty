#!/usr/bin/env python3
"""Zero-dependency Salesforce REST API MCP connector for Modesty."""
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
    base = (os.environ.get("SALESFORCE_INSTANCE_URL") or "").strip().rstrip("/")
    if not base:
        raise RuntimeError(
            "SALESFORCE_INSTANCE_URL is not set (configure the Salesforce connector in Modesty)"
        )
    return base


def _token() -> str:
    tok = (os.environ.get("SALESFORCE_ACCESS_TOKEN") or "").strip()
    if not tok:
        raise RuntimeError(
            "SALESFORCE_ACCESS_TOKEN is not set (configure the Salesforce connector in Modesty)"
        )
    return tok


def _api_version() -> str:
    version = (os.environ.get("SALESFORCE_API_VERSION") or "v59.0").strip() or "v59.0"
    return validate_path_segment(version, "SALESFORCE_API_VERSION")


def _sf_request(
    method: str,
    path: str,
    *,
    params: dict[str, Any] | None = None,
    body: Any = None,
) -> Any:
    return http_json_request(
        method,
        f"{_api_base()}/services/data/{_api_version()}{path}",
        headers={
            "Authorization": f"Bearer {_token()}",
            "Accept": "application/json",
        },
        params=params,
        json_body=body,
    )


def _sobject(args: dict[str, Any]) -> str:
    raw = args.get("sobject") or args.get("sObject") or args.get("object")
    return validate_path_segment(raw, "sobject")


def _record_id(args: dict[str, Any]) -> str:
    raw = args.get("id") or args.get("record_id") or args.get("recordId")
    return validate_path_segment(raw, "id")


def _fields(args: dict[str, Any]) -> dict[str, Any]:
    fields = args.get("fields")
    if not isinstance(fields, dict) or not fields:
        raise ValueError("fields is required and must be a non-empty object")
    return dict(fields)


def _result(resp: Any) -> Any:
    if isinstance(resp, str):
        return truncate_text(resp)
    return resp


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "salesforce_whoami",
        "Verify the Salesforce access token by describing the User sObject.",
        read_only=True,
    ),
    tool_spec(
        "salesforce_query",
        "Run a SOQL query against the Salesforce REST API.",
        properties={
            "q": {"type": "string", "description": "SOQL query, e.g. 'SELECT Id, Name FROM Account LIMIT 10'."},
            "limit": {"type": "integer", "description": "Optional SOQL LIMIT (1-200). Only appended when provided and the query has no LIMIT clause."},
        },
        required=["q"],
        read_only=True,
    ),
    tool_spec(
        "salesforce_get_record",
        "Get a single Salesforce record by sObject type and record ID.",
        properties={
            "sobject": {"type": "string", "description": "Salesforce sObject type, e.g. Account or Contact."},
            "id": {"type": "string", "description": "Salesforce record ID."},
        },
        required=["sobject", "id"],
        read_only=True,
    ),
    tool_spec(
        "salesforce_create_record",
        "Create a Salesforce record from a fields object.",
        properties={
            "sobject": {"type": "string", "description": "Salesforce sObject type, e.g. Account or Contact."},
            "fields": {
                "type": "object",
                "description": "Field name to value mapping for the new record.",
                "additionalProperties": True,
            },
        },
        required=["sobject", "fields"],
        read_only=False,
    ),
    tool_spec(
        "salesforce_update_record",
        "Update a Salesforce record by sObject type and record ID with a fields object.",
        properties={
            "sobject": {"type": "string", "description": "Salesforce sObject type, e.g. Account or Contact."},
            "id": {"type": "string", "description": "Salesforce record ID."},
            "fields": {
                "type": "object",
                "description": "Field name to value mapping to update.",
                "additionalProperties": True,
            },
        },
        required=["sobject", "id", "fields"],
        read_only=False,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "salesforce_whoami":
        return _result(_sf_request("GET", "/sobjects/User/describe"))

    if name == "salesforce_query":
        q = str(args.get("q") or "").strip()
        if not q:
            raise ValueError("q is required")
        if args.get("limit") is not None:
            limit = clamp_int(args.get("limit"), 200, 1, 200)
            if "limit" not in q.lower():
                q = f"{q} LIMIT {limit}"
        return _result(_sf_request("GET", "/query", params={"q": q}))

    if name == "salesforce_get_record":
        return _result(
            _sf_request("GET", f"/sobjects/{_sobject(args)}/{_record_id(args)}")
        )

    if name == "salesforce_create_record":
        return _result(
            _sf_request(
                "POST",
                f"/sobjects/{_sobject(args)}",
                body=_fields(args),
            )
        )

    if name == "salesforce_update_record":
        return _result(
            _sf_request(
                "PATCH",
                f"/sobjects/{_sobject(args)}/{_record_id(args)}",
                body=_fields(args),
            )
        )

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-salesforce", TOOLS, _call_tool)
