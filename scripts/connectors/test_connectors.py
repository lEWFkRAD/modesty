#!/usr/bin/env python3
"""Offline unit & stdio MCP handshake tests for Modesty built-in connectors."""
from __future__ import annotations

import json
import os
import subprocess
import sys
import unittest
from pathlib import Path
from unittest import mock

CONNECTORS_DIR = Path(__file__).resolve().parent
if str(CONNECTORS_DIR) not in sys.path:
    sys.path.insert(0, str(CONNECTORS_DIR))

import _mcp_common  # noqa: E402
import airtable_mcp  # noqa: E402
import caldav_mcp  # noqa: E402
import cloudflare_mcp  # noqa: E402
import dropbox_mcp  # noqa: E402
import expedia_mcp  # noqa: E402
import figma_mcp  # noqa: E402
import github_mcp  # noqa: E402
import gitlab_mcp  # noqa: E402
import google_calendar_mcp  # noqa: E402
import google_drive_mcp  # noqa: E402
import hubspot_mcp  # noqa: E402
import jira_mcp  # noqa: E402
import linear_mcp  # noqa: E402
import mail_mcp  # noqa: E402
import notion_mcp  # noqa: E402
import salesforce_mcp  # noqa: E402
import sentry_mcp  # noqa: E402
import shopify_mcp  # noqa: E402
import slack_mcp  # noqa: E402
import stripe_mcp  # noqa: E402

ALL_CONNECTORS = [
    ("mail_mcp.py", mail_mcp),
    ("caldav_mcp.py", caldav_mcp),
    ("cloudflare_mcp.py", cloudflare_mcp),
    ("stripe_mcp.py", stripe_mcp),
    ("github_mcp.py", github_mcp),
    ("gitlab_mcp.py", gitlab_mcp),
    ("linear_mcp.py", linear_mcp),
    ("slack_mcp.py", slack_mcp),
    ("notion_mcp.py", notion_mcp),
    ("expedia_mcp.py", expedia_mcp),
    ("figma_mcp.py", figma_mcp),
    ("jira_mcp.py", jira_mcp),
    ("sentry_mcp.py", sentry_mcp),
    ("airtable_mcp.py", airtable_mcp),
    ("hubspot_mcp.py", hubspot_mcp),
    ("salesforce_mcp.py", salesforce_mcp),
    ("shopify_mcp.py", shopify_mcp),
    ("google_calendar_mcp.py", google_calendar_mcp),
    ("google_drive_mcp.py", google_drive_mcp),
    ("dropbox_mcp.py", dropbox_mcp),
]


