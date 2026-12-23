#!/usr/bin/env python3
"""Zero-dependency Expedia REST MCP connector for Modesty.

Expedia has no first-party personal API like Linear/Stripe, so this speaks
to a partner-style REST endpoint (Expedia Partner API, RapidAPI Expedia
gateway, or any compatible proxy) configured by env:

  EXPEDIA_API_KEY   required, sent as Authorization: Bearer
  EXPEDIA_API_BASE  optional, default https://api.expedia.com/v1

Search is read-only. Booking requires an explicit offer/property id from
a search result and charges the card on file at the account level, so
create/update/cancel are marked non-read-only. Cancel is destructive.
"""
from __future__ import annotations

import os
import re
from typing import Any

from _mcp_common import (
    clamp_int,
    http_json_request,
    run_mcp_server,
    tool_spec,
    truncate_text,
    validate_path_segment,
)

_DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")


def _api_key() -> str:
    key = os.environ.get("EXPEDIA_API_KEY", "").strip()
    if not key:
        raise RuntimeError(
            "EXPEDIA_API_KEY is not set (configure the Expedia connector in Modesty)"
        )
    return key


def _base() -> str:
    return (
        os.environ.get("EXPEDIA_API_BASE", "https://api.expedia.com/v1")
        .strip()
        .rstrip("/")
    )


def _req(
    method: str,
    path: str,
    *,
    params: dict[str, Any] | None = None,
    json_body: Any = None,
) -> Any:
    return http_json_request(
        method,
        f"{_base()}{path}",
        headers={"Authorization": f"Bearer {_api_key()}"},
        params=params,
        json_body=json_body,
    )


def _date(value: Any, field_name: str) -> str:
    val = str(value or "").strip()
    if not _DATE_RE.fullmatch(val):
        raise ValueError(f"{field_name} is required and must be YYYY-MM-DD")
    return val


def _trim(value: Any, field_name: str) -> str:
    val = str(value or "").strip()
    if not val:
        raise ValueError(f"{field_name} is required")
    return val


TOOLS: list[dict[str, Any]] = [
    tool_spec(
        "expedia_whoami",
        "Verify the Expedia API key and return the authenticated account profile.",
        read_only=True,
    ),
    tool_spec(
        "expedia_search_hotels",
        "Search Expedia hotels by destination and stay dates. "
        "Use results to pick a property_id / offer_id for expedia_create_booking.",
        properties={
            "destination": {"type": "string", "description": "Destination city, airport code, or place name."},
            "check_in": {"type": "string", "description": "Check-in date YYYY-MM-DD."},
            "check_out": {"type": "string", "description": "Check-out date YYYY-MM-DD."},
            "guests": {"type": "integer", "description": "Number of guests (1-10, default 1).", "default": 1},
            "limit": {"type": "integer", "description": "Max results (1-25, default 10).", "default": 10},
        },
        required=["destination", "check_in", "check_out"],
        read_only=True,
    ),
    tool_spec(
        "expedia_search_flights",
        "Search Expedia flights by origin, destination, and travel dates.",
        properties={
            "origin": {"type": "string", "description": "Origin airport code or city."},
            "destination": {"type": "string", "description": "Destination airport code or city."},
            "depart_date": {"type": "string", "description": "Departure date YYYY-MM-DD."},
            "return_date": {"type": "string", "description": "Return date YYYY-MM-DD (optional)."},
            "passengers": {"type": "integer", "description": "Passengers (1-9, default 1).", "default": 1},
            "limit": {"type": "integer", "description": "Max results (1-25, default 10).", "default": 10},
        },
        required=["origin", "destination", "depart_date"],
        read_only=True,
    ),
    tool_spec(
        "expedia_list_bookings",
        "List Expedia bookings on the account (itinerary numbers and status).",
        properties={
            "limit": {"type": "integer", "description": "Max bookings (1-25, default 10).", "default": 10},
        },
        read_only=True,
    ),
    tool_spec(
        "expedia_get_booking",
        "Get one Expedia booking by itinerary/booking ID.",
        properties={
            "booking_id": {"type": "string", "description": "Expedia itinerary or booking ID."},
        },
        required=["booking_id"],
        read_only=True,
    ),
    tool_spec(
        "expedia_create_booking",
        "Create a hotel booking from a searched offer. Charges the card on file.",
        properties={
            "offer_id": {"type": "string", "description": "Offer ID returned by expedia_search_hotels."},
            "property_id": {"type": "string", "description": "Property ID returned by expedia_search_hotels."},
            "check_in": {"type": "string", "description": "Check-in date YYYY-MM-DD."},
            "check_out": {"type": "string", "description": "Check-out date YYYY-MM-DD."},
            "guests": {"type": "integer", "description": "Number of guests (1-10, default 1).", "default": 1},
            "contact_name": {"type": "string", "description": "Lead guest full name."},
            "contact_email": {"type": "string", "description": "Lead guest email."},
        },
        required=["offer_id", "property_id", "check_in", "check_out", "contact_name"],
        read_only=False,
    ),
    tool_spec(
        "expedia_update_booking",
        "Modify an existing booking's dates or guest count.",
        properties={
            "booking_id": {"type": "string", "description": "Expedia itinerary or booking ID."},
            "check_in": {"type": "string", "description": "New check-in date YYYY-MM-DD (optional)."},
            "check_out": {"type": "string", "description": "New check-out date YYYY-MM-DD (optional)."},
            "guests": {"type": "integer", "description": "New guest count (1-10, optional)."},
        },
        required=["booking_id"],
        read_only=False,
    ),
    tool_spec(
        "expedia_cancel_booking",
        "Cancel an Expedia booking. This is final and may incur a fee.",
        properties={
            "booking_id": {"type": "string", "description": "Expedia itinerary or booking ID."},
        },
        required=["booking_id"],
        read_only=False,
        destructive=True,
    ),
]


