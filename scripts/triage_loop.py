#!/usr/bin/env python3
"""Minimal high-trust triage to evidence feedback loop for Modesty RSI turns.

This tool is read-only against rsi.db. It never mutates the database, never
restarts services, and only writes evidence packets into an explicit output
directory. All three subcommands use Python 3 standard library only:

  ingest
    Read recent turns from rsi.db with a read-only SQLite URI, cluster
    recurring anomaly tags, and map each cluster to a recommended
    reproduction command and Inverted Pyramid target level.

  packet
    Run a reproduction command in a subprocess and capture exit code,
    bounded stdout and stderr, git HEAD SHA, and timestamp into
    evidence.json and PR_EVIDENCE.md.

  check-recurrence
    Check whether an anomaly tag recurred after a given ISO date. Exits 0
    when there are zero recurrences and exits 1 listing matching turn IDs
    when the bug recurred.

  digest
    Read proposal JSON files read-only and print a Morning Desk digest:
    actionable human orders, deduplicated error clusters, and a count of
    stale or already-applied records.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import re
import sqlite3
import subprocess
import sys
import urllib.parse
from collections import Counter, defaultdict
from pathlib import Path

# Inverted Pyramid target levels. Lower level means a tighter, faster test.
INVERTED_PYRAMID_LEVELS = {
    "L1": "Unit contract",
    "L2": "Component property",
    "L3": "Integration or model probe",
    "L4": "System reproduction",
}

# Each anomaly tag maps to a concrete reproduction command and a target level.
# Commands are intentionally offline friendly and inspectable.
TAG_PLAYBOOK = {
    "tir_bypass_burst": {
        "level": "L2",
        "repro_cmd": "cargo test --offline -p modesty-core tir_",
        "rationale": "TIR routing bypass burst in the North harness turn loop.",
    },
    "tir_error_retry": {
        "level": "L2",
        "repro_cmd": "cargo test --offline -p modesty-core tir_contract_tests",
        "rationale": "Repeated failed native TIR hops followed by retries.",
    },
    "low_decode_tps": {
        "level": "L3",
        "repro_cmd": "cargo test --offline -p modesty-rsi low_decode_tps",
        "rationale": "Decode throughput fell below the per-model floor.",
    },
    "kv_rollback_spike": {
        "level": "L2",
        "repro_cmd": "cargo test --offline -p modesty-rsi kv_rollback",
        "rationale": "Repeated KV cache rollbacks reclaimed context mid-turn.",
    },
    "user_corrected": {
        "level": "L4",
        "repro_cmd": "python3 scripts/verify_desktop.py --section turns",
        "rationale": "User corrected the prior turn; reproduce the exact prompt path.",
    },
    "turn_failed": {
        "level": "L4",
        "repro_cmd": "python3 scripts/verify_desktop.py --section turns",
        "rationale": "Turn ended without a usable response.",
    },
    "feedback_bad": {
        "level": "L4",
        "repro_cmd": "python3 scripts/verify_desktop.py --section feedback",
        "rationale": "Explicit negative feedback recorded for the turn.",
    },
}

DEFAULT_TAG_ENTRY = {
    "level": "L1",
    "repro_cmd": "cargo test --offline -p modesty-rsi anomaly_tags",
    "rationale": "Unmapped anomaly tag; start with the smallest unit probe.",
}

# Inverted Pyramid targets for auto-generated proposal layers.
DIGEST_LAYER_TARGETS = {
    "tir_kernel": ("L2", "cargo test --offline -p modesty-core tir_"),
    "tool_policy": ("L1", "cargo test --offline -p modesty-policy tool_policy"),
    "modesty_harness": ("L2", "cargo test --offline -p modesty-core harness_"),
    "kv_memory": ("L2", "cargo test --offline -p modesty-rsi kv_rollback"),
}
DIGEST_DEFAULT_TARGET = ("L1", "cargo test --offline -p modesty-rsi anomaly_tags")


def normalize_error_class(raw: str) -> str:
    """Normalize a proposal failure reason into a stable error class.

    Strips file paths, UUIDs, timestamps, quoted arguments, inline tool-call
    arguments, line numbers, and bare numbers so duplicate proposals collapse.
    """
    text = str(raw or "").lower()
    text = re.sub(
        r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
        "<uuid>",
        text,
    )
    text = re.sub(
        r"\b\d{4}-\d{2}-\d{2}(?:[t ]\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?z?)?\b",
        "<ts>",
        text,
    )
    text = re.sub(r"\b\d{1,2}:\d{2}(?::\d{2})?\b", "<ts>", text)
    text = re.sub(
        r"(?:~|/(?:home|users|tmp|var|etc|opt|srv|mnt|root))[^\s'\"()]*",
        "<path>",
        text,
    )
    text = re.sub(r"\b[a-z]:\\[^\s'\"]+", "<path>", text)
    text = re.sub(r"'[^']*'", "<arg>", text)
    text = re.sub(r'"[^"]*"', "<arg>", text)
    text = re.sub(r"\b([a-z_][a-z0-9_]*)\([^)]*\)", r"\1(<args>)", text)
    text = re.sub(r"\bline\s+\d+\b", "line <n>", text)
    text = re.sub(r"(?<=:)\d+\b", "<n>", text)
    text = re.sub(r"(?<![a-z_])\d+", "<n>", text)
    text = re.sub(r"\s+", " ", text).strip()
    return text[:160]


def _proposal_epoch(data: dict, path: Path) -> float | None:
    raw = data.get("last_seen_ts")
    if isinstance(raw, (int, float)):
        return float(raw)
    for key in ("last_seen_at", "updated_at", "created_at", "applied_at"):
        parsed = parse_iso_utc(str(data.get(key) or ""))
        if parsed is not None:
            return parsed.timestamp()
    try:
        return path.stat().st_mtime
    except OSError:
        return None


def collect_proposals_digest(proposals_dir: Path, top: int, stale_days: int) -> dict:
    """Read proposal JSON files read-only and build the Morning Desk digest."""
    now = dt.datetime.now(dt.timezone.utc)
    now_epoch = now.timestamp()
    cutoff_epoch = now_epoch - stale_days * 86400.0

    json_files = sorted(
        p for p in proposals_dir.glob("*.json") if p.is_file()
    ) if proposals_dir.is_dir() else []

    human: list[dict] = []
    clusters: dict[tuple[str, str], dict] = {}
    resolved: dict[str, dict] = {}
    invalid = 0

    for path in json_files:
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            invalid += 1
            continue
        if not isinstance(data, dict):
            invalid += 1
            continue

        name = path.name
        status = str(data.get("status") or "pending").strip().lower()
        layer = str(data.get("layer") or "").strip().lower()
        suggested_layer = str(data.get("suggested_layer") or "").strip()
        is_verified = name.startswith("verified_")
        is_auto = (
            not is_verified
            and (
                name.startswith("prop_")
                or (bool(data.get("source_signals")) and bool(suggested_layer))
            )
        )
        is_human = (not is_auto and not is_verified) or name.startswith("rsi-order-") or layer == "orders_refinement"
        epoch = _proposal_epoch(data, path)

        if epoch is not None and epoch < cutoff_epoch and name not in resolved:
            resolved[name] = {
                "file": name,
                "reason": "stale",
                "status": status,
                "age_days": round((now_epoch - epoch) / 86400.0, 1),
            }

        if status == "applied":
            resolved[name] = {
                "file": name,
                "reason": "applied",
                "status": status,
                "age_days": round((now_epoch - epoch) / 86400.0, 1) if epoch is not None else None,
            }
            continue

        if is_human:
            if status in ("dismissed", "archived"):
                continue
            human.append(
                {
                    "id": str(data.get("id") or path.stem),
                    "title": str(data.get("title") or "Untitled proposal"),
                    "layer": layer or "orders_refinement",
                    "status": status,
                    "signal_count": int(data.get("signal_count") or 1),
                    "created_at": str(data.get("created_at") or ""),
                    "suggested_order_line": str(data.get("suggested_order_line") or ""),
                    "summary": str(data.get("summary") or ""),
                }
            )
            continue

        if not is_auto:
            # Unknown JSON record that is neither human-facing nor auto error.
            continue
        if status in ("dismissed", "archived"):
            continue

        title = str(data.get("title") or "Untitled proposal")
        raw_reason = str(data.get("root_cause") or "")
        if not raw_reason:
            sample = data.get("sample_trace")
            if isinstance(sample, dict):
                raw_reason = str(
                    sample.get("output_preview")
                    or sample.get("summary")
                    or sample.get("detail")
                    or ""
                )
        err_class = str(data.get("signature") or "") or normalize_error_class(raw_reason or title)
        key = (title, err_class)
        bucket = clusters.get(key)
        signals = int(data.get("signal_count") or 1)
        prop_id = str(data.get("id") or path.stem)
        if bucket is None:
            bucket = clusters[key] = {
                "title": title,
                "error_class": err_class,
                "signal_count": 0,
                "duplicate_file_count": 0,
                "newest_epoch": None,
                "proposal_ids": [],
                "suggested_layer": suggested_layer or "unknown",
            }
        bucket["signal_count"] += signals
        bucket["duplicate_file_count"] += 1
        bucket["proposal_ids"].append(prop_id)
        if epoch is not None and (
            bucket["newest_epoch"] is None or epoch > bucket["newest_epoch"]
        ):
            bucket["newest_epoch"] = epoch
        if suggested_layer and bucket["suggested_layer"] == "unknown":
            bucket["suggested_layer"] = suggested_layer

    human.sort(
        key=lambda item: (
            item["layer"] != "orders_refinement",
            item["title"],
            item["id"],
        )
    )

    cluster_list: list[dict] = []
    for bucket in clusters.values():
        level, repro_cmd = DIGEST_LAYER_TARGETS.get(
            bucket["suggested_layer"], DIGEST_DEFAULT_TARGET
        )
        newest_epoch = bucket["newest_epoch"]
        newest_ts = (
            format_iso_utc(dt.datetime.fromtimestamp(newest_epoch, tz=dt.timezone.utc))
            if newest_epoch is not None
            else ""
        )
        cluster_list.append(
            {
                "title": bucket["title"],
                "error_class": bucket["error_class"],
                "signal_count": bucket["signal_count"],
                "duplicate_file_count": bucket["duplicate_file_count"],
                "newest_ts": newest_ts,
                "proposal_ids": sorted(bucket["proposal_ids"]),
                "suggested_layer": bucket["suggested_layer"],
                "target": {
                    "level": level,
                    "level_name": INVERTED_PYRAMID_LEVELS.get(level, level),
                    "repro_cmd": repro_cmd,
                },
            }
        )
    cluster_list.sort(
        key=lambda c: (-c["signal_count"], c["title"], c["error_class"])
    )
    top_clusters = cluster_list[: max(0, top)]

    resolved_list = sorted(
        resolved.values(),
        key=lambda r: (r["reason"], r["file"]),
    )
    applied_count = sum(1 for r in resolved_list if r["reason"] == "applied")
    stale_count = sum(1 for r in resolved_list if r["reason"] == "stale")

    return {
        "proposals_dir": os.path.abspath(str(proposals_dir)),
        "generated_at": format_iso_utc(now),
        "stale_days": stale_days,
        "top": top,
        "files_scanned": len(json_files),
        "invalid_json_files": invalid,
        "actionable_human_proposals": human,
        "error_clusters": top_clusters,
        "error_cluster_total": len(cluster_list),
        "error_file_count": sum(c["duplicate_file_count"] for c in cluster_list),
        "error_signal_total": sum(c["signal_count"] for c in cluster_list),
        "stale_or_applied": {
            "count": len(resolved_list),
            "stale_count": stale_count,
            "applied_count": applied_count,
            "records": resolved_list,
        },
    }


def cmd_digest(args: argparse.Namespace) -> int:
    proposals_dir = Path(args.proposals_dir)
    digest = collect_proposals_digest(proposals_dir, args.top, args.stale_days)
    if args.json:
        print(json.dumps(digest, indent=2, sort_keys=True))
        return 0

    human = digest["actionable_human_proposals"]
    clusters = digest["error_clusters"]
    stale = digest["stale_or_applied"]

    print(f"Morning Desk digest ({digest['generated_at']})")
    print(f"Proposals dir: {digest['proposals_dir']}")
    print(
        f"Files scanned: {digest['files_scanned']} "
        f"(human/order: {len(human)}, error files: {digest['error_file_count']} "
        f"in {digest['error_cluster_total']} cluster(s), "
        f"stale or applied: {stale['count']})"
    )

    print("")
    print(f"ACTIONABLE HUMAN / ORDER PROPOSALS ({len(human)})")
    if not human:
        print("  none")
    for item in human:
        print(
            f"  - [{item['layer']}] {item['title']} "
            f"(id={item['id']}, status={item['status']}, signals={item['signal_count']})"
        )
        if item["suggested_order_line"]:
            print(f"    suggested order line: {item['suggested_order_line']}")
        elif item["summary"]:
            print(f"    summary: {item['summary'][:200]}")

    print("")
    print(
        f"DEDUPLICATED ERROR CLUSTERS "
        f"(showing {len(clusters)} of {digest['error_cluster_total']}, "
        f"{digest['error_signal_total']} signals across "
        f"{digest['error_file_count']} file(s))"
    )
    if not clusters:
        print("  none")
    for index, cluster in enumerate(clusters, start=1):
        target = cluster["target"]
        print(
            f"  {index}. {cluster['title']} | class: {cluster['error_class']} | "
            f"files: {cluster['duplicate_file_count']} | signals: {cluster['signal_count']} | "
            f"newest: {cluster['newest_ts'] or 'unknown'}"
        )
        print(
            f"     target: {target['level']} {target['level_name']} "
            f"({target['repro_cmd']})"
        )

    print("")
    print(
        f"STALE / ALREADY APPLIED: {stale['count']} "
        f"(applied: {stale['applied_count']}, older than {args.stale_days}d: {stale['stale_count']})"
    )
    for record in stale["records"]:
        age = f", age {record['age_days']}d" if record.get("age_days") is not None else ""
        print(f"  - {record['file']} ({record['reason']}, status={record['status']}{age})")
    return 0


def playbook_entry(tag: str) -> dict:
    """Return the playbook mapping for a tag, falling back to a unit probe."""
    entry = TAG_PLAYBOOK.get(tag)
    if entry is not None:
        return entry
    return DEFAULT_TAG_ENTRY


def parse_iso_utc(raw: str) -> dt.datetime | None:
    """Parse an ISO 8601 timestamp into an aware UTC datetime."""
    if not raw:
        return None
    text = raw.strip()
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        parsed = dt.datetime.fromisoformat(text)
    except ValueError:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=dt.timezone.utc)
    return parsed.astimezone(dt.timezone.utc)


def format_iso_utc(value: dt.datetime) -> str:
    return value.astimezone(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def connect_readonly(rsi_db: str) -> sqlite3.Connection:
    """Open rsi.db read-only through a SQLite URI. Never creates the file."""
    abs_path = os.path.abspath(rsi_db)
    if not os.path.exists(abs_path):
        raise FileNotFoundError(f"rsi db does not exist: {abs_path}")
    quoted = urllib.parse.quote(abs_path, safe="/")
    uri = f"file:{quoted}?mode=ro"
    conn = sqlite3.connect(uri, uri=True, timeout=5.0)
    conn.row_factory = sqlite3.Row
    return conn


def read_turn_rows(conn: sqlite3.Connection, columns: tuple[str, ...]) -> list[sqlite3.Row]:
    """Read turn rows, tolerating older rsi.db schemas with fewer columns."""
    base_columns = ["id", "ts", "model", "anomaly_tags"]
    wanted = list(dict.fromkeys([*base_columns, *columns]))
    while True:
        try:
            query = "SELECT " + ", ".join(wanted) + " FROM turns ORDER BY ts"
            return list(conn.execute(query).fetchall())
        except sqlite3.OperationalError:
            # Drop optional columns one at a time until the query fits the schema.
            optional = [c for c in wanted if c not in base_columns]
            if not optional:
                raise
            wanted.remove(optional[-1])


def parse_anomaly_tags(raw: str | None) -> list[str]:
    """Parse the JSON anomaly_tags column, falling back to comma splitting."""
    if not raw:
        return []
    try:
        value = json.loads(raw)
    except (TypeError, ValueError):
        return [part.strip() for part in str(raw).split(",") if part.strip()]
    if isinstance(value, list):
        return [str(item) for item in value if str(item).strip()]
    if isinstance(value, str) and value.strip():
        return [value.strip()]
    return []


def cluster_recent_turns(rows: list[sqlite3.Row], days: int) -> dict[str, dict]:
    """Cluster anomaly tags over turns newer than the day cutoff."""
    now = dt.datetime.now(dt.timezone.utc)
    cutoff = now - dt.timedelta(days=days)
    clusters: dict[str, dict] = defaultdict(
        lambda: {"turn_ids": [], "models": Counter(), "timestamps": []}
    )
    for row in rows:
        ts = parse_iso_utc(row["ts"])
        if ts is None or ts < cutoff:
            continue
        for tag in parse_anomaly_tags(row["anomaly_tags"]):
            bucket = clusters[tag]
            bucket["turn_ids"].append(str(row["id"]))
            bucket["models"][str(row["model"] or "")] += 1
            bucket["timestamps"].append(format_iso_utc(ts))

    result: dict[str, dict] = {}
    for tag, bucket in clusters.items():
        entry = playbook_entry(tag)
        result[tag] = {
            "tag": tag,
            "count": len(bucket["turn_ids"]),
            "turn_ids": bucket["turn_ids"],
            "models": dict(bucket["models"]),
            "first_seen": min(bucket["timestamps"]),
            "last_seen": max(bucket["timestamps"]),
            "level": entry["level"],
            "level_name": INVERTED_PYRAMID_LEVELS.get(entry["level"], entry["level"]),
            "repro_cmd": entry["repro_cmd"],
            "rationale": entry["rationale"],
        }
    return result


def cmd_ingest(args: argparse.Namespace) -> int:
    conn = connect_readonly(args.rsi_db)
    try:
        rows = read_turn_rows(conn, ("decode_tok_s",))
    finally:
        conn.close()

    clusters = cluster_recent_turns(rows, args.days)
    ordered = sorted(
        clusters.values(), key=lambda c: (-c["count"], c["tag"])
    )
    payload = {
        "rsi_db": os.path.abspath(args.rsi_db),
        "days": args.days,
        "generated_at": format_iso_utc(dt.datetime.now(dt.timezone.utc)),
        "cluster_count": len(ordered),
        "clusters": ordered,
    }
    if args.json:
        print(json.dumps(payload, indent=2, sort_keys=True))
        return 0

    if not ordered:
        print(f"No anomaly tags found in the last {args.days} day(s).")
        return 0
    print(
        f"Anomaly clusters in the last {args.days} day(s) "
        f"({len(ordered)} tag(s)):"
    )
    print("tag\tcount\tlevel\tlevel_name\trepro_cmd\tturn_ids")
    for cluster in ordered:
        print(
            "\t".join(
                [
                    cluster["tag"],
                    str(cluster["count"]),
                    cluster["level"],
                    cluster["level_name"],
                    cluster["repro_cmd"],
                    ",".join(cluster["turn_ids"]),
                ]
            )
        )
    return 0


def bound_text(text: str, max_bytes: int) -> str:
    """Truncate text to at most max_bytes of UTF-8 without breaking characters."""
    if max_bytes <= 0:
        return ""
    raw = text.encode("utf-8", "replace")
    if len(raw) <= max_bytes:
        return text
    head = raw[:max_bytes].decode("utf-8", "ignore")
    omitted = len(raw) - max_bytes
    return f"{head}\n...[truncated {omitted} bytes]"


def git_head_sha(cwd: str) -> str:
    """Return the current git HEAD SHA, or unknown when unavailable."""
    try:
        out = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=cwd,
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return "unknown"
    sha = out.stdout.strip()
    return sha if out.returncode == 0 and sha else "unknown"


def cmd_packet(args: argparse.Namespace) -> int:
    cwd = os.path.abspath(args.cwd or os.getcwd())
    out_dir = os.path.abspath(args.out)
    os.makedirs(out_dir, exist_ok=True)

    started = dt.datetime.now(dt.timezone.utc)
    timed_out = False
    stdout = ""
    stderr = ""
    exit_code = -1
    try:
        completed = subprocess.run(
            args.repro_cmd,
            shell=True,
            cwd=cwd,
            capture_output=True,
            text=True,
            timeout=args.timeout,
            check=False,
        )
        exit_code = completed.returncode
        stdout = completed.stdout or ""
        stderr = completed.stderr or ""
    except subprocess.TimeoutExpired as exc:
        timed_out = True
        exit_code = 124
        stdout = exc.stdout.decode("utf-8", "replace") if isinstance(exc.stdout, bytes) else (exc.stdout or "")
        stderr = exc.stderr.decode("utf-8", "replace") if isinstance(exc.stderr, bytes) else (exc.stderr or "")
        stderr += f"\n[timeout after {args.timeout}s]"
    finished = dt.datetime.now(dt.timezone.utc)
    duration_ms = int((finished - started).total_seconds() * 1000)

    bounded_stdout = bound_text(stdout, args.max_output)
    bounded_stderr = bound_text(stderr, args.max_output)
    timestamp = format_iso_utc(finished)
    head_sha = git_head_sha(cwd)
    evidence = {
        "title": args.title,
        "repro_cmd": args.repro_cmd,
        "cwd": cwd,
        "exit_code": exit_code,
        "passed": exit_code == 0 and not timed_out,
        "timed_out": timed_out,
        "timestamp": timestamp,
        "duration_ms": duration_ms,
        "git_head_sha": head_sha,
        "max_output_bytes": args.max_output,
        "stdout": bounded_stdout,
        "stderr": bounded_stderr,
    }

    evidence_path = os.path.join(out_dir, "evidence.json")
    with open(evidence_path, "w", encoding="utf-8") as handle:
        json.dump(evidence, handle, indent=2, sort_keys=True)
        handle.write("\n")

    result_label = "PASS" if evidence["passed"] else "FAIL"
    lines = [
        f"# Evidence Packet: {args.title}",
        "",
        "| Field | Value |",
        "| --- | --- |",
        f"| Result | {result_label} |",
        f"| Exit code | `{exit_code}` |",
        f"| Timestamp (UTC) | `{timestamp}` |",
        f"| Git HEAD | `{head_sha}` |",
        f"| Duration (ms) | `{duration_ms}` |",
        f"| Working directory | `{cwd}` |",
        "",
        "## Reproduction command",
        "",
        "```sh",
        args.repro_cmd,
        "```",
        "",
        "## Stdout (bounded to {} bytes)".format(args.max_output),
        "",
        "```text",
        bounded_stdout.rstrip("\n"),
        "```",
        "",
        "## Stderr (bounded to {} bytes)".format(args.max_output),
        "",
        "```text",
        bounded_stderr.rstrip("\n"),
        "```",
        "",
        "## Inverted Pyramid target",
        "",
        "Map this packet to the smallest target level that reproduces the "
        "failure consistently, then add a regression test at or below that level.",
        "",
    ]
    prism_path = os.path.join(out_dir, "PR_EVIDENCE.md")
    with open(prism_path, "w", encoding="utf-8") as handle:
        handle.write("\n".join(lines))

    print(evidence_path)
    print(prism_path)
    return 0


def find_recurrences(rows: list[sqlite3.Row], tag: str, since: dt.datetime) -> list[dict]:
    """Return matching turn IDs and timestamps for a tag at or after since."""
    matches = []
    for row in rows:
        ts = parse_iso_utc(row["ts"])
        if ts is None or ts < since:
            continue
        if tag in parse_anomaly_tags(row["anomaly_tags"]):
            matches.append({"id": str(row["id"]), "ts": format_iso_utc(ts)})
    return matches


def cmd_check_recurrence(args: argparse.Namespace) -> int:
    since = parse_iso_utc(args.since)
    if since is None:
        print(f"error: invalid --since ISO date: {args.since}", file=sys.stderr)
        return 2

    conn = connect_readonly(args.rsi_db)
    try:
        rows = read_turn_rows(conn, ())
    finally:
        conn.close()

    matches = find_recurrences(rows, args.tag, since)
    if not matches:
        print(
            f"PASS: tag '{args.tag}' has 0 recurrences since {format_iso_utc(since)}."
        )
        return 0

    print(
        f"FAIL: tag '{args.tag}' recurred {len(matches)} time(s) since "
        f"{format_iso_utc(since)}."
    )
    for match in matches:
        print(f"  turn={match['id']} ts={match['ts']}")
    return 1


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Read-only RSI triage to evidence feedback loop."
    )
    sub = parser.add_subparsers(dest="command", required=True)

    ingest = sub.add_parser("ingest", help="Cluster recent anomaly tags from rsi.db.")
    ingest.add_argument("--rsi-db", required=True, help="Path to rsi.db.")
    ingest.add_argument("--days", type=int, default=7, help="Lookback window in days.")
    ingest.add_argument("--json", action="store_true", help="Emit JSON output.")
    ingest.set_defaults(func=cmd_ingest)

    packet = sub.add_parser(
        "packet", help="Run a reproduction command and write an evidence packet."
    )
    packet.add_argument("--title", required=True, help="Short packet title.")
    packet.add_argument("--repro-cmd", required=True, help="Command to reproduce.")
    packet.add_argument("--out", required=True, help="Output directory.")
    packet.add_argument("--cwd", default=None, help="Working directory for the command.")
    packet.add_argument(
        "--max-output",
        type=int,
        default=16384,
        help="Maximum captured bytes for stdout and stderr each.",
    )
    packet.add_argument(
        "--timeout", type=int, default=120, help="Command timeout in seconds."
    )
    packet.set_defaults(func=cmd_packet)

    check = sub.add_parser(
        "check-recurrence", help="Check whether an anomaly tag recurred after a date."
    )
    check.add_argument("--rsi-db", required=True, help="Path to rsi.db.")
    check.add_argument("--tag", required=True, help="Anomaly tag to check.")
    check.add_argument(
        "--since", required=True, help="ISO date or timestamp lower bound."
    )
    check.set_defaults(func=cmd_check_recurrence)

    digest = sub.add_parser(
        "digest", help="Print a read-only Morning Desk digest of proposal JSON files."
    )
    digest.add_argument(
        "--proposals-dir", required=True, help="Directory holding proposal JSON files."
    )
    digest.add_argument(
        "--top", type=int, default=5, help="Maximum error clusters to show (default 5)."
    )
    digest.add_argument(
        "--stale-days",
        type=int,
        default=7,
        help="Age threshold in days for stale proposals (default 7).",
    )
    digest.add_argument("--json", action="store_true", help="Emit JSON output.")
    digest.set_defaults(func=cmd_digest)
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except FileNotFoundError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    except sqlite3.Error as exc:
        print(f"error: sqlite: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
