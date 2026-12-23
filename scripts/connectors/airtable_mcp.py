#!/usr/bin/env python3
"""Zero-dependency Airtable REST API v0 MCP connector for Modesty."""
from __future__ import annotations

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from _mcp_common import (
    clamp_int,
    http_json_request,
    run_mcp_server,
    tool_spec,
    truncate_text,
    validate_path_segment,
)

DEFAULT_API_BASE = "https://api.airtable.com/v0"


def _api_base() -> str:
    return (os.environ.get("AIRTABLE_API_URL") or DEFAULT_API_BASE).rstrip("/")


def _token() -> str:
    token = os.environ.get("AIRTABLE_TOKEN")
    if not token:
        raise RuntimeError(
            "AIRTABLE_TOKEN is not set (configure the Airtable connector in Modesty)"
        )
    return token


def _headers() -> dict:
    return {
        "Authorization": f"Bearer {_token()}",
        "Accept": "application/json",
    }


def _req(method: str, path: str, params=None, json_body=None):
    return http_json_request(
        method,
        _api_base() + path,
        headers=_headers(),
        params=params,
        json_body=json_body,
    )


def _require_fields(args: dict) -> dict:
    fields = args.get("fields")
    if not isinstance(fields, dict) or not fields:
        raise ValueError("fields is required and must be a non-empty object")
    return fields


TOOLS = [
    tool_spec(
        "airtable_whoami",
        "Return the authenticated Airtable user (health check).",
        {},
        read_only=True,
    ),
    tool_spec(
        "airtable_list_bases",
        "List Airtable bases accessible to the configured token.",
        {},
        read_only=True,
    ),
    tool_spec(
        "airtable_list_records",
        "List records from an Airtable table, optionally filtered by formula.",
        {
            "base_id": {"type": "string", "description": "Airtable base ID."},
            "table": {"type": "string", "description": "Table name or ID."},
            "filterByFormula": {
                "type": "string",
                "description": "Optional Airtable filterByFormula expression.",
            },
            "maxRecords": {
                "type": "integer",
                "description": "Maximum records to return, clamped to 1-100 (default 20).",
                "default": 20,
            },
        },
        required=["base_id", "table"],
        read_only=True,
    ),
    tool_spec(
        "airtable_get_record",
        "Get a single Airtable record by ID.",
        {
            "base_id": {"type": "string", "description": "Airtable base ID."},
            "table": {"type": "string", "description": "Table name or ID."},
            "record_id": {"type": "string", "description": "Airtable record ID."},
        },
        required=["base_id", "table", "record_id"],
        read_only=True,
    ),
    tool_spec(
        "airtable_create_record",
        "Create a record in an Airtable table.",
        {
            "base_id": {"type": "string", "description": "Airtable base ID."},
            "table": {"type": "string", "description": "Table name or ID."},
            "fields": {
                "type": "object",
                "description": "Field name to value mapping for the new record.",
            },
        },
        required=["base_id", "table", "fields"],
        read_only=False,
    ),
    tool_spec(
        "airtable_update_record",
        "Update an existing Airtable record by ID.",
        {
            "base_id": {"type": "string", "description": "Airtable base ID."},
            "table": {"type": "string", "description": "Table name or ID."},
            "record_id": {"type": "string", "description": "Airtable record ID."},
            "fields": {
                "type": "object",
                "description": "Field name to value mapping to update.",
            },
        },
        required=["base_id", "table", "record_id", "fields"],
        read_only=False,
    ),
]


def _call_tool(name: str, args: dict):
    if name == "airtable_whoami":
        return _req("GET", "/users/current")

    if name == "airtable_list_bases":
        return _req("GET", "/bases")

    if name == "airtable_list_records":
        base_id = validate_path_segment(args.get("base_id"), "base_id")
        table = validate_path_segment(args.get("table"), "table")
        params: dict = {
            "maxRecords": clamp_int(args.get("maxRecords"), 20, 1, 100)
        }
        formula = args.get("filterByFormula")
        if formula:
            params["filterByFormula"] = truncate_text(str(formula), 8000)
        return _req("GET", f"/{base_id}/{table}", params=params)

    if name == "airtable_get_record":
        base_id = validate_path_segment(args.get("base_id"), "base_id")
        table = validate_path_segment(args.get("table"), "table")
        record_id = validate_path_segment(args.get("record_id"), "record_id")
        return _req("GET", f"/{base_id}/{table}/{record_id}")

    if name == "airtable_create_record":
        base_id = validate_path_segment(args.get("base_id"), "base_id")
        table = validate_path_segment(args.get("table"), "table")
        return _req(
            "POST",
            f"/{base_id}/{table}",
            json_body={"fields": _require_fields(args)},
        )

    if name == "airtable_update_record":
        base_id = validate_path_segment(args.get("base_id"), "base_id")
        table = validate_path_segment(args.get("table"), "table")
        record_id = validate_path_segment(args.get("record_id"), "record_id")
        return _req(
            "PATCH",
            f"/{base_id}/{table}/{record_id}",
            json_body={"fields": _require_fields(args)},
        )

    raise ValueError(f"unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-airtable", TOOLS, _call_tool)
