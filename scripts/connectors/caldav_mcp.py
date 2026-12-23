#!/usr/bin/env python3
"""Zero-dependency CalDAV Calendar MCP connector for Modesty (iCloud, Fastmail, Nextcloud, custom)."""
from __future__ import annotations

import base64
import os
import urllib.error
import urllib.parse
import urllib.request
import uuid
import xml.etree.ElementTree as ET
from datetime import datetime, timezone
from typing import Any

from _mcp_common import (
    clamp_int,
    run_mcp_server,
    tool_spec,
    truncate_text,
    validate_path_segment,
)

DAV_NS = "DAV:"
CALDAV_NS = "urn:ietf:params:xml:ns:caldav"


def _caldav_url() -> str:
    url = (os.environ.get("CALDAV_URL") or "").strip().rstrip("/")
    if not url:
        raise RuntimeError(
            "CALDAV_URL is not set (configure the Calendar CalDAV connector in Modesty)"
        )
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme not in ("https", "http"):
        raise RuntimeError("CALDAV_URL must use https:// (or http:// for local tests)")
    return url


def _auth_header() -> str:
    bearer = (os.environ.get("CALDAV_ACCESS_TOKEN") or "").strip()
    if bearer:
        return f"Bearer {bearer}"
    user = (os.environ.get("CALDAV_USERNAME") or "").strip()
    pwd = (os.environ.get("CALDAV_PASSWORD") or "").strip()
    if not user or not pwd:
        raise RuntimeError(
            "CALDAV_USERNAME and CALDAV_PASSWORD (or CALDAV_ACCESS_TOKEN) are required"
        )
    token = base64.b64encode(f"{user}:{pwd}".encode("utf-8")).decode("ascii")
    return f"Basic {token}"