def _call_tool(name: str, args: dict[str, Any]) -> Any:
    if name == "expedia_whoami":
        return _req("GET", "/account")

    if name == "expedia_search_hotels":
        params: dict[str, Any] = {
            "destination": _trim(args.get("destination"), "destination"),
            "check_in": _date(args.get("check_in"), "check_in"),
            "check_out": _date(args.get("check_out"), "check_out"),
            "guests": clamp_int(args.get("guests"), 1, 1, 10),
            "limit": clamp_int(args.get("limit"), 10, 1, 25),
        }
        return _req("GET", "/hotels/search", params=params)

    if name == "expedia_search_flights":
        params = {
            "origin": _trim(args.get("origin"), "origin"),
            "destination": _trim(args.get("destination"), "destination"),
            "depart_date": _date(args.get("depart_date"), "depart_date"),
            "passengers": clamp_int(args.get("passengers"), 1, 1, 9),
            "limit": clamp_int(args.get("limit"), 10, 1, 25),
        }
        if args.get("return_date"):
            params["return_date"] = _date(args.get("return_date"), "return_date")
        return _req("GET", "/flights/search", params=params)

    if name == "expedia_list_bookings":
        return _req(
            "GET",
            "/bookings",
            params={"limit": clamp_int(args.get("limit"), 10, 1, 25)},
        )

    if name == "expedia_get_booking":
        booking_id = validate_path_segment(
            _trim(args.get("booking_id"), "booking_id"), "booking_id"
        )
        return _req("GET", f"/bookings/{booking_id}")

    if name == "expedia_create_booking":
        body: dict[str, Any] = {
            "offer_id": _trim(args.get("offer_id"), "offer_id"),
            "property_id": _trim(args.get("property_id"), "property_id"),
            "check_in": _date(args.get("check_in"), "check_in"),
            "check_out": _date(args.get("check_out"), "check_out"),
            "guests": clamp_int(args.get("guests"), 1, 1, 10),
            "contact_name": _trim(args.get("contact_name"), "contact_name"),
        }
        if args.get("contact_email"):
            body["contact_email"] = str(args["contact_email"]).strip()
        resp = _req("POST", "/bookings", json_body=body)
        if isinstance(resp, dict) and resp.get("confirmation"):
            resp = dict(resp)
            resp["confirmation"] = truncate_text(str(resp["confirmation"]), 4000)
        return resp

    if name == "expedia_update_booking":
        booking_id = validate_path_segment(
            _trim(args.get("booking_id"), "booking_id"), "booking_id"
        )
        body = {}
        if args.get("check_in"):
            body["check_in"] = _date(args.get("check_in"), "check_in")
        if args.get("check_out"):
            body["check_out"] = _date(args.get("check_out"), "check_out")
        if args.get("guests") is not None:
            body["guests"] = clamp_int(args.get("guests"), 1, 1, 10)
        if not body:
            raise ValueError("at least one of check_in, check_out, or guests is required")
        return _req("PATCH", f"/bookings/{booking_id}", json_body=body)

    if name == "expedia_cancel_booking":
        booking_id = validate_path_segment(
            _trim(args.get("booking_id"), "booking_id"), "booking_id"
        )
        return _req("DELETE", f"/bookings/{booking_id}")

    raise ValueError(f"Unknown tool: {name}")


if __name__ == "__main__":
    run_mcp_server("modesty-expedia", TOOLS, _call_tool)
