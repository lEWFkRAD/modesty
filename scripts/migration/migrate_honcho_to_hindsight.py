#!/usr/bin/env python3
"""Migrate Honcho (WINHOST :8010) peer cards and conclusions into Hindsight (Onyx :9177).

Zero external dependencies (Python stdlib only). Defaults to --dry-run so nothing
is written until inspected. Uses deterministic SHA-256 `document_id` keys so
re-running is idempotent.

Examples:
  python3 migrate_honcho_to_hindsight.py --dry-run
  python3 migrate_honcho_to_hindsight.py --apply --workspace contoso
  python3 migrate_honcho_to_hindsight.py --from-json honcho-export.json --apply
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from typing import Any

DEFAULT_HONCHO_URL = "http://winhost.tail0a1b2c.ts.net:8010"
DEFAULT_HINDSIGHT_URL = "http://127.0.0.1:9177"
DEFAULT_SHARED_BANK = "firm-shared"

# Conservative secret scrubbers so raw tokens never land in Hindsight.
_SECRET_PATTERNS = [
    re.compile(r"(?i)(bearer\s+)[A-Za-z0-9._\-]{16,}"),
    re.compile(r"(?i)(sk-[A-Za-z0-9]{20,})"),
    re.compile(r"(?i)(ghp_[A-Za-z0-9]{20,})"),
    re.compile(r"(?i)((?:api[_-]?key|token|password|secret)\s*[:=]\s*['\"]?)([^\s'\"]{12,})"),
]

# Known firm staff peer slugs routed to their private desk banks.
DEFAULT_STAFF_BANK_MAP: dict[str, str] = {
    "robin": "staff-robin-work",
    "robin-work": "staff-robin-work",
    "cameron": "staff-cameron",
    "casey": "staff-casey_pc",
    "casey-pc": "staff-casey_pc",
    "casey_pc": "staff-casey_pc",
    "reception": "staff-reception",
    "jeff": "staff-jeff",
    "userb": "staff-jeff",
    "jeff-pc": "staff-jeff",
    "jordan": "staff-desktop-a1b2c3d",
    "station": "staff-station",
    "accounting": "accounting",
    "winhost": "winhost-hub",
    "infra-guardian": "winhost-ops",
}


def scrub_secrets(text: str) -> str:
    out = text
    out = _SECRET_PATTERNS[0].sub(r"\1[REDACTED]", out)
    out = _SECRET_PATTERNS[1].sub("[REDACTED_KEY]", out)
    out = _SECRET_PATTERNS[2].sub("[REDACTED_TOKEN]", out)
    out = _SECRET_PATTERNS[3].sub(r"\1[REDACTED]", out)
    return out


def route_bank(peer_id: str, bank_map: dict[str, str], shared_bank: str) -> str:
    slug = re.sub(r"[^a-z0-9_-]", "-", peer_id.strip().lower()).strip("-")
    if slug in bank_map:
        return bank_map[slug]
    for prefix, target in bank_map.items():
        if slug.startswith(prefix + "-") or slug.startswith(prefix + "_"):
            return target
    return shared_bank


def make_document_id(workspace: str, peer_id: str, kind: str, content: str) -> str:
    digest = hashlib.sha256(f"{workspace}\0{peer_id}\0{kind}\0{content}".encode("utf-8")).hexdigest()[:16]
    safe_peer = re.sub(r"[^a-z0-9_-]", "-", peer_id.lower())[:24] or "peer"
    return f"honcho-{safe_peer}-{kind}-{digest}"


def http_json(
    url: str,
    method: str = "GET",
    payload: Any | None = None,
    token: str = "",
    timeout: float = 15.0,
) -> Any:
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    req = urllib.request.Request(url, data=data, method=method)
    req.add_header("Accept", "application/json")
    if data is not None:
        req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        raw = resp.read().decode("utf-8", "replace")
        return json.loads(raw) if raw.strip() else {}


def _extract_list(resp: Any, keys: tuple[str, ...] = ("items", "data", "results")) -> list[Any]:
    if isinstance(resp, list):
        return resp
    if isinstance(resp, dict):
        for k in keys:
            val = resp.get(k)
            if isinstance(val, list):
                return val
    return []


def fetch_honcho_records(
    honcho_url: str,
    token: str = "",
    workspaces_filter: list[str] | None = None,
    timeout: float = 15.0,
) -> list[dict[str, str]]:
    """Fetch peer cards and conclusions from a Honcho v3 (or v2 fallback) server."""
    base = honcho_url.rstrip("/")
    records: list[dict[str, str]] = []

    if workspaces_filter:
        workspaces = workspaces_filter
    else:
        workspaces = []
        for path in ("/v3/workspaces", "/v2/workspaces"):
            try:
                raw = http_json(base + path, token=token, timeout=timeout)
                for item in _extract_list(raw, ("items", "workspaces", "data")):
                    wid = item.get("id") if isinstance(item, dict) else str(item)
                    if wid:
                        workspaces.append(str(wid))
                if workspaces:
                    break
            except (urllib.error.URLError, OSError, ValueError):
                continue

    for ws in workspaces:
        ws_q = urllib.parse.quote(ws, safe="")
        peers: list[str] = []
        for path in (f"/v3/workspaces/{ws_q}/peers", f"/v2/workspaces/{ws_q}/peers"):
            try:
                raw = http_json(base + path, token=token, timeout=timeout)
                for item in _extract_list(raw, ("items", "peers", "data")):
                    pid = item.get("id") if isinstance(item, dict) else str(item)
                    if pid:
                        peers.append(str(pid))
                if peers:
                    break
            except (urllib.error.URLError, OSError, ValueError):
                continue

        for peer in peers:
            peer_q = urllib.parse.quote(peer, safe="")
            # 1. Peer card bullets
            for card_path in (
                f"/v3/workspaces/{ws_q}/peers/{peer_q}/card",
                f"/v2/workspaces/{ws_q}/peers/{peer_q}/card",
            ):
                try:
                    card = http_json(base + card_path, token=token, timeout=timeout)
                    entries = card.get("peer_card") if isinstance(card, dict) else card
                    if isinstance(entries, list):
                        for line in entries:
                            txt = str(line).strip()
                            if txt:
                                records.append({"workspace": ws, "peer": peer, "kind": "card", "content": txt})
                        break
                except (urllib.error.URLError, OSError, ValueError):
                    continue

            # 2. Peer conclusions
            for conc_path in (
                f"/v3/workspaces/{ws_q}/peers/{peer_q}/conclusions?size=500",
                f"/v2/workspaces/{ws_q}/peers/{peer_q}/conclusions?size=500",
            ):
                try:
                    raw = http_json(base + conc_path, token=token, timeout=timeout)
                    items = _extract_list(raw, ("items", "conclusions", "data"))
                    for c in items:
                        txt = str(c.get("content", "") if isinstance(c, dict) else c).strip()
                        if txt:
                            records.append({"workspace": ws, "peer": peer, "kind": "conclusion", "content": txt})
                    if items:
                        break
                except (urllib.error.URLError, OSError, ValueError):
                    continue

    return records


def load_records_from_json(path: str) -> list[dict[str, str]]:
    with open(path, encoding="utf-8") as fh:
        data = json.load(fh)
    raw_items = data.get("records", data) if isinstance(data, dict) else data
    out: list[dict[str, str]] = []
    for item in raw_items:
        if not isinstance(item, dict):
            continue
        content = str(item.get("content") or "").strip()
        if not content:
            continue
        out.append({
            "workspace": str(item.get("workspace") or "default"),
            "peer": str(item.get("peer") or "firm"),
            "kind": str(item.get("kind") or "conclusion"),
            "content": content,
        })
    return out


def build_hindsight_batches(
    records: list[dict[str, str]],
    bank_map: dict[str, str],
    shared_bank: str,
) -> dict[str, list[dict[str, Any]]]:
    by_bank: dict[str, list[dict[str, Any]]] = {}
    seen_ids: set[str] = set()
    now_iso = datetime.now(timezone.utc).replace(microsecond=0).isoformat()

    for rec in records:
        clean = scrub_secrets(rec["content"].strip())
        if not clean:
            continue
        bank = route_bank(rec["peer"], bank_map, shared_bank)
        doc_id = make_document_id(rec["workspace"], rec["peer"], rec["kind"], clean)
        if doc_id in seen_ids:
            continue
        seen_ids.add(doc_id)
        by_bank.setdefault(bank, []).append({
            "content": f"[Migrated from Honcho {rec['workspace']}/{rec['peer']} ({rec['kind']})] {clean}",
            "document_id": doc_id,
            "context": f"honcho-migration:{rec['workspace']}:{rec['peer']}",
            "timestamp": now_iso,
            "tags": ["honcho-migration", rec["kind"]],
        })
    return by_bank


def push_to_hindsight(
    hindsight_url: str,
    batches: dict[str, list[dict[str, Any]]],
    batch_size: int = 25,
    timeout: float = 20.0,
) -> dict[str, int]:
    base = hindsight_url.rstrip("/")
    retained: dict[str, int] = {}
    for bank, items in batches.items():
        bank_q = urllib.parse.quote(bank, safe="")
        url = f"{base}/v1/default/banks/{bank_q}/memories"
        count = 0
        for i in range(0, len(items), batch_size):
            chunk = items[i : i + batch_size]
            http_json(url, method="POST", payload={"items": chunk}, timeout=timeout)
            count += len(chunk)
        retained[bank] = count
    return retained


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Migrate Honcho peer memories into Hindsight banks.")
    ap.add_argument("--honcho-url", default=os.environ.get("HONCHO_URL", DEFAULT_HONCHO_URL))
    ap.add_argument("--honcho-token", default=os.environ.get("HONCHO_API_KEY", ""))
    ap.add_argument("--hindsight-url", default=os.environ.get("HINDSIGHT_URL", DEFAULT_HINDSIGHT_URL))
    ap.add_argument("--workspace", action="append", dest="workspaces", help="Honcho workspace ID(s) to migrate")
    ap.add_argument("--from-json", help="Read Honcho export records from a local JSON file instead of HTTP")
    ap.add_argument("--shared-bank", default=DEFAULT_SHARED_BANK)
    ap.add_argument("--bank-map", action="append", default=[], help="Override peer=bank mapping (repeatable)")
    ap.add_argument("--apply", action="store_true", help="Actually POST memories to Hindsight (default is dry-run)")
    ap.add_argument("--dry-run", action="store_true", help="Preview counts per target bank without writing (default)")
    args = ap.parse_args(argv)

    bank_map = dict(DEFAULT_STAFF_BANK_MAP)
    for pair in args.bank_map:
        if "=" not in pair:
            ap.error(f"invalid --bank-map '{pair}', expected peer=bank")
        k, v = pair.split("=", 1)
        bank_map[k.strip().lower()] = v.strip()

    if args.from_json:
        records = load_records_from_json(args.from_json)
    else:
        records = fetch_honcho_records(args.honcho_url, token=args.honcho_token, workspaces_filter=args.workspaces)

    batches = build_hindsight_batches(records, bank_map=bank_map, shared_bank=args.shared_bank)
    total = sum(len(v) for v in batches.values())
    summary = {
        "mode": "apply" if args.apply else "dry-run",
        "total_records": total,
        "banks": {b: len(items) for b, items in sorted(batches.items())},
    }

    if args.apply and total > 0:
        summary["retained"] = push_to_hindsight(args.hindsight_url, batches)

    print(json.dumps(summary, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