def _dav_request(
    method: str,
    url: str,
    *,
    body: str | None = None,
    content_type: str = "application/xml; charset=utf-8",
    depth: str | None = None,
    timeout: float = 15.0,
) -> tuple[int, str]:
    headers = {
        "Authorization": _auth_header(),
        "User-Agent": "Modesty-CalDAV-Connector/1.0",
    }
    if body is not None:
        headers["Content-Type"] = content_type
    if depth is not None:
        headers["Depth"] = depth
    req = urllib.request.Request(
        url,
        data=body.encode("utf-8") if body is not None else None,
        headers=headers,
        method=method,
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            status = getattr(resp, "status", 200)
            raw = resp.read().decode("utf-8", errors="replace")
            return int(status), raw
    except urllib.error.HTTPError as exc:
        detail = exc.read().decode("utf-8", errors="replace")
        raise RuntimeError(
            f"CalDAV {method} failed with HTTP {exc.code}: {truncate_text(detail, 240)}"
        ) from None
    except urllib.error.URLError as exc:
        raise RuntimeError(f"CalDAV connection error: {exc.reason}") from None


def _parse_ics_events(ics_text: str) -> list[dict[str, Any]]:
    events: list[dict[str, Any]] = []
    current: dict[str, str] | None = None
    for raw_line in ics_text.splitlines():
        line = raw_line.strip()
        if line == "BEGIN:VEVENT":
            current = {}
            continue
        if line == "END:VEVENT":
            if current is not None:
                events.append(
                    {
                        "uid": current.get("UID", ""),
                        "summary": current.get("SUMMARY", ""),
                        "start": current.get("DTSTART", ""),
                        "end": current.get("DTEND", ""),
                        "location": current.get("LOCATION", ""),
                        "description": truncate_text(current.get("DESCRIPTION", ""), 2000),
                    }
                )
            current = None
            continue
        if current is not None and ":" in line:
            key_part, val = line.split(":", 1)
            key = key_part.split(";", 1)[0].upper()
            if key in ("UID", "SUMMARY", "DTSTART", "DTEND", "LOCATION", "DESCRIPTION"):
                current[key] = val.strip()
    return events


def _escape_ics(text: str) -> str:
    return (
        text.replace("\\", "\\\\")
        .replace("\r\n", "\\n")
        .replace("\n", "\\n")
        .replace(",", "\\,")
        .replace(";", "\\;")
    )


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "calendar_check_connection",
        "Verify CalDAV credentials and calendar endpoint reachability.",
        read_only=True,
    ),
    tool_spec(
        "calendar_list_calendars",
        "List available CalDAV calendars at the configured endpoint.",
        read_only=True,
    ),
    tool_spec(
        "calendar_list_events",
        "List upcoming events from a CalDAV calendar.",
        properties={
            "timeMin": {"type": "string", "description": "Optional UTC start bound (YYYYMMDDTHHMMSSZ)."},
            "timeMax": {"type": "string", "description": "Optional UTC end bound (YYYYMMDDTHHMMSSZ)."},
            "maxResults": {"type": "integer", "description": "Maximum events to return (1-200, default 25).", "default": 25},
        },
        read_only=True,
    ),
    tool_spec(
        "calendar_create_event",
        "Create a VEVENT in the configured CalDAV calendar.",
        properties={
            "summary": {"type": "string", "description": "Event title."},
            "start": {"type": "string", "description": "Start timestamp in iCalendar UTC format (YYYYMMDDTHHMMSSZ)."},
            "end": {"type": "string", "description": "End timestamp in iCalendar UTC format (YYYYMMDDTHHMMSSZ)."},
            "location": {"type": "string", "description": "Optional location."},
            "description": {"type": "string", "description": "Optional description."},
        },
        required=["summary", "start", "end"],
        read_only=False,
    ),
    tool_spec(
        "calendar_delete_event",
        "Delete an event from the configured CalDAV calendar by UID.",
        properties={
            "uid": {"type": "string", "description": "Event UID to delete."},
        },
        required=["uid"],
        read_only=False,
        destructive=True,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    base = _caldav_url()
    if name == "calendar_check_connection":
        propfind = (
            '<?xml version="1.0" encoding="utf-8"?>'
            '<d:propfind xmlns:d="DAV:"><d:prop><d:displayname/></d:prop></d:propfind>'
        )
        status, _ = _dav_request("PROPFIND", base, body=propfind, depth="0")
        return {"ok": 200 <= status < 300, "status": status, "endpoint": base}

    if name == "calendar_list_calendars":
        propfind = (
            '<?xml version="1.0" encoding="utf-8"?>'
            '<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">'
            "<d:prop><d:displayname/><d:resourcetype/></d:prop></d:propfind>"
        )
        _, xml_body = _dav_request("PROPFIND", base, body=propfind, depth="1")
        root = ET.fromstring(xml_body)
        calendars: list[dict[str, Any]] = []
        for resp in root.findall(f".//{{{DAV_NS}}}response"):
            href_el = resp.find(f"{{{DAV_NS}}}href")
            name_el = resp.find(f".//{{{DAV_NS}}}displayname")
            cal_el = resp.find(f".//{{{CALDAV_NS}}}calendar")
            if cal_el is not None:
                calendars.append(
                    {
                        "href": href_el.text.strip() if href_el is not None and href_el.text else "",
                        "name": name_el.text.strip() if name_el is not None and name_el.text else "",
                    }
                )
        return calendars

    if name == "calendar_list_events":
        limit = clamp_int(args.get("maxResults"), 25, 1, 200)
        time_min = str(args.get("timeMin") or "").strip()
        time_max = str(args.get("timeMax") or "").strip()
        time_filter = ""
        if time_min or time_max:
            attrs = []
            if time_min:
                attrs.append(f'start="{time_min}"')
            if time_max:
                attrs.append(f'end="{time_max}"')
            time_filter = f"<c:time-range {' '.join(attrs)}/>"
        report = (
            '<?xml version="1.0" encoding="utf-8"?>'
            '<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">'
            "<d:prop><d:getetag/><c:calendar-data/></d:prop>"
            "<c:filter><c:comp-filter name=\"VCALENDAR\">"
            f"<c:comp-filter name=\"VEVENT\">{time_filter}</c:comp-filter>"
            "</c:comp-filter></c:filter></c:calendar-query>"
        )
        _, xml_body = _dav_request("REPORT", base, body=report, depth="1")
        root = ET.fromstring(xml_body)
        out: list[dict[str, Any]] = []
        for cal_data in root.findall(f".//{{{CALDAV_NS}}}calendar-data"):
            if cal_data.text:
                out.extend(_parse_ics_events(cal_data.text))
        return out[:limit]

    if name == "calendar_create_event":
        summary = str(args.get("summary") or "").strip()
        start = str(args.get("start") or "").strip()
        end = str(args.get("end") or "").strip()
        if not summary or not start or not end:
            raise ValueError("summary, start, and end are required")
        uid = f"modesty-{uuid.uuid4().hex}"
        dtstamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
        lines = [
            "BEGIN:VCALENDAR",
            "VERSION:2.0",
            "PRODID:-//Modesty//CalDAV Connector//EN",
            "BEGIN:VEVENT",
            f"UID:{uid}",
            f"DTSTAMP:{dtstamp}",
            f"DTSTART:{start}",
            f"DTEND:{end}",
            f"SUMMARY:{_escape_ics(summary)}",
        ]
        if args.get("location"):
            lines.append(f"LOCATION:{_escape_ics(str(args['location']))}")
        if args.get("description"):
            lines.append(f"DESCRIPTION:{_escape_ics(str(args['description']))}")
        lines.extend(["END:VEVENT", "END:VCALENDAR", ""])
        ics = "\r\n".join(lines)
        event_url = f"{base}/{urllib.parse.quote(uid, safe='')}.ics"
        status, _ = _dav_request("PUT", event_url, body=ics, content_type="text/calendar; charset=utf-8")
        return {"ok": 200 <= status < 300, "uid": uid, "url": event_url, "status": status}

    if name == "calendar_delete_event":
        uid = validate_path_segment(args.get("uid"), "uid")
        event_url = f"{base}/{urllib.parse.quote(uid, safe='')}.ics"
        status, _ = _dav_request("DELETE", event_url)
        return {"ok": 200 <= status < 300, "uid": uid, "deleted": True, "status": status}

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("calendar", TOOLS, _call_tool)
