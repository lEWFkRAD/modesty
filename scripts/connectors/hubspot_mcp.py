#!/usr/bin/env python3
"""Zero-dependency HubSpot CRM REST API MCP connector for Modesty."""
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
    return (os.environ.get("HUBSPOT_API_URL") or "https://api.hubapi.com").strip().rstrip("/")


def _token() -> str:
    token = (os.environ.get("HUBSPOT_TOKEN") or "").strip()
    if not token:
        raise RuntimeError("HUBSPOT_TOKEN is not set")
    return token


def _hs_request(
    method: str,
    path: str,
    *,
    params: dict[str, Any] | None = None,
    body: dict[str, Any] | None = None,
) -> Any:
    return http_json_request(
        method,
        _api_base() + path,
        headers={
            "Authorization": f"Bearer {_token()}",
            "Accept": "application/json",
        },
        params=params,
        json_body=body,
    )


def _summarize(obj: Any) -> Any:
    """Flatten a HubSpot CRM object (``id`` + ``properties``) for display."""
    if not isinstance(obj, dict):
        return obj
    properties = obj.get("properties")
    if not isinstance(properties, dict):
        return obj
    summary: dict[str, Any] = {"id": obj.get("id")}
    for key, value in properties.items():
        summary[key] = truncate_text(value) if isinstance(value, str) else value
    for key in ("createdAt", "updatedAt", "archived"):
        if key in obj:
            summary[key] = obj[key]
    return summary


def _summarize_list(resp: Any) -> Any:
    if isinstance(resp, dict) and isinstance(resp.get("results"), list):
        return [_summarize(item) for item in resp["results"]]
    return resp


def _properties_from_args(args: dict[str, Any], convenience_keys: tuple[str, ...]) -> dict[str, Any]:
    properties = args.get("properties")
    if isinstance(properties, dict) and properties:
        return dict(properties)
    built = {key: args[key] for key in convenience_keys if key in args and args[key] not in (None, "")}
    return built


TOOLS = [
    tool_spec(
        "hubspot_whoami",
        "Check HubSpot connectivity and report the authenticated portal and token prefix.",
        read_only=True,
    ),
    tool_spec(
        "hubspot_search_contacts",
        "Search HubSpot contacts with filterGroups and/or a query string.",
        {
            "filterGroups": {
                "type": "array",
                "description": "HubSpot search filterGroups, e.g. [{'filters': [{'propertyName': 'email', 'operator': 'EQ', 'value': 'a@example.com'}]}].",
                "items": {"type": "object"},
            },
            "query": {
                "type": "string",
                "description": "Free-text query passed as the search query.",
            },
            "properties": {
                "type": "array",
                "description": "Property names to return, e.g. ['email', 'firstname', 'lastname', 'company'].",
                "items": {"type": "string"},
            },
            "limit": {"type": "integer", "description": "Maximum results to return (1-100, default 20)."},
            "after": {"type": "string", "description": "Pagination cursor from a previous response."},
        },
        read_only=True,
    ),
    tool_spec(
        "hubspot_create_contact",
        "Create a HubSpot contact from properties.",
        {
            "properties": {
                "type": "object",
                "description": "HubSpot contact properties, e.g. {'email': 'a@example.com', 'firstname': 'Ada', 'lastname': 'Lovelace', 'company': 'Example'}.",
                "additionalProperties": True,
            },
            "email": {"type": "string"},
            "firstname": {"type": "string"},
            "lastname": {"type": "string"},
            "company": {"type": "string"},
            "phone": {"type": "string"},
            "jobtitle": {"type": "string"},
        },
        read_only=False,
    ),
    tool_spec(
        "hubspot_get_contact",
        "Get a HubSpot contact by ID.",
        {"contactId": {"type": "string"}},
        required=["contactId"],
        read_only=True,
    ),
    tool_spec(
        "hubspot_list_deals",
        "List HubSpot deals.",
        {
            "limit": {"type": "integer", "description": "Maximum results to return (1-100, default 20)."},
            "after": {"type": "string", "description": "Pagination cursor from a previous response."},
            "properties": {
                "type": "array",
                "description": "Property names to return, e.g. ['dealname', 'pipeline', 'dealstage', 'amount'].",
                "items": {"type": "string"},
            },
        },
        read_only=True,
    ),
    tool_spec(
        "hubspot_create_deal",
        "Create a HubSpot deal from properties.",
        {
            "properties": {
                "type": "object",
                "description": "HubSpot deal properties, e.g. {'dealname': 'Example deal', 'pipeline': 'default', 'dealstage': 'appointmentscheduled', 'amount': '1000'}.",
                "additionalProperties": True,
            },
            "dealname": {"type": "string"},
            "pipeline": {"type": "string"},
            "dealstage": {"type": "string"},
            "amount": {"type": "string"},
            "closeDate": {"type": "string"},
        },
        read_only=False,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "hubspot_whoami":
        resp = _hs_request("GET", "/account-info/v3/details")
        if isinstance(resp, dict):
            return {**resp, "ok": True}
        return {"ok": True, "details": resp}

    if name == "hubspot_search_contacts":
        limit = clamp_int(args.get("limit"), 20, 1, 100)
        body: dict[str, Any] = {"limit": limit}
        if args.get("filterGroups"):
            body["filterGroups"] = args["filterGroups"]
        if args.get("query"):
            body["query"] = str(args["query"])
        if args.get("properties"):
            body["properties"] = args["properties"]
        if args.get("after"):
            body["after"] = str(args["after"])
        return _summarize_list(_hs_request("POST", "/crm/v3/objects/contacts/search", body=body))

    if name == "hubspot_create_contact":
        properties = _properties_from_args(
            args, ("email", "firstname", "lastname", "company", "phone", "jobtitle")
        )
        if not properties:
            raise ValueError("properties is required")
        return _summarize(_hs_request("POST", "/crm/v3/objects/contacts", body={"properties": properties}))

    if name == "hubspot_get_contact":
        contact_id = validate_path_segment(str(args.get("contactId") or ""), "contactId")
        return _summarize(_hs_request("GET", f"/crm/v3/objects/contacts/{contact_id}"))

    if name == "hubspot_list_deals":
        limit = clamp_int(args.get("limit"), 20, 1, 100)
        params: dict[str, Any] = {"limit": limit}
        if args.get("after"):
            params["after"] = str(args["after"])
        if args.get("properties"):
            params["properties"] = ",".join(str(p) for p in args["properties"])
        return _summarize_list(_hs_request("GET", "/crm/v3/objects/deals", params=params))

    if name == "hubspot_create_deal":
        properties = _properties_from_args(args, ("dealname", "pipeline", "dealstage", "amount", "closeDate"))
        if not properties:
            raise ValueError("properties is required")
        return _summarize(_hs_request("POST", "/crm/v3/objects/deals", body={"properties": properties}))

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-hubspot", TOOLS, _call_tool)
