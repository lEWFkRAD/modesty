#!/usr/bin/env python3
"""Zero-dependency Google Calendar REST API v3 MCP connector for Modesty."""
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
    return (
        os.environ.get("GOOGLE_CALENDAR_API_URL")
        or "https://www.googleapis.com/calendar/v3"
    ).strip().rstrip("/")


def _token() -> str:
    tok = os.environ.get("GOOGLE_ACCESS_TOKEN", "").strip()
    if not tok:
        raise RuntimeError(
            "GOOGLE_ACCESS_TOKEN is not set (configure the Google Calendar connector in Modesty)"
        )
    return tok


def _request(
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


def _calendar_id(args: dict[str, Any]) -> str:
    raw = args.get("calendarId")
    if raw is None or str(raw).strip() == "":
        raw = os.environ.get("GOOGLE_CALENDAR_ID") or "primary"
    cleaned = validate_path_segment(raw, "calendarId")
    return urllib.parse.quote(cleaned, safe="")


def _event_id(args: dict[str, Any]) -> str:
    cleaned = validate_path_segment(args.get("eventId"), "eventId")
    return urllib.parse.quote(cleaned, safe="")


def _summarize_event(event: dict[str, Any]) -> dict[str, Any]:
    return {
        "id": event.get("id"),
        "status": event.get("status"),
        "summary": event.get("summary"),
        "description": truncate_text(str(event.get("description") or ""), 6000),
        "start": event.get("start"),
        "end": event.get("end"),
        "htmlLink": event.get("htmlLink"),
        "location": event.get("location"),
    }


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "google_calendar_whoami",
        "Verify the Google access token and return the primary calendar entry.",
        read_only=True,
    ),
    tool_spec(
        "google_calendar_list_events",
        "List events on a Google Calendar.",
        properties={
            "calendarId": {"type": "string", "description": "Calendar ID (default: GOOGLE_CALENDAR_ID or 'primary')."},
            "timeMin": {"type": "string", "description": "RFC 3339 timestamp; only events starting after this time."},
            "timeMax": {"type": "string", "description": "RFC 3339 timestamp; only events ending before this time."},
            "maxResults": {"type": "integer", "description": "Max events (1-250, default 20).", "default": 20},
        },
        read_only=True,
    ),
    tool_spec(
        "google_calendar_get_event",
        "Get details for a specific Google Calendar event.",
        properties={
            "calendarId": {"type": "string", "description": "Calendar ID (default: GOOGLE_CALENDAR_ID or 'primary')."},
            "eventId": {"type": "string", "description": "Event ID."},
        },
        required=["eventId"],
        read_only=True,
    ),
    tool_spec(
        "google_calendar_create_event",
        "Create a new Google Calendar event.",
        properties={
            "calendarId": {"type": "string", "description": "Calendar ID (default: GOOGLE_CALENDAR_ID or 'primary')."},
            "summary": {"type": "string", "description": "Event title."},
            "start": {"type": "object", "description": "Event start, e.g. {'dateTime': '2026-01-01T10:00:00Z', 'timeZone': 'UTC'} or {'date': '2026-01-01'}."},
            "end": {"type": "object", "description": "Event end, e.g. {'dateTime': '2026-01-01T11:00:00Z', 'timeZone': 'UTC'} or {'date': '2026-01-02'}."},
        },
        required=["summary", "start", "end"],
        read_only=False,
    ),
    tool_spec(
        "google_calendar_delete_event",
        "Delete a Google Calendar event.",
        properties={
            "calendarId": {"type": "string", "description": "Calendar ID (default: GOOGLE_CALENDAR_ID or 'primary')."},
            "eventId": {"type": "string", "description": "Event ID."},
        },
        required=["eventId"],
        read_only=False,
        destructive=True,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "google_calendar_whoami":
        u = _request("GET", "/users/me/calendarList/primary")
        return {
            "id": u.get("id"),
            "summary": u.get("summary"),
            "description": truncate_text(str(u.get("description") or ""), 6000),
            "accessRole": u.get("accessRole"),
        }

    if name == "google_calendar_list_events":
        limit = clamp_int(args.get("maxResults"), 20, 1, 250)
        res = _request(
            "GET",
            f"/calendars/{_calendar_id(args)}/events",
            params={
                "timeMin": args.get("timeMin"),
                "timeMax": args.get("timeMax"),
                "maxResults": limit,
            },
        )
        items = res.get("items") if isinstance(res, dict) else None
        return [
            _summarize_event(event)
            for event in (items if isinstance(items, list) else [])
            if isinstance(event, dict)
        ]

    if name == "google_calendar_get_event":
        res = _request(
            "GET",
            f"/calendars/{_calendar_id(args)}/events/{_event_id(args)}",
        )
        return _summarize_event(res) if isinstance(res, dict) else res

    if name == "google_calendar_create_event":
        summary = str(args.get("summary") or "").strip()
        if not summary:
            raise ValueError("summary is required")
        start = args.get("start")
        if not isinstance(start, dict) or not start:
            raise ValueError("start must be a non-empty object")
        end = args.get("end")
        if not isinstance(end, dict) or not end:
            raise ValueError("end must be a non-empty object")
        res = _request(
            "POST",
            f"/calendars/{_calendar_id(args)}/events",
            body={"summary": summary, "start": start, "end": end},
        )
        if isinstance(res, dict):
            return {
                "id": res.get("id"),
                "status": res.get("status"),
                "summary": res.get("summary"),
                "start": res.get("start"),
                "end": res.get("end"),
                "htmlLink": res.get("htmlLink"),
            }
        return res

    if name == "google_calendar_delete_event":
        event_id = _event_id(args)
        res = _request(
            "DELETE",
            f"/calendars/{_calendar_id(args)}/events/{event_id}",
        )
        if isinstance(res, dict) and res:
            return res
        return {"ok": True, "id": event_id}

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-google-calendar", TOOLS, _call_tool)
