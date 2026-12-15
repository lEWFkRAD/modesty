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
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import sqlite3
import subprocess
import sys
import urllib.parse
from collections import Counter, defaultdict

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