class ConnectorTests(unittest.TestCase):
    def test_every_tool_declares_explicit_read_only_hint(self) -> None:
        for fname, mod in ALL_CONNECTORS:
            tools = mod.TOOLS
            self.assertGreaterEqual(len(tools), 5, f"{fname} should expose tools")
            read_count = 0
            write_count = 0
            for t in tools:
                self.assertIn("annotations", t, f"{fname}:{t['name']} missing annotations")
                ro = t["annotations"].get("readOnlyHint")
                self.assertIsInstance(ro, bool, f"{fname}:{t['name']} readOnlyHint must be bool")
                if ro:
                    read_count += 1
                else:
                    write_count += 1
            self.assertGreater(read_count, 0, f"{fname} must have read-only tools")
            self.assertGreater(write_count, 0, f"{fname} must have write tools")

    def test_validate_path_segment_blocks_traversal_and_query_injection(self) -> None:
        self.assertEqual(_mcp_common.validate_path_segment("cus_123ABC", "id"), "cus_123ABC")
        for bad in ("", "..", "../etc/passwd", "a/b", "a\\b", "id?admin=1", "id#frag", "has space"):
            with self.assertRaises(ValueError, msg=f"should reject {bad!r}"):
                _mcp_common.validate_path_segment(bad, "id")

    def test_stripe_nested_form_encoding(self) -> None:
        encoded = _mcp_common.encode_stripe_form(
            {
                "line_items": [{"price": "price_123", "quantity": 2}],
                "auto_advance": False,
                "ignored": None,
            }
        )
        self.assertIn(("line_items[0][price]", "price_123"), encoded)
        self.assertIn(("line_items[0][quantity]", "2"), encoded)
        self.assertIn(("auto_advance", "false"), encoded)
        self.assertFalse(any(k == "ignored" for k, _ in encoded))

    def test_mail_rejects_crlf_header_injection(self) -> None:
        with self.assertRaises(ValueError):
            mail_mcp._build_email(
                "me@example.com",
                ["victim@example.com\r\nBcc: attacker@evil.com"],
                "Hello",
                "Body",
            )
        with self.assertRaises(ValueError):
            mail_mcp._build_email(
                "me@example.com",
                ["ok@example.com"],
                "Hi\nX-Injected: yes",
                "Body",
            )

    def test_mail_read_uses_body_peek_and_parses_headers(self) -> None:
        fake_imap = mock.MagicMock()
        fake_imap.__enter__.return_value = fake_imap
        fake_imap.select.return_value = ("OK", [b"1"])
        fake_imap.uid.side_effect = [
            ("OK", [b"42"]),
            (
                "OK",
                [
                    (
                        b"1 (UID 42 FLAGS () BODY[HEADER.FIELDS (FROM TO SUBJECT DATE MESSAGE-ID)] {80}",
                        b"From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: Invoice #9\r\nDate: Sat, 6 Dec 2026 10:00:00 -0500\r\nMessage-ID: <m1@example.com>\r\n\r\n",
                    )
                ],
            ),
        ]
        env = {
            "MAIL_IMAP_HOST": "imap.example.com",
            "MAIL_USERNAME": "bob@example.com",
            "MAIL_PASSWORD": "app-password",
        }
        with mock.patch.dict(os.environ, env, clear=False), mock.patch.object(
            mail_mcp, "_connect_imap", return_value=fake_imap
        ):
            res = mail_mcp._call_tool("mail_list_messages", {"folder": "INBOX", "limit": 5})
        self.assertEqual(len(res["messages"]), 1)
        self.assertEqual(res["messages"][0]["uid"], "42")
        self.assertEqual(res["messages"][0]["subject"], "Invoice #9")
        self.assertTrue(res["messages"][0]["unread"])
        fetch_args = fake_imap.uid.call_args_list[1][0]
        self.assertIn("BODY.PEEK", fetch_args[2])

    def test_cloudflare_and_stripe_mocked_calls(self) -> None:
        with mock.patch.dict(os.environ, {"CLOUDFLARE_API_TOKEN": "cf_tok"}, clear=False), mock.patch.object(
            cloudflare_mcp, "http_json_request", return_value={"success": True, "result": [{"id": "z1", "name": "example.com", "status": "active"}]}
        ):
            zones = cloudflare_mcp._call_tool("cf_list_zones", {})
            self.assertEqual(zones[0]["name"], "example.com")

        with mock.patch.dict(os.environ, {"STRIPE_API_KEY": "sk_test_123"}, clear=False), mock.patch.object(
            stripe_mcp,
            "http_json_request",
            return_value={"livemode": False, "available": [{"amount": 12500, "currency": "usd"}], "pending": []},
        ):
            bal = stripe_mcp._call_tool("stripe_get_balance", {})
            self.assertEqual(bal["available"][0]["formatted"], "125.00 USD")

    def test_github_linear_slack_notion_mocked_calls(self) -> None:
        with mock.patch.dict(os.environ, {"GITHUB_TOKEN": "ghp_test"}, clear=False), mock.patch.object(
            github_mcp, "http_json_request", return_value={"login": "jeff", "name": "Jeff"}
        ):
            self.assertEqual(github_mcp._call_tool("gh_whoami", {})["login"], "jeff")

        with mock.patch.dict(os.environ, {"LINEAR_API_KEY": "lin_test"}, clear=False), mock.patch.object(
            linear_mcp, "http_json_request", return_value={"data": {"viewer": {"id": "u1", "name": "Jeff"}}}
        ):
            self.assertEqual(linear_mcp._call_tool("linear_whoami", {})["name"], "Jeff")

        with mock.patch.dict(os.environ, {"SLACK_BOT_TOKEN": "xoxb-test"}, clear=False), mock.patch.object(
            slack_mcp, "http_json_request", return_value={"ok": True, "team": "Acme", "user": "modesty"}
        ):
            self.assertEqual(slack_mcp._call_tool("slack_auth_test", {})["team"], "Acme")

        with mock.patch.dict(os.environ, {"NOTION_API_KEY": "ntn_test"}, clear=False), mock.patch.object(
            notion_mcp, "http_json_request", return_value={"id": "b1", "name": "Modesty", "type": "bot", "bot": {"workspace_name": "HQ"}}
        ):
            self.assertEqual(notion_mcp._call_tool("notion_whoami", {})["workspace"], "HQ")

    def test_gitlab_mocked_calls(self) -> None:
        with mock.patch.dict(os.environ, {"GITLAB_TOKEN": "glpat_test"}, clear=False), mock.patch.object(
            gitlab_mcp,
            "http_json_request",
            return_value={"id": 42, "username": "jeff", "name": "Jeff", "email": "j@example.com", "web_url": "https://gitlab.com/jeff", "state": "active"},
        ):
            self.assertEqual(gitlab_mcp._call_tool("gl_whoami", {})["username"], "jeff")

        # group/project paths must be URL-encoded (%2F), not split into segments.
        seen: list[str] = []

        def _capture(method: str, url: str, **_kw: object) -> dict:
            seen.append(url)
            return {"id": 7, "name": "Proj", "name_with_namespace": "group/Proj", "path_with_namespace": "group/proj", "visibility": "private", "default_branch": "main", "web_url": "https://gitlab.com/group/proj"}

        with mock.patch.dict(os.environ, {"GITLAB_TOKEN": "glpat_test"}, clear=False), mock.patch.object(
            gitlab_mcp, "http_json_request", side_effect=_capture
        ):
            proj = gitlab_mcp._call_tool("gl_get_project", {"project": "group/proj"})
            self.assertEqual(proj["id"], 7)
            self.assertIn("group%2Fproj", seen[0])

        with mock.patch.dict(os.environ, {"GITLAB_TOKEN": "glpat_test"}, clear=False), mock.patch.object(
            gitlab_mcp,
            "http_json_request",
            return_value={"iid": 3, "web_url": "https://gitlab.com/group/proj/-/issues/3", "state": "opened"},
        ):
            created = gitlab_mcp._call_tool("gl_create_issue", {"project": "12345", "title": "Bug", "labels": ["bug", "urgent"]})
            self.assertEqual(created["iid"], 3)

    def test_expedia_mocked_calls(self) -> None:
        with mock.patch.dict(os.environ, {"EXPEDIA_API_KEY": "exp_test"}, clear=False), mock.patch.object(
            expedia_mcp,
            "http_json_request",
            return_value={"id": "u1", "name": "Jeff", "email": "j@example.com"},
        ):
            self.assertEqual(expedia_mcp._call_tool("expedia_whoami", {})["name"], "Jeff")

        with mock.patch.dict(os.environ, {"EXPEDIA_API_KEY": "exp_test"}, clear=False), mock.patch.object(
            expedia_mcp,
            "http_json_request",
            return_value={"id": "b1", "confirmation": "CONF-123"},
        ):
            created = expedia_mcp._call_tool(
                "expedia_create_booking",
                {
                    "offer_id": "offer-1",
                    "property_id": "prop-1",
                    "check_in": "2026-12-24",
                    "check_out": "2026-12-26",
                    "contact_name": "Jeff Watts",
                },
            )
            self.assertEqual(created["confirmation"], "CONF-123")

    def test_second_wave_connectors_mocked_calls(self) -> None:
        with mock.patch.dict(os.environ, {"FIGMA_TOKEN": "figd_test"}, clear=False), mock.patch.object(
            figma_mcp, "http_json_request", return_value={"id": "f1", "handle": "jeff", "email": "j@example.com"}
        ):
            self.assertEqual(figma_mcp._call_tool("figma_whoami", {})["handle"], "jeff")

        with mock.patch.dict(
            os.environ,
            {"JIRA_BASE_URL": "https://acme.atlassian.net", "JIRA_EMAIL": "j@example.com", "JIRA_API_TOKEN": "jt"},
            clear=False,
        ), mock.patch.object(
            jira_mcp, "http_json_request", return_value={"accountId": "a1", "displayName": "Jeff", "active": True}
        ):
            self.assertEqual(jira_mcp._call_tool("jira_whoami", {})["displayName"], "Jeff")

        with mock.patch.dict(os.environ, {"SENTRY_AUTH_TOKEN": "sntrys_test"}, clear=False), mock.patch.object(
            sentry_mcp, "http_json_request", return_value=[{"id": "1", "slug": "acme", "name": "Acme"}]
        ):
            orgs = sentry_mcp._call_tool("sentry_whoami", {})
            self.assertEqual(orgs[0]["slug"], "acme")

        with mock.patch.dict(os.environ, {"AIRTABLE_TOKEN": "pat_test"}, clear=False), mock.patch.object(
            airtable_mcp, "http_json_request", return_value={"id": "usr1", "email": "j@example.com"}
        ):
            self.assertEqual(airtable_mcp._call_tool("airtable_whoami", {})["id"], "usr1")

        with mock.patch.dict(os.environ, {"HUBSPOT_TOKEN": "pat-na1-secret-value"}, clear=False), mock.patch.object(
            hubspot_mcp, "http_json_request", return_value={"portalId": 12345}
        ):
            hs = hubspot_mcp._call_tool("hubspot_whoami", {})
            self.assertEqual(hs["portalId"], 12345)
            self.assertNotIn("token_prefix", hs)

        with mock.patch.dict(
            os.environ,
            {"SALESFORCE_INSTANCE_URL": "https://acme.my.salesforce.com", "SALESFORCE_ACCESS_TOKEN": "sf_tok"},
            clear=False,
        ), mock.patch.object(
            salesforce_mcp, "http_json_request", return_value={"name": "User", "label": "User"}
        ):
            self.assertEqual(salesforce_mcp._call_tool("salesforce_whoami", {})["name"], "User")

        with mock.patch.dict(
            os.environ,
            {"SHOPIFY_STORE": "acme.myshopify.com", "SHOPIFY_ACCESS_TOKEN": "shpat_test"},
            clear=False,
        ), mock.patch.object(
            shopify_mcp, "http_json_request", return_value={"shop": {"id": 9, "name": "Acme Shop"}}
        ):
            self.assertEqual(shopify_mcp._call_tool("shopify_whoami", {})["name"], "Acme Shop")

        with mock.patch.dict(os.environ, {"GOOGLE_ACCESS_TOKEN": "ya29_test"}, clear=False), mock.patch.object(
            google_calendar_mcp, "http_json_request", return_value={"id": "primary", "summary": "Jeff"}
        ):
            self.assertEqual(google_calendar_mcp._call_tool("google_calendar_whoami", {})["summary"], "Jeff")

        with mock.patch.dict(os.environ, {"GOOGLE_ACCESS_TOKEN": "ya29_test"}, clear=False), mock.patch.object(
            google_drive_mcp,
            "http_json_request",
            return_value={"user": {"displayName": "Jeff", "emailAddress": "j@example.com"}},
        ):
            self.assertEqual(google_drive_mcp._call_tool("google_drive_whoami", {})["displayName"], "Jeff")

        with mock.patch.dict(os.environ, {"DROPBOX_ACCESS_TOKEN": "sl_test"}, clear=False), mock.patch.object(
            dropbox_mcp,
            "http_json_request",
            return_value={"account_id": "dbid:1", "name": {"display_name": "Jeff"}, "email": "j@example.com"},
        ):
            self.assertEqual(dropbox_mcp._call_tool("dropbox_whoami", {})["name"], "Jeff")

        caldav_env = {
            "CALDAV_URL": "https://caldav.example.test/dav/calendars/user/home",
            "CALDAV_USERNAME": "alice@example.test",
            "CALDAV_PASSWORD": "app-password-test",
        }
        with mock.patch.dict(os.environ, caldav_env, clear=False), mock.patch.object(
            caldav_mcp, "_dav_request", return_value=(207, "<d:multistatus xmlns:d='DAV:'/>")
        ):
            res = caldav_mcp._call_tool("calendar_check_connection", {})
            self.assertTrue(res["ok"])
            self.assertEqual(res["status"], 207)

        ics_sample = (
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:evt-1\r\nSUMMARY:Pro Kickoff\r\n"
            "DTSTART:20261223T150000Z\r\nDTEND:20261223T160000Z\r\nEND:VEVENT\r\nEND:VCALENDAR"
        )
        events = caldav_mcp._parse_ics_events(ics_sample)
        self.assertEqual(len(events), 1)
        self.assertEqual(events[0]["summary"], "Pro Kickoff")

    def test_live_stdio_mcp_handshake_all_connectors(self) -> None:
        rpc_input = (
            json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
            + "\n"
            + json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"})
            + "\n"
            + json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
            + "\n"
        )
        for fname, _ in ALL_CONNECTORS:
            script = CONNECTORS_DIR / fname
            proc = subprocess.run(
                [sys.executable, str(script)],
                input=rpc_input,
                text=True,
                capture_output=True,
                timeout=10,
                check=True,
            )
            lines = [json.loads(ln) for ln in proc.stdout.strip().splitlines() if ln.strip()]
            self.assertEqual(len(lines), 2, f"{fname} expected 2 RPC responses")
            self.assertEqual(lines[0]["id"], 1)
            self.assertIn("serverInfo", lines[0]["result"])
            self.assertEqual(lines[1]["id"], 2)
            tools = lines[1]["result"]["tools"]
            self.assertGreaterEqual(len(tools), 5, f"{fname} tools/list empty")


if __name__ == "__main__":
    unittest.main()
