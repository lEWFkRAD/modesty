#!/usr/bin/env python3
"""Pillar 4 — Co-Evolution Router for the Modesty + Basalt + Melange Sovereign Stack.

Deterministically classifies observed runtime anomalies across Modesty RSI traces,
JSONL exports, audit logs, dream-journal entries, and unencrypted Melange timelines
into three non-mutating improvement queues:

  1. Harness / TIR Mechanical Queue -> ~/.modesty/proposals/prop_<hash>.json
  2. Model RLVR Frontier Queue      -> ~/.modesty/rsi_frontier_queue.jsonl
  3. Speculative Drafter Queue      -> ~/.modesty/drafter_queue.json

Safety invariants:
  - ZERO host source mutation and ZERO service restarts.
  - Hard zero-PII barrier: scopes with `no_rsi_export = true` (always including
    `accounting` and `personal`, plus any roots configured in ~/.modesty/scopes.toml)
    and encrypted Melange timelines are strictly excluded from all training queues.
  - Read-only SQLite access (`mode=ro`) to avoid interfering with live Modesty writes.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sqlite3
import statistics
import sys
import tempfile
import time
import tomllib
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Iterable

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import rsi_endpoints  # noqa: E402

HOME = Path.home()
DEFAULT_MODESTY_DIR = HOME / ".modesty"
DEFAULT_SCOPES_TOML = DEFAULT_MODESTY_DIR / "scopes.toml"
DEFAULT_RSI_DB = DEFAULT_MODESTY_DIR / "rsi.db"
DEFAULT_AUDIT_DB = DEFAULT_MODESTY_DIR / "audit.db"
DEFAULT_DREAM_JOURNAL = DEFAULT_MODESTY_DIR / "dream-journal.md"
DEFAULT_MELANGE_DIR = DEFAULT_MODESTY_DIR / "melange"
ROLLBACK_COOLDOWN_DAYS = 14

# Fail-closed baseline PII scopes and sensitive path markers
HARD_NO_EXPORT_SCOPES = frozenset({"accounting", "personal"})
HARD_PII_PATH_MARKERS = (
    "contoso-ledger",
    ".beancount",
    "vault.enc",
    "master.key",
    "/.ssh/",
    "client_tax",
    "tax_return",
)

# Defensive secret scrubbing patterns (never leak tokens/keys into proposals or frontier rows)
SECRET_PATTERNS: list[tuple[re.Pattern[str], str]] = [
    (re.compile(r"sk-[A-Za-z0-9_\-]{16,}"), "[REDACTED_API_KEY]"),
    (re.compile(r"gh[pousr]_[A-Za-z0-9]{20,}"), "[REDACTED_GH_TOKEN]"),
    (re.compile(r"(?i)(bearer\s+)[A-Za-z0-9._\-]{16,}"), r"\1[REDACTED_TOKEN]"),
    (re.compile(r"(?i)((?:api[_-]?key|token|secret|password)\s*[:=]\s*['\"]?)([^\s'\"]{8,})"), r"\1[REDACTED]"),
    (re.compile(r"\b\d{3}-\d{2}-\d{4}\b"), "[REDACTED_SSN]"),
    (re.compile(r"\b\d{2}-\d{7}\b"), "[REDACTED_EIN]"),
]

LOW_DECODE_THRESHOLD_TOK_S = 120.0
QWEN4_LOW_DECODE_THRESHOLD_TOK_S = 80.0
GLIMMER_LOW_DECODE_THRESHOLD_TOK_S = 60.0
MIN_DECODE_TPS_COMPLETION_TOKENS = 100
DRAFTER_AVG_TOK_S_THRESHOLD = 140.0
QWEN4_DRAFTER_AVG_TOK_S_THRESHOLD = 110.0
GLIMMER_DRAFTER_AVG_TOK_S_THRESHOLD = 85.0
DRAFTER_MIN_LOW_TURNS = 5
DRAFTER_LOW_RATIO_THRESHOLD = 0.15
DRAFTER_WINDOW_DAYS = 7
DRAFTER_WINDOW_MAX_TURNS = 200
DRAFTER_EWMA_ALPHA = 0.25


def is_non_tir_or_cloud_model(model: str) -> bool:
    """Mirror modesty-rsi::is_non_tir_model so cloud/non-TIR models never poison local drafter telemetry."""
    lower = (model or "").strip().lower()
    if not lower:
        return False
    if (
        lower.startswith("openrouter/")
        or lower.startswith("nous/")
        or lower.startswith("gemini/")
        or lower in ("slash-command", "dual-motor", "barbatos", "cosd-collab")
    ):
        return True
    if "qwen4" in lower:
        return False
    return any(
        tok in lower
        for tok in (
            "qwen",
            "llama",
            "glm",
            "deepseek",
            "gemma",
            "mistral",
            "claude",
            "gpt-",
            "gemini",
        )
    )


def low_decode_tps_threshold(model: str) -> float:
    lower = (model or "").strip().lower()
    if "glimmer" in lower:
        return GLIMMER_LOW_DECODE_THRESHOLD_TOK_S
    if "qwen4" in lower:
        return QWEN4_LOW_DECODE_THRESHOLD_TOK_S
    return LOW_DECODE_THRESHOLD_TOK_S


def drafter_avg_tok_s_threshold(model: str) -> float:
    lower = (model or "").strip().lower()
    if "glimmer" in lower:
        return GLIMMER_DRAFTER_AVG_TOK_S_THRESHOLD
    if "qwen4" in lower:
        return QWEN4_DRAFTER_AVG_TOK_S_THRESHOLD
    return DRAFTER_AVG_TOK_S_THRESHOLD


def is_actionable_harness_audit_failure(kind: str, decision: str, summary: str, output_preview: str) -> bool:
    """Filter out normal user-workspace command failures & empty web searches from harness proposals."""
    k = (kind or "").strip().lower()
    d = (decision or "").strip().lower()
    out_l = (output_preview or "").lower()
    if d == "denied":
        return True
    if k == "web_search":
        # Empty 0-result searches are normal; keep actual timeouts/crashes/exceptions.
        if "returned no results" in out_l and "timeout" not in out_l and "error:" not in out_l:
            return False
        return True
    if k == "exec_command":
        # User script exit-1 tracebacks are normal coding iteration, not harness bugs.
        harness_markers = (
            "timed out",
            "timeout",
            "bwrap",
            "sandbox",
            "permission denied",
            "panicked",
            "internal error",
            "failed to spawn",
            "broken pipe",
            "denied by",
        )
        return any(m in out_l for m in harness_markers)
    # plugin_tool RPC/schema errors, write_file/apply_verified_diff failures, etc. are actionable.
    return True


def _parse_iso_ts(raw: str | int | float | None) -> float | None:
    if raw is None:
        return None
    if isinstance(raw, (int, float)):
        val = float(raw)
        return val if val > 0 else None
    if not isinstance(raw, str):
        return None
    s = raw.strip()
    if not s:
        return None
    try:
        if s.endswith("Z"):
            s = s[:-1] + "+00:00"
        s = re.sub(r"(\.\d{6})\d+", r"\1", s)
        dt = datetime.fromisoformat(s)
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=timezone.utc)
        return dt.timestamp()
    except Exception:
        return None


def _percentile_linear(sorted_vals: list[float], q: float) -> float:
    """Hyndman-Fan type 7 linear-interpolated percentile on an already-sorted non-empty list."""
    n = len(sorted_vals)
    if n == 0:
        return 0.0
    if n == 1:
        return sorted_vals[0]
    pos = max(0.0, min(1.0, q)) * (n - 1)
    lo = int(pos)
    hi = min(lo + 1, n - 1)
    frac = pos - lo
    return sorted_vals[lo] * (1.0 - frac) + sorted_vals[hi] * frac


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def scrub_text(text: str, max_len: int = 320) -> str:
    if not text:
        return ""
    cleaned = text
    for pat, repl in SECRET_PATTERNS:
        cleaned = pat.sub(repl, cleaned)
    cleaned = re.sub(r"\s+", " ", cleaned).strip()
    if len(cleaned) > max_len:
        cleaned = cleaned[: max_len - 3] + "..."
    return cleaned


def _expand_blocked_path_variants(raw_root: str) -> list[str]:
    s = raw_root.strip()
    if not s:
        return []
    variants = {s.lower()}
    expanded = os.path.expanduser(s)
    variants.add(expanded.lower())
    home_str = str(HOME).rstrip("/")
    if expanded == home_str or expanded.startswith(home_str + "/"):
        variants.add(("~" + expanded[len(home_str):]).lower())
    return sorted(variants)


def load_scope_policy(scopes_path: Path) -> dict[str, Any]:
    """Load ~/.modesty/scopes.toml and return blocked scopes, encrypted scopes, and blocked paths."""
    blocked_scopes = set(HARD_NO_EXPORT_SCOPES)
    encrypted_scopes = set(HARD_NO_EXPORT_SCOPES)
    blocked_paths: list[str] = list(HARD_PII_PATH_MARKERS)
    failed_closed = False

    if scopes_path.exists():
        try:
            with scopes_path.open("rb") as f:
                data = tomllib.load(f)
            scopes = data.get("scopes", {})
            if not isinstance(scopes, dict):
                raise ValueError("scopes section must be a table")
            for scope_name, cfg in scopes.items():
                if not isinstance(cfg, dict):
                    continue
                sname = str(scope_name).strip().lower()
                if cfg.get("no_rsi_export") is True:
                    blocked_scopes.add(sname)
                    for root in cfg.get("allowed_roots", []) or []:
                        if isinstance(root, str) and root.strip():
                            blocked_paths.extend(_expand_blocked_path_variants(root))
                    for root in cfg.get("workspace_roots", []) or []:
                        if isinstance(root, str) and root.strip():
                            blocked_paths.extend(_expand_blocked_path_variants(root))
                if cfg.get("encrypt_melange_timeline") is True:
                    encrypted_scopes.add(sname)
        except Exception:
            # Fail closed: if scopes.toml exists but cannot be parsed, block all exports
            failed_closed = True

    return {
        "blocked_scopes": frozenset(blocked_scopes),
        "encrypted_scopes": frozenset(encrypted_scopes),
        "blocked_paths": tuple(sorted(set(p.lower() for p in blocked_paths if p))),
        "failed_closed": failed_closed,
    }


def is_pii_or_blocked_scope(
    policy: dict[str, Any],
    *,
    scope: str | None = None,
    texts: Iterable[str] = (),
) -> bool:
    """Return True if scope or referenced paths violate the zero-PII export boundary."""
    if policy.get("failed_closed"):
        return True
    if scope:
        if scope.strip().lower() in policy["blocked_scopes"]:
            return True
    for raw in texts:
        if not raw:
            continue
        low = raw.lower()
        for marker in policy["blocked_paths"]:
            if marker in low:
                return True
    return False


def _iter_obj_strings(obj: Any) -> Iterable[str]:
    """Yield all string values recursively from event dicts/lists without truncation."""
    if isinstance(obj, str):
        if obj:
            yield obj
    elif isinstance(obj, dict):
        for v in obj.values():
            yield from _iter_obj_strings(v)
    elif isinstance(obj, (list, tuple)):
        for item in obj:
            yield from _iter_obj_strings(item)


def row_violates_pii(row: dict[str, Any], policy: dict[str, Any]) -> bool:
    """Inspect a full trace/GSPO row (including messages, chosen_events, rejected_events) with zero truncation."""
    if policy.get("failed_closed"):
        return True
    if not isinstance(row, dict):
        return False
    trace = row.get("trace") if isinstance(row.get("trace"), dict) else row
    if row.get("no_rsi_export") is True or trace.get("no_rsi_export") is True:
        return True
    meta = row.get("metadata")
    if isinstance(meta, dict) and meta.get("no_rsi_export") is True:
        return True

    for candidate in (
        row.get("scope"),
        trace.get("scope"),
        meta.get("scope") if isinstance(meta, dict) else None,
    ):
        if isinstance(candidate, str) and candidate.strip().lower() in policy["blocked_scopes"]:
            return True

    def _scan_strings() -> Iterable[str]:
        for key in (
            "prompt_preview",
            "response_preview",
            "prompt",
            "response",
            "chosen",
            "rejected",
            "chosen_response",
            "rejected_response",
            "chosen_diff",
            "rejected_diff",
            "counterexample",
            "_extra_text",
        ):
            for src in (trace, row):
                val = src.get(key)
                if isinstance(val, str) and val:
                    yield val
        for ev_key in ("messages", "chosen_events", "rejected_events", "tir_hops"):
            for src in (row, trace):
                items = src.get(ev_key)
                if isinstance(items, list):
                    for item in items:
                        if isinstance(item, dict):
                            if item.get("no_rsi_export") is True:
                                yield "__no_rsi_export_sentinel__"
                            sc = item.get("scope")
                            if isinstance(sc, str) and sc.strip().lower() in policy["blocked_scopes"]:
                                yield "__blocked_scope_sentinel__"
                        yield from _iter_obj_strings(item)

    for txt in _scan_strings():
        if txt in ("__no_rsi_export_sentinel__", "__blocked_scope_sentinel__"):
            return True
        low = txt.lower()
        for marker in policy["blocked_paths"]:
            if marker in low:
                return True
    return False


def infer_domain(prompt: str, response: str, tir_hops: list[dict[str, Any]]) -> str:
    combined = f"{prompt} {response}".lower()
    tool_names = {str(h.get("tool", "")).lower() for h in tir_hops if isinstance(h, dict)}
    if '"arguments"' in response or '"args"' in response or "function_call" in combined or "bfcl" in combined:
        return "bfcl_schema"
    if any(k in combined for k in ("systemctl", "tailscale", "fleet", "winhost", "systemd", "journalctl")):
        return "fleet"
    if tool_names & {"python_calc", "sandbox_test", "read_file", "rg_search", "sys_probe", "patch_file"}:
        return "tir_tool"
    if any(k in combined for k in ("cargo ", "rustc", "pytest", "python", "def ", "fn ", "struct ", ".rs", ".py", "git ")):
        return "code"
    return "general"


def normalize_error_signature(tool: str, raw_reason: str) -> str:
    """Collapse a tool failure into a deterministic (tool, error_class) signature.

    Volatile payload fragments are stripped so the same failure class merges into
    a single proposal: file paths, UUIDs, timestamps, line numbers, quoted
    command arguments, tool-call argument text, and bare numbers.
    """
    s = scrub_text(raw_reason or "", max_len=320).lower()
    s = re.sub(
        r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
        "<uuid>",
        s,
    )
    # ISO dates and timestamps
    s = re.sub(r"\b\d{4}-\d{2}-\d{2}(?:[t ]\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?z?)?\b", "<ts>", s)
    s = re.sub(r"\b\d{1,2}:\d{2}(?::\d{2})?\b", "<ts>", s)
    # File paths, including redacted /home/<user>/... forms
    s = re.sub(r"(?:~|/(?:home|users|tmp|var|etc|opt|srv|mnt|root))[^\s'\"()]*", "<path>", s)
    s = re.sub(r"\b[a-z]:\\[^\s'\"]+", "<path>", s)
    # Quoted arguments
    s = re.sub(r"'[^']*'", "<arg>", s)
    s = re.sub(r'"[^"]*"', "<arg>", s)
    # Inline tool-call arguments such as fs_inspect(read_lines /path)
    s = re.sub(r"\b([a-z_][a-z0-9_]*)\([^)]*\)", r"\1(<args>)", s)
    # Line references and bare numbers
    s = re.sub(r"\bline\s+\d+\b", "line <n>", s)
    s = re.sub(r"(?<=:)\d+\b", "<n>", s)
    s = re.sub(r"(?<![a-z_])\d+", "<n>", s)
    s = re.sub(r"\s+", " ", s).strip()
    tool_norm = re.sub(r"\s+", "_", (tool or "unknown_tool").strip().lower())
    reason_norm = s[:160]
    return f"{tool_norm}:{reason_norm}"


def _normalize_tool_token(raw_tool: str | None) -> str:
    t = (raw_tool or "").strip().strip("`'\"").lower()
    for prefix in ("mcp__external__", "external.", "external:"):
        if t.startswith(prefix):
            t = t[len(prefix):]
            break
    t = re.sub(r"[^a-z0-9_]+", "_", t).strip("_")
    return t or "unknown_tool"


def _normalize_canonical_fragment(text: str) -> str:
    """Normalize paths, line numbers, tool wrappers, whitespace, and punctuation."""
    s = scrub_text(text or "", max_len=360).lower()
    s = re.sub(
        r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
        "<uuid>",
        s,
    )
    s = re.sub(r"\b\d{4}-\d{2}-\d{2}(?:[t ]\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?z?)?\b", "<ts>", s)
    s = re.sub(r"\b\d{1,2}:\d{2}(?::\d{2})?\b", "<ts>", s)
    # Normalize external tool prefixes
    s = re.sub(r"\b(?:mcp__external__|external[.:])([a-z0-9_]+)\b", r"\1", s)
    # Paths (including ~/..., /home/..., /sys/..., relative src/foo.rs:42)
    s = re.sub(r"(?:~|/(?:home|users|tmp|var|etc|opt|srv|mnt|root|sys|proc|dev))[^\s'\"(),]*", "<path>", s)
    s = re.sub(r"\b[a-z]:\\[^\s'\"]+", "<path>", s)
    s = re.sub(r"\b[\w./-]+/[\w./-]+\.[a-z0-9]{1,8}(?::\d+)?\b", "<path>", s)
    # Quoted arguments & tool arg bodies
    s = re.sub(r"'[^']*'", "<arg>", s)
    s = re.sub(r'"[^"]*"', "<arg>", s)
    s = re.sub(r"\b([a-z_][a-z0-9_]*)\([^)]*\)", r"\1(<args>)", s)
    # Line numbers and bare integers
    s = re.sub(r"\bline\s+\d+\b", "line <n>", s)
    s = re.sub(r"(?<=:)\d+\b", "<n>", s)
    s = re.sub(r"(?<![a-z_])\d+", "<n>", s)
    # Normalize punctuation while preserving placeholder tags <...> and colon delimiters
    s = s.replace("`", "")
    s = re.sub(r"[,;!?.]+(?=\s|$)", " ", s)
    s = re.sub(r"\s*:\s*", ":", s)
    s = re.sub(r"\s+", " ", s).strip()
    return s[:180]


def canonical_root_cause_key(
    title: str | None = None,
    root_cause: str | None = None,
    signature: str | None = None,
) -> str:
    """Compute a deterministic canonical root-cause key across legacy and new proposals.

    Normalizes tool names, file paths, line numbers, whitespace, and punctuation
    so duplicate proposals (including legacy proposals missing `signature`) map
    to the same canonical key.
    """
    t = str(title or "").strip()
    rc = str(root_cause or "").strip()
    sig = str(signature or "").strip()

    if sig:
        if ":" in sig:
            raw_tool, rest = sig.split(":", 1)
            tool_norm = _normalize_tool_token(raw_tool)
            rest_norm = _normalize_canonical_fragment(rest)
            return f"{tool_norm}:{rest_norm}" if rest_norm else tool_norm
        return re.sub(r"[^a-z0-9_<>-]+", "_", sig.lower()).strip("_") or "unknown"

    # Reconstruct canonical signature from structured router title/root_cause patterns
    m_audit = re.match(
        r"^Repeated audit log `(?P<tool>[^`]+)`\s*\((?P<decision>[^,)]+)[^)]*\)\s*:\s*(?P<detail>.*)$",
        rc,
        re.IGNORECASE,
    )
    if m_audit:
        tool_norm = _normalize_tool_token(m_audit.group("tool"))
        detail = f"{m_audit.group('decision').strip()}:{m_audit.group('detail').strip()}"
        return f"{tool_norm}:{_normalize_canonical_fragment(detail)}"

    m_tir = re.match(
        r"^Recurring TIR hop error in `(?P<tool>[^`]+)`\s*:\s*(?P<detail>.*)$",
        rc,
        re.IGNORECASE,
    )
    if m_tir:
        tool_norm = _normalize_tool_token(m_tir.group("tool"))
        return f"{tool_norm}:{_normalize_canonical_fragment(m_tir.group('detail'))}"

    m_dream = re.match(
        r"^Dream journal captured repeated TIR error\s*:\s*(?P<detail>.*)$",
        rc,
        re.IGNORECASE,
    )
    if m_dream:
        return f"dream:{_normalize_canonical_fragment(m_dream.group('detail'))}"

    low_all = f"{t} {rc}".lower()
    if "tir_bypass_burst" in low_all or "tir bypass burst" in low_all or "without engaging basalt tir-kernel" in low_all:
        return "tir_bypass_burst_zero_hops"
    if "kv_rollback_spike" in low_all or "kv rollback spike" in low_all or "repeated kv rollbacks" in low_all:
        return "kv_rollback_spike"

    m_pain = re.search(r"pain-loop on `([^`]+)`", t, re.IGNORECASE)
    if m_pain:
        return f"{_normalize_tool_token(m_pain.group(1))}:pain_loop"

    m_dir = re.search(r"TIR `([^`]+)` directory-vs-file path mismatch", t, re.IGNORECASE)
    if m_dir:
        return f"{_normalize_tool_token(m_dir.group(1))}:is_a_directory"

    # Generic fallback: extract tool name if backticked, normalize title + root_cause
    m_bt = re.search(r"`([^`]+)`", t) or re.search(r"`([^`]+)`", rc)
    tool_norm = _normalize_tool_token(m_bt.group(1)) if m_bt else ""
    body_src = rc or t
    body_norm = _normalize_canonical_fragment(body_src)
    if tool_norm:
        return f"{tool_norm}:{body_norm}" if body_norm else tool_norm
    return body_norm or _normalize_canonical_fragment(t) or "unknown"


def is_in_rollback_cooldown(
    prop: dict[str, Any],
    *,
    now_epoch: float | None = None,
    cooldown_days: int = ROLLBACK_COOLDOWN_DAYS,
) -> bool:
    """Return True if a `rolled_back` proposal is still within its cooldown window."""
    if str(prop.get("status") or "").strip().lower() != "rolled_back":
        return False
    now = time.time() if now_epoch is None else float(now_epoch)
    rb_ts = (
        _parse_iso_ts(prop.get("rolled_back_at"))
        or _parse_iso_ts(prop.get("updated_at"))
        or _parse_iso_ts(prop.get("last_seen_ts"))
    )
    if rb_ts is None:
        # Fail closed: preserve rolled_back status if timestamp is missing/corrupt
        return True
    return (now - rb_ts) < cooldown_days * 86400.0


def atomic_write_text(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            f.write(content)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp_name, path)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def iter_jsonl_traces(path: Path, policy: dict[str, Any] | None = None) -> Iterable[dict[str, Any]]:
    """Stream JSONL rows without loading large files (e.g., 80MB+ exports) into memory."""
    if not path or not path.exists():
        return
    with path.open("r", encoding="utf-8", errors="replace") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            try:
                obj = json.loads(line)
            except json.JSONDecodeError:
                continue
            if not isinstance(obj, dict):
                continue
            trace = obj.get("trace") if isinstance(obj.get("trace"), dict) else obj
            # Preserve top-level scope/messages metadata if present
            merged = dict(trace)
            if "scope" not in merged and "scope" in obj:
                merged["scope"] = obj["scope"]
            if "no_rsi_export" not in merged and "no_rsi_export" in obj:
                merged["no_rsi_export"] = obj["no_rsi_export"]
            if "metadata" not in merged and isinstance(obj.get("metadata"), dict):
                merged["metadata"] = obj["metadata"]
            if "messages" in obj and isinstance(obj["messages"], list):
                has_full = bool(obj.get("has_full_trajectory") or len(obj["messages"]) > 0)
                merged["_has_full_trajectory"] = has_full
                merged["has_full_trajectory"] = has_full
                if not merged.get("prompt_preview"):
                    for m in obj["messages"]:
                        if isinstance(m, dict) and m.get("role") == "user" and isinstance(m.get("content"), str):
                            merged["prompt_preview"] = m["content"][:400]
                            break
            if policy is not None:
                # Inspect FULL message bodies, chosen_events, and rejected_events with zero truncation
                # before dropping large message payloads so RAM remains flat.
                merged["_pii_blocked"] = row_violates_pii(obj, policy)
            else:
                for ev_key in ("messages", "chosen_events", "rejected_events"):
                    if ev_key in obj and ev_key not in merged:
                        merged[ev_key] = obj[ev_key]
            merged["_source"] = f"jsonl:{path.name}"
            yield merged


def iter_rsi_db_traces(rsi_db: Path) -> Iterable[dict[str, Any]]:
    if not rsi_db.exists():
        return
    try:
        conn = sqlite3.connect(f"file:{rsi_db}?mode=ro", uri=True, timeout=5.0)
        conn.row_factory = sqlite3.Row
    except sqlite3.Error:
        return
    try:
        cols = {row[1] for row in conn.execute("PRAGMA table_info(turns)").fetchall()}
        has_scope = "scope" in cols
        has_outcome = "outcome_status" in cols
        has_corrected = "user_corrected_next" in cols
        has_bypass = "tir_bypass_candidates" in cols
        has_exportable = "exportable" in cols
        extra_cols = ""
        if has_exportable:
            extra_cols += ", exportable"
        if has_scope:
            extra_cols += ", scope"
        if has_outcome:
            extra_cols += ", outcome_status"
        if has_corrected:
            extra_cols += ", user_corrected_next"
        if has_bypass:
            extra_cols += ", tir_bypass_candidates"
        sql = (
            "SELECT id, ts, session_id, model, prompt_preview, response_preview, "
            "prompt_tokens, completion_tokens, decode_tok_s, tir_hops, kv_rollbacks, "
            "kv_tokens_reclaimed, kv_folds, kv_tokens_saved, client_tool_calls, "
            f"verified_diff_applied, feedback, anomaly_tags{extra_cols} "
            "FROM turns ORDER BY ts DESC"
        )
        for row in conn.execute(sql):
            try:
                tir_hops = json.loads(row["tir_hops"] or "[]")
                if not isinstance(tir_hops, list):
                    tir_hops = []
            except json.JSONDecodeError:
                tir_hops = []
            try:
                anomaly_tags = json.loads(row["anomaly_tags"] or "[]")
                if not isinstance(anomaly_tags, list):
                    anomaly_tags = []
            except json.JSONDecodeError:
                anomaly_tags = []
            raw_bypass = int(row["tir_bypass_candidates"]) if has_bypass and row["tir_bypass_candidates"] is not None else -1
            yield {
                "id": row["id"],
                "ts": row["ts"],
                "session_id": row["session_id"],
                "model": row["model"],
                "prompt_preview": row["prompt_preview"] or "",
                "response_preview": row["response_preview"] or "",
                "prompt_tokens": row["prompt_tokens"] or 0,
                "completion_tokens": row["completion_tokens"] or 0,
                "decode_tok_s": float(row["decode_tok_s"] or 0.0),
                "tir_hops": tir_hops,
                "kv_rollbacks": int(row["kv_rollbacks"] or 0),
                "kv_tokens_reclaimed": int(row["kv_tokens_reclaimed"] or 0),
                "kv_folds": int(row["kv_folds"] or 0),
                "kv_tokens_saved": int(row["kv_tokens_saved"] or 0),
                "client_tool_calls": int(row["client_tool_calls"] or 0),
                "tir_bypass_candidates": raw_bypass if raw_bypass >= 0 else None,
                "verified_diff_applied": bool(row["verified_diff_applied"]),
                "user_feedback": row["feedback"],
                "anomaly_tags": anomaly_tags,
                "scope": row["scope"] if has_scope else None,
                "outcome_status": (row["outcome_status"] or "") if has_outcome else "",
                "user_corrected_next": bool(row["user_corrected_next"]) if has_corrected else False,
                # Rows the harness recorded as not exportable never leave rsi.db.
                "_pii_blocked": has_exportable and not row["exportable"],
                "_source": "rsi.db",
            }
    except sqlite3.Error:
        return
    finally:
        conn.close()


def iter_audit_failures(audit_db: Path, limit: int = 1000) -> Iterable[dict[str, Any]]:
    if not audit_db.exists():
        return
    try:
        conn = sqlite3.connect(f"file:{audit_db}?mode=ro", uri=True, timeout=5.0)
        conn.row_factory = sqlite3.Row
    except sqlite3.Error:
        return
    try:
        sql = (
            "SELECT id, ts, session_id, kind, summary, decision, ok, output_preview "
            "FROM audit_log WHERE ok = 0 OR decision = 'denied' "
            "ORDER BY ts DESC LIMIT ?"
        )
        for row in conn.execute(sql, (limit,)):
            yield dict(row)
    except sqlite3.Error:
        return
    finally:
        conn.close()


def parse_dream_journal(journal_path: Path) -> list[dict[str, Any]]:
    if not journal_path.exists():
        return []
    events: list[dict[str, Any]] = []
    line_re = re.compile(r"^-\s+(?:(\d{2}:\d{2})\s+)?(tir_error|kv_rollback|flinch|error)\s*:\s*(.+)$")
    dream_hdr_re = re.compile(r"^##\s+Dream\s+(\d{4}-\d{2}-\d{2})\s+(\d{2}:\d{2})")
    sleep_hdr_re = re.compile(r"^##\s+Sleep Consolidation\s+(\S+)")
    try:
        text = journal_path.read_text(encoding="utf-8", errors="replace")
        fallback_ts = journal_path.stat().st_mtime
    except OSError:
        return []
    current_section_ts: float | None = None
    for line in text.splitlines():
        s = line.strip()
        m_hdr = dream_hdr_re.match(s)
        if m_hdr:
            parsed = _parse_iso_ts(f"{m_hdr.group(1)}T{m_hdr.group(2)}:00Z")
            if parsed is not None:
                current_section_ts = parsed
            continue
        m_sleep = sleep_hdr_re.match(s)
        if m_sleep:
            parsed = _parse_iso_ts(m_sleep.group(1))
            if parsed is not None:
                current_section_ts = parsed
            continue
        m = line_re.match(s)
        if m:
            events.append({
                "time": m.group(1) or "",
                "kind": m.group(2),
                "detail": m.group(3).strip(),
                "obs_ts": current_section_ts if current_section_ts is not None else fallback_ts,
            })
    return events


def _melange_events_block_export(rows: Iterable[Any], policy: dict[str, Any]) -> bool:
    """Inspect Melange SQLite event rows for no_rsi_export, blocked scope, or PII paths (fail-closed)."""
    blocked_all = policy["blocked_scopes"] | policy["encrypted_scopes"]
    for r in rows:
        raw_payload = str(r["payload"] or "")
        if is_pii_or_blocked_scope(policy, texts=[raw_payload]):
            return True
        if raw_payload:
            try:
                parsed = json.loads(raw_payload)
            except Exception:
                # Fail closed on unreadable/corrupt payload
                return True
            if isinstance(parsed, dict):
                if parsed.get("no_rsi_export") is True:
                    return True
                sc = str(parsed.get("scope") or "").strip().lower()
                if sc and sc in blocked_all:
                    return True
                edit = parsed.get("edit")
                if isinstance(edit, dict):
                    if edit.get("no_rsi_export") is True:
                        return True
                    esc = str(edit.get("scope") or "").strip().lower()
                    if esc and esc in blocked_all:
                        return True
    return False


def iter_melange_counterfactuals(melange_dir: Path, policy: dict[str, Any]) -> tuple[list[dict[str, Any]], int]:
    """Read unencrypted Melange timelines for counterfactual branch forks; skip encrypted/PII stores."""
    pairs: list[dict[str, Any]] = []
    skipped_encrypted = 0
    if not melange_dir.exists():
        return pairs, skipped_encrypted

    candidates: list[Path] = []
    seen_dbs: set[Path] = set()
    for p in sorted(melange_dir.glob("*.db")):
        if p.is_file():
            seen_dbs.add(p)
            candidates.append(p)
        elif p.is_dir():
            tl = p / "timeline.sqlite"
            if tl.is_file() and tl not in seen_dbs:
                seen_dbs.add(tl)
                candidates.append(tl)
    for p in sorted(melange_dir.glob("*/timeline.sqlite")):
        if p.is_file() and p not in seen_dbs:
            seen_dbs.add(p)
            candidates.append(p)

    for db_path in candidates:
        parent = db_path.parent
        # Check encryption marker or blocked scope name before opening SQLite
        stem_low = (parent.name if db_path.name == "timeline.sqlite" else db_path.stem).lower()
        if (parent / "key.json").exists():
            skipped_encrypted += 1
            continue
        if any(s in stem_low for s in policy["encrypted_scopes"] | policy["blocked_scopes"]):
            skipped_encrypted += 1
            continue
        try:
            conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=3.0)
            conn.row_factory = sqlite3.Row
        except sqlite3.Error:
            continue
        try:
            tables = {r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()}
            if "events" not in tables:
                continue
            # Check for encrypted payloads inside DB (fail closed)
            enc_hit = conn.execute(
                "SELECT 1 FROM events WHERE payload LIKE '%\"__enc__\"%' LIMIT 1"
            ).fetchone()
            if enc_hit is not None:
                skipped_encrypted += 1
                continue

            # Fail-closed inspection of 'main' branch session_meta / context_note / fork events
            main_meta_rows = conn.execute(
                "SELECT kind, payload FROM events WHERE branch = 'main' "
                "AND kind IN ('session_meta', 'context_note', 'fork') ORDER BY id ASC"
            ).fetchall()
            if _melange_events_block_export(main_meta_rows, policy):
                skipped_encrypted += 1
                continue

            branches = [
                r[0]
                for r in conn.execute("SELECT DISTINCT branch FROM events WHERE branch != 'main'").fetchall()
            ]
            for branch in branches:
                rows = conn.execute(
                    "SELECT id, parent_event, kind, payload FROM events WHERE branch = ? ORDER BY id ASC",
                    (branch,),
                ).fetchall()
                if not rows:
                    continue
                if is_pii_or_blocked_scope(policy, scope=stem_low) or _melange_events_block_export(rows, policy):
                    skipped_encrypted += 1
                    continue
                payload_texts = [str(r["payload"] or "") for r in rows]
                first_payload = {}
                try:
                    first_payload = json.loads(rows[0]["payload"])
                except Exception:
                    first_payload = {}
                prompt_hint = scrub_text(
                    str(first_payload.get("prompt") or first_payload.get("target") or first_payload.get("summary") or f"melange fork {branch}"),
                    max_len=240,
                )
                pair_id = "melange_" + hashlib.sha256(f"{db_path.name}:{branch}:{rows[0]['id']}".encode()).hexdigest()[:12]
                pairs.append({
                    "id": pair_id,
                    "domain": infer_domain(prompt_hint, " ".join(payload_texts[:2]), []),
                    "signal": "counterfactual_fork",
                    "prompt_preview": prompt_hint,
                    "included": True,
                    "source": f"melange:{db_path.name}:{branch}",
                    "event_count": len(rows),
                })
        except sqlite3.Error:
            continue
        finally:
            conn.close()

    return pairs, skipped_encrypted


def _proposal_effective_ts(data: dict[str, Any], fallback_mtime: float) -> float:
    if isinstance(data.get("last_seen_ts"), (int, float)):
        return float(data["last_seen_ts"])
    parsed = _parse_iso_ts(
        data.get("last_seen_at") or data.get("updated_at") or data.get("created_at")
    )
    return parsed if parsed is not None else fallback_mtime


def _collect_merged_traces(members: list[dict[str, Any]], *, limit: int = 8) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """Merge `evidence_traces`, `sample_traces`, and `sample_trace` across duplicate proposals."""
    evidence: list[dict[str, Any]] = []
    samples: list[dict[str, Any]] = []
    seen_ev: set[str] = set()
    seen_sm: set[str] = set()

    def _dedup_key(item: Any) -> str:
        try:
            return json.dumps(item, sort_keys=True, ensure_ascii=False)
        except Exception:
            return str(item)

    for m in members:
        ev_list = m.get("evidence_traces")
        if isinstance(ev_list, list):
            for tr in ev_list:
                if isinstance(tr, dict):
                    dk = _dedup_key(tr)
                    if dk not in seen_ev:
                        seen_ev.add(dk)
                        evidence.append(tr)
        sm_list = m.get("sample_traces")
        if isinstance(sm_list, list):
            for tr in sm_list:
                if isinstance(tr, dict):
                    dk = _dedup_key(tr)
                    if dk not in seen_sm:
                        seen_sm.add(dk)
                        samples.append(tr)
                    if dk not in seen_ev:
                        seen_ev.add(dk)
                        evidence.append(tr)
        single = m.get("sample_trace")
        if isinstance(single, dict):
            dk = _dedup_key(single)
            if dk not in seen_sm:
                seen_sm.add(dk)
                samples.append(single)
            if dk not in seen_ev:
                seen_ev.add(dk)
                evidence.append(single)

    return evidence[:limit], samples[:limit]


def deduplicate_pending_proposals(
    proposals_dir: Path,
    archive_dir: Path | None = None,
    dry_run: bool = False,
) -> dict[str, Any]:
    """Deduplicate on-disk pending `prop_*.json` files sharing a canonical root-cause key.

    - Scans `prop_*.json` in `proposals_dir`.
    - Never touches `applied`, `dismissed`, `rolled_back`, or `approved` files.
    - Backfills missing `signature` fields on pending proposals.
    - Merges duplicate pending proposals (summing `signal_count`, preserving newest
      `last_seen_ts`, oldest `created_at`, union of `source_signals`, and merged
      `evidence_traces` / `sample_traces`) and moves superseded duplicates to
      `proposals_dir / "archive"` (or `archive_dir`).
    """
    archive_root = archive_dir if archive_dir is not None else (proposals_dir / "archive")
    summary: dict[str, Any] = {
        "scanned": 0,
        "pending": 0,
        "groups": 0,
        "merged_groups": 0,
        "backfilled": 0,
        "archived": 0,
        "dry_run": dry_run,
        "archive_dir": str(archive_root),
    }
    if not proposals_dir.is_dir():
        return summary

    groups: dict[str, list[tuple[Path, dict[str, Any]]]] = defaultdict(list)
    for p in sorted(proposals_dir.glob("prop_*.json")):
        if not p.is_file():
            continue
        summary["scanned"] += 1
        try:
            data = json.loads(p.read_text(encoding="utf-8"))
        except Exception:
            continue
        if not isinstance(data, dict):
            continue
        status = str(data.get("status") or "pending").strip().lower()
        if status not in ("pending", "failed", ""):
            # Do not touch applied / dismissed / rolled_back / approved proposals.
            continue
        summary["pending"] += 1
        key = canonical_root_cause_key(
            data.get("title"),
            data.get("root_cause"),
            data.get("signature"),
        )
        groups[key].append((p, data))

    summary["groups"] = len(groups)

    for key, entries in groups.items():
        if len(entries) == 1:
            p, data = entries[0]
            if not str(data.get("signature") or "").strip():
                summary["backfilled"] += 1
                if not dry_run:
                    updated = dict(data)
                    updated["signature"] = key
                    atomic_write_text(p, json.dumps(updated, indent=2) + "\n")
            continue

        summary["merged_groups"] += 1

        def _survivor_sort_key(item: tuple[Path, dict[str, Any]]) -> tuple[int, float, int, str]:
            path, doc = item
            has_sig = 1 if str(doc.get("signature") or "").strip() else 0
            try:
                mtime = path.stat().st_mtime
            except OSError:
                mtime = 0.0
            eff_ts = _proposal_effective_ts(doc, mtime)
            cnt = int(doc.get("signal_count") or 0)
            pid = str(doc.get("id") or path.stem)
            # Negative values sort descending; pid sorts ascending for tie-break
            return (-has_sig, -eff_ts, -cnt, pid)

        ordered = sorted(entries, key=_survivor_sort_key)
        survivor_path, survivor_doc = ordered[0]
        superseded = ordered[1:]
        all_docs = [doc for _, doc in ordered]

        total_signals = sum(max(0, int(d.get("signal_count") or 0)) for d in all_docs)

        newest_ts = 0.0
        for path, doc in ordered:
            try:
                mtime = path.stat().st_mtime
            except OSError:
                mtime = 0.0
            newest_ts = max(newest_ts, _proposal_effective_ts(doc, mtime))

        oldest_created_iso: str | None = None
        oldest_created_ts: float | None = None
        for doc in all_docs:
            raw_c = doc.get("created_at")
            c_ts = _parse_iso_ts(raw_c)
            if c_ts is not None and (oldest_created_ts is None or c_ts < oldest_created_ts):
                oldest_created_ts = c_ts
                oldest_created_iso = str(raw_c)

        merged_signals: list[str] = []
        for doc in all_docs:
            for sig in doc.get("source_signals") or []:
                if isinstance(sig, str) and sig and sig not in merged_signals:
                    merged_signals.append(sig)

        merged_evidence, merged_samples = _collect_merged_traces(all_docs)

        merged = dict(survivor_doc)
        if not str(merged.get("signature") or "").strip():
            summary["backfilled"] += 1
        merged["signature"] = str(merged.get("signature") or "").strip() or key
        merged["canonical_root_cause_key"] = key
        merged["signal_count"] = total_signals
        if newest_ts > 0.0:
            merged["last_seen_ts"] = newest_ts
        if oldest_created_iso:
            merged["created_at"] = oldest_created_iso
        if merged_signals:
            merged["source_signals"] = merged_signals
        if merged_evidence:
            merged["evidence_traces"] = merged_evidence
        if merged_samples:
            merged["sample_traces"] = merged_samples
            merged.setdefault("sample_trace", merged_samples[0])
        merged["updated_at"] = utc_now_iso()

        if not dry_run:
            atomic_write_text(survivor_path, json.dumps(merged, indent=2) + "\n")
            archive_root.mkdir(parents=True, exist_ok=True)
            for dup_path, _dup_doc in superseded:
                target = archive_root / dup_path.name
                if target.exists():
                    target = archive_root / f"{dup_path.stem}.{int(time.time())}{dup_path.suffix}"
                try:
                    os.replace(dup_path, target)
                    summary["archived"] += 1
                except OSError:
                    pass
        else:
            summary["archived"] += len(superseded)

    return summary


def prune_stale_proposals(
    proposals_dir: Path,
    max_age_days: int = 7,
    archive_dir: Path | None = None,
) -> int:
    """Archive stale auto-generated prop_*.json files older than max_age_days.

    Only pending/failed auto-generated prop_*.json files are eligible. Human
    proposal records (rsi-order-*.json), verified_*.json, applied, approved,
    dismissed, and rolled_back proposals are never archived. Archived files are
    moved (not deleted) into archive_dir, which defaults to proposals_dir / "archive".
    """
    if not proposals_dir.is_dir():
        return 0
    archive_root = archive_dir if archive_dir is not None else (proposals_dir / "archive")
    cutoff = time.time() - max_age_days * 86400.0
    moved = 0
    for p in sorted(proposals_dir.glob("prop_*.json")):
        if not p.is_file():
            continue
        try:
            effective_ts = p.stat().st_mtime
        except OSError:
            continue
        try:
            data = json.loads(p.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                status = str(data.get("status") or "pending").strip().lower()
                if status not in ("pending", "failed", ""):
                    continue
                effective_ts = _proposal_effective_ts(data, effective_ts)
        except Exception:
            pass
        if effective_ts >= cutoff:
            continue
        try:
            archive_root.mkdir(parents=True, exist_ok=True)
            target = archive_root / p.name
            if target.exists():
                target = archive_root / f"{p.stem}.{int(time.time())}{p.suffix}"
            os.replace(p, target)
            moved += 1
        except OSError:
            pass
    return moved


def tir_mode_is_off(tir_mode: str | None) -> bool:
    """True when config.toml turns TIR off (`tir_mode = "off"`, or a false boolean)."""
    return str(tir_mode or "").strip().lower() in ("off", "false", "none", "disabled")


def route_coevolution(
    *,
    input_jsonl: Path | None,
    rsi_db: Path,
    audit_db: Path,
    dream_journal: Path,
    melange_dir: Path,
    scopes_toml: Path,
    out_dir: Path,
    dry_run: bool,
    config_path: Path | None = None,
    base_url: str | None = None,
    model: str | None = None,
    tir_mode: str | None = None,
) -> dict[str, Any]:
    policy = load_scope_policy(scopes_toml)
    tir_off = tir_mode_is_off(tir_mode)
    endpoint_cfg = rsi_endpoints.load_modesty_config(config_path=config_path, data_dir=out_dir)
    resolved_base_url = rsi_endpoints.normalize_root_url(base_url) or endpoint_cfg["base_url"]
    resolved_model = (model or "").strip() or endpoint_cfg["model"]
    now_iso = utc_now_iso()
    now_epoch = time.time()
    drafter_window_cutoff = now_epoch - DRAFTER_WINDOW_DAYS * 86400.0

    # Track traces deduplicated by trace ID (preferring --input JSONL if supplied, then rsi.db)
    seen_trace_ids: set[str] = set()
    skipped_pii_rows = 0
    total_traces_scanned = 0

    # Queue 1 accumulators: key = (suggested_layer, norm_sig)
    proposal_buckets: dict[tuple[str, str], dict[str, Any]] = {}

    def record_proposal(
        *,
        suggested_layer: str,
        title: str,
        root_cause: str,
        signature: str,
        sample_trace: dict[str, Any],
        source_signal: str,
        observed_ts: float | None = None,
    ) -> None:
        key = (suggested_layer, signature)
        obs = observed_ts if observed_ts is not None else now_epoch
        bucket = proposal_buckets.get(key)
        if bucket is None:
            h = hashlib.sha256(f"{suggested_layer}|{signature}".encode("utf-8")).hexdigest()[:12]
            proposal_buckets[key] = {
                "id": f"prop_{h}",
                "title": title,
                "root_cause": root_cause,
                "signal_count": 1,
                "sample_trace": sample_trace,
                "sample_traces": [sample_trace],
                "signature": signature,
                "suggested_layer": suggested_layer,
                "status": "pending",
                "source_signals": [source_signal],
                "last_seen_ts": obs,
                "updated_at": now_iso,
            }
        else:
            bucket["signal_count"] += 1
            if obs > float(bucket.get("last_seen_ts", 0.0)):
                bucket["last_seen_ts"] = obs
            if source_signal not in bucket["source_signals"]:
                bucket["source_signals"].append(source_signal)
            samples = bucket.setdefault("sample_traces", [])
            if sample_trace not in samples and len(samples) < 3:
                samples.append(sample_trace)

    # Queue 2 accumulators: deduplicated by frontier row id
    frontier_rows: dict[str, dict[str, Any]] = {}

    # Queue 3 accumulators: rolling-window decode throughput (ts, speed, model, tid, prompt, is_low, ts_str)
    decode_records: list[tuple[float, float, str, str, str, bool, str]] = []

    def ingest_trace(trace: dict[str, Any]) -> None:
        nonlocal skipped_pii_rows, total_traces_scanned
        tid = str(trace.get("id") or "")
        if not tid:
            tid = "trace_" + hashlib.sha256(
                f"{trace.get('ts','')}|{trace.get('prompt_preview','')[:120]}".encode("utf-8")
            ).hexdigest()[:12]
        if tid in seen_trace_ids:
            return
        seen_trace_ids.add(tid)
        total_traces_scanned += 1

        prompt = str(trace.get("prompt_preview") or "")
        response = str(trace.get("response_preview") or "")
        tir_hops = trace.get("tir_hops") if isinstance(trace.get("tir_hops"), list) else []

        if trace.get("_pii_blocked") or row_violates_pii(trace, policy):
            skipped_pii_rows += 1
            return

        tags_raw = trace.get("anomaly_tags") or []
        tags = [str(t) for t in tags_raw if isinstance(t, str)]
        feedback = str(trace.get("user_feedback") or trace.get("feedback") or "").strip().lower()
        try:
            decode_tok_s = float(trace.get("decode_tok_s") or 0.0)
        except (TypeError, ValueError):
            decode_tok_s = 0.0
        if not (decode_tok_s > 0.0 and decode_tok_s < 1e9):
            decode_tok_s = 0.0
        kv_rollbacks = int(trace.get("kv_rollbacks") or 0)
        client_tools = int(trace.get("client_tool_calls") or 0)
        raw_bypass = trace.get("tir_bypass_candidates")
        bypass_candidates = int(raw_bypass) if raw_bypass is not None else client_tools
        completion_tokens = int(trace.get("completion_tokens") or 0)
        verified_diff = bool(trace.get("verified_diff_applied"))
        outcome_status = str(trace.get("outcome_status") or "").strip().lower()
        user_corrected = bool(trace.get("user_corrected_next")) or outcome_status == "corrected"
        ts_str = str(trace.get("ts") or "")
        obs_ts = _parse_iso_ts(ts_str) or now_epoch
        model_name = str(trace.get("model") or "unknown").strip() or "unknown"
        is_cloud_or_non_tir = is_non_tir_or_cloud_model(model_name)
        model_tps_floor = low_decode_tps_threshold(model_name)

        # Turns recorded before the harness stopped counting bypass candidates with TIR off
        # still carry this tag; with TIR off it describes nothing that can be fixed.
        if tir_off:
            tags = [t for t in tags if t != "tir_bypass_burst"]

        # Recompute standard tags defensively if absent
        if not tags:
            if not tir_off and not is_cloud_or_non_tir and not tir_hops and bypass_candidates >= 8:
                tags.append("tir_bypass_burst")
            if sum(1 for h in tir_hops if isinstance(h, dict) and not h.get("ok", True)) >= 2:
                tags.append("tir_error_retry")
            if (
                not is_cloud_or_non_tir
                and (completion_tokens == 0 or completion_tokens >= MIN_DECODE_TPS_COMPLETION_TOKENS)
                and 0.0 < decode_tok_s < model_tps_floor
            ):
                tags.append("low_decode_tps")
            if kv_rollbacks >= 2:
                tags.append("kv_rollback_spike")

        # --- Queue 3: Speculative Drafter throughput telemetry (local models only, rolling window) ---
        if (
            decode_tok_s > 0.0
            and not is_cloud_or_non_tir
            and (completion_tokens == 0 or completion_tokens >= MIN_DECODE_TPS_COMPLETION_TOKENS)
        ):
            is_low = decode_tok_s < model_tps_floor
            decode_records.append((obs_ts, decode_tok_s, model_name, tid, prompt, is_low, ts_str))

        # --- Queue 1: Harness / TIR Mechanical anomalies ---
        for hop in tir_hops:
            if not isinstance(hop, dict) or hop.get("ok", True):
                continue
            tool = str(hop.get("tool") or "unknown_tool")
            summary = str(hop.get("summary") or "")
            sig = normalize_error_signature(tool, summary)
            layer = "tir_kernel"
            if "[sense:pain]" in summary.lower():
                title = f"TIR repeated pain-loop on `{tool}`"
                root_cause = f"Model repeatedly invoked `{tool}` with identical failing parameters triggering pain-sensor guard."
            elif "is a directory" in summary.lower():
                title = f"TIR `{tool}` directory-vs-file path mismatch"
                root_cause = f"`{tool}` received a directory path instead of file path; consider auto-fallback or sharper schema hint."
            else:
                title = f"TIR tool failure in `{tool}`"
                root_cause = f"Recurring TIR hop error in `{tool}`: {scrub_text(summary, 180)}"
            record_proposal(
                suggested_layer=layer,
                title=title,
                root_cause=root_cause,
                signature=sig,
                sample_trace={
                    "trace_id": tid,
                    "tool": tool,
                    "summary": scrub_text(summary, 220),
                    "prompt_preview": scrub_text(prompt, 160),
                },
                source_signal="tir_hop_error",
                observed_ts=obs_ts,
            )

        if "tir_bypass_burst" in tags:
            record_proposal(
                suggested_layer="modesty_harness",
                title="TIR bypass burst (high client tool fan-out with 0 TIR hops)",
                root_cause=(
                    "Agent executed >=8 client tool calls without engaging Basalt TIR-Kernel; "
                    "verify TIR routing prompts and eligible read-only tool delegation."
                ),
                signature="tir_bypass_burst_zero_hops",
                sample_trace={
                    "trace_id": tid,
                    "client_tool_calls": client_tools,
                    "prompt_preview": scrub_text(prompt, 180),
                },
                source_signal="tir_bypass_burst",
                observed_ts=obs_ts,
            )

        if kv_rollbacks >= 2 or "kv_rollback_spike" in tags:
            record_proposal(
                suggested_layer="kv_memory",
                title="KV rollback spike during tool/TIR execution",
                root_cause=(
                    "Repeated KV rollbacks (>=2 per turn) indicate avoidable dead-end tool calls "
                    "or missing upfront schema/path validation."
                ),
                signature="kv_rollback_spike",
                sample_trace={
                    "trace_id": tid,
                    "kv_rollbacks": kv_rollbacks,
                    "kv_tokens_reclaimed": int(trace.get("kv_tokens_reclaimed") or 0),
                    "prompt_preview": scrub_text(prompt, 180),
                },
                source_signal="kv_rollback_spike",
                observed_ts=obs_ts,
            )

        # --- Queue 2: Model RLVR Frontier Queue ---
        # Require tool-call object shape ("name" + "args") so normal code/JSON mentioning "args" isn't misclassified
        has_args_bleed = bool(
            re.search(r'"name"\s*:\s*"[^"]+"\s*,\s*"args"\s*:\s*\{', response)
            or re.search(r'"args"\s*:\s*\{[^{}]*\}\s*,\s*"name"\s*:\s*"[^"]+"', response)
        ) and not bool(re.search(r'"arguments"\s*:', response))
        frontier_signal: str | None = None
        priority = 1
        if feedback in ("bad", "down", "negative", "thumbs_down", "0"):
            frontier_signal = "feedback_bad"
            priority = 5
        elif user_corrected:
            frontier_signal = "user_corrected"
            priority = 5
        elif outcome_status == "failed":
            frontier_signal = "turn_failed"
            priority = 4
        elif has_args_bleed:
            frontier_signal = "schema_bleed"
            priority = 4
        elif "tir_error_retry" in tags:
            frontier_signal = "tir_error_retry"
            priority = 3
        elif "tir_bypass_burst" in tags:
            frontier_signal = "tir_bypass_burst"
            priority = 2
        elif "kv_rollback_spike" in tags:
            frontier_signal = "kv_rollback_spike"
            priority = 2
        elif verified_diff and (client_tools >= 4 or len(tir_hops) >= 2):
            frontier_signal = "verified_diff_trajectory"
            priority = 1

        if frontier_signal is not None:
            domain = "bfcl_schema" if frontier_signal == "schema_bleed" else infer_domain(prompt, response, tir_hops)
            row_id = f"fr_{hashlib.sha256(tid.encode('utf-8')).hexdigest()[:12]}"
            frontier_entry: dict[str, Any] = {
                "id": row_id,
                "trace_id": tid,
                "session_id": str(trace.get("session_id") or ""),
                "model": model_name,
                "domain": domain,
                "signal": frontier_signal,
                "outcome_status": outcome_status,
                "prompt_preview": scrub_text(prompt, 240),
                "response_preview": scrub_text(response, 240),
                "has_full_trajectory": bool(trace.get("has_full_trajectory")),
                "included": True,
                "anomaly_tags": tags,
                "decode_tok_s": round(decode_tok_s, 2),
                "priority_score": priority,
                "ts": str(trace.get("ts") or ""),
            }
            if isinstance(trace.get("messages"), list) and trace["messages"]:
                frontier_entry["messages"] = trace["messages"]
            frontier_rows[row_id] = frontier_entry

    # 1. Ingest --input JSONL (if provided) and rsi.db
    if input_jsonl is not None:
        for tr in iter_jsonl_traces(input_jsonl, policy=policy):
            ingest_trace(tr)
    for tr in iter_rsi_db_traces(rsi_db):
        ingest_trace(tr)

    # 2. Ingest audit.db failures (Queue 1 — tool_policy / modesty_harness)
    audit_failures_scanned = 0
    for rec in iter_audit_failures(audit_db):
        audit_failures_scanned += 1
        summary = str(rec.get("summary") or "")
        output_preview = str(rec.get("output_preview") or "")
        if is_pii_or_blocked_scope(policy, texts=[summary, output_preview]):
            skipped_pii_rows += 1
            continue
        kind = str(rec.get("kind") or "unknown")
        decision = str(rec.get("decision") or "")
        if not is_actionable_harness_audit_failure(kind, decision, summary, output_preview):
            continue
        layer = "tool_policy" if decision == "denied" else "modesty_harness"
        sig = normalize_error_signature(kind, f"{decision}:{output_preview or summary}")
        audit_obs_ts = _parse_iso_ts(rec.get("ts"))
        record_proposal(
            suggested_layer=layer,
            title=f"Audit {decision or 'failure'} in `{kind}`",
            root_cause=f"Repeated audit log `{kind}` ({decision}, ok={rec.get('ok')}): {scrub_text(output_preview or summary, 180)}",
            signature=sig,
            sample_trace={
                "audit_id": str(rec.get("id") or ""),
                "kind": kind,
                "decision": decision,
                "summary": scrub_text(summary, 180),
                "output_preview": scrub_text(output_preview, 180),
            },
            source_signal=f"audit_{decision or 'error'}",
            observed_ts=audit_obs_ts,
        )

    # 3. Ingest dream-journal.md events (Queue 1)
    dream_events = parse_dream_journal(dream_journal)
    for ev in dream_events:
        detail = ev["detail"]
        if is_pii_or_blocked_scope(policy, texts=[detail]):
            skipped_pii_rows += 1
            continue
        kind = ev["kind"]
        ev_obs_ts = ev.get("obs_ts")
        if kind == "tir_error":
            layer = "tir_kernel"
            sig = normalize_error_signature("dream", detail)
            record_proposal(
                suggested_layer=layer,
                title=f"Dream-journal TIR error pattern",
                root_cause=f"Dream journal captured repeated TIR error: {scrub_text(detail, 180)}",
                signature=sig,
                sample_trace={"source": "dream-journal.md", "kind": kind, "detail": scrub_text(detail, 200)},
                source_signal="dream_tir_error",
                observed_ts=ev_obs_ts,
            )
        elif kind == "kv_rollback":
            record_proposal(
                suggested_layer="kv_memory",
                title="KV rollback spike during tool/TIR execution",
                root_cause="Repeated KV rollbacks observed across turns and dream journal.",
                signature="kv_rollback_spike",
                sample_trace={"source": "dream-journal.md", "kind": kind, "detail": scrub_text(detail, 200)},
                source_signal="dream_kv_rollback",
                observed_ts=ev_obs_ts,
            )

    # 4. Ingest Melange counterfactual forks (Queue 2, skipping encrypted/PII)
    melange_pairs, skipped_encrypted_melange = iter_melange_counterfactuals(melange_dir, policy)
    for pair in melange_pairs:
        frontier_rows[pair["id"]] = pair

    # Deduplicate existing pending proposals on disk first (backfilling legacy signatures)
    proposals_dir = out_dir / "proposals"
    if not dry_run and proposals_dir.is_dir():
        deduplicate_pending_proposals(proposals_dir, dry_run=False)

    # Load existing proposal statuses so dismissed/applied/rolled_back entries do not consume pending slots
    existing_status: dict[str, dict[str, Any]] = {}
    existing_by_canon: dict[str, dict[str, Any]] = {}
    if proposals_dir.is_dir():
        for p_file in sorted(proposals_dir.glob("prop_*.json")):
            try:
                ex = json.loads(p_file.read_text(encoding="utf-8"))
                if isinstance(ex, dict) and isinstance(ex.get("id"), str):
                    existing_status[ex["id"]] = ex
                    ck = canonical_root_cause_key(
                        ex.get("title"), ex.get("root_cause"), ex.get("signature")
                    )
                    prev_ck = existing_by_canon.get(ck)
                    if prev_ck is None or str(ex.get("status") or "") in (
                        "rolled_back",
                        "applied",
                        "dismissed",
                        "approved",
                    ):
                        existing_by_canon[ck] = ex
            except Exception:
                pass

    # Merge any in-memory buckets sharing the same canonical root-cause key before filtering/ranking
    dedup_buckets: dict[str, dict[str, Any]] = {}
    for prop in proposal_buckets.values():
        ck = canonical_root_cause_key(prop.get("title"), prop.get("root_cause"), prop.get("signature"))
        prop["canonical_root_cause_key"] = ck
        existing_b = dedup_buckets.get(ck)
        if existing_b is None:
            dedup_buckets[ck] = prop
        else:
            existing_b["signal_count"] = int(existing_b.get("signal_count", 0)) + int(prop.get("signal_count", 0))
            if float(prop.get("last_seen_ts", 0.0)) > float(existing_b.get("last_seen_ts", 0.0)):
                existing_b["last_seen_ts"] = prop["last_seen_ts"]
            for s in prop.get("source_signals") or []:
                if s not in existing_b["source_signals"]:
                    existing_b["source_signals"].append(s)
            samples = existing_b.setdefault("sample_traces", [])
            for st_item in prop.get("sample_traces") or []:
                if st_item not in samples and len(samples) < 5:
                    samples.append(st_item)

    active_proposals: list[dict[str, Any]] = []
    for prop in dedup_buckets.values():
        prev_doc = existing_status.get(prop["id"]) or existing_by_canon.get(prop["canonical_root_cause_key"])
        if prev_doc is not None:
            st = str(prev_doc.get("status") or "pending").strip().lower()
            created_at = str(prev_doc.get("created_at")) if prev_doc.get("created_at") else None
            if st in ("dismissed", "applied"):
                continue
            if st == "rolled_back":
                rb_ts = (
                    _parse_iso_ts(prev_doc.get("rolled_back_at"))
                    or _parse_iso_ts(prev_doc.get("updated_at"))
                    or _parse_iso_ts(prev_doc.get("last_seen_ts"))
                )
                if is_in_rollback_cooldown(prev_doc, now_epoch=now_epoch) or (
                    rb_ts is None or float(prop.get("last_seen_ts") or 0.0) <= rb_ts
                ):
                    continue
                # Even past cooldown, never reset rolled_back back to pending
                prop["status"] = "rolled_back"
                if prev_doc.get("rolled_back_at"):
                    prop["rolled_back_at"] = prev_doc["rolled_back_at"]
                if prev_doc.get("rollback_reason"):
                    prop["rollback_reason"] = prev_doc["rollback_reason"]
            elif st == "approved":
                prop["status"] = "approved"
            if created_at:
                prop["created_at"] = created_at
        active_proposals.append(prop)

    # Rank deterministically by signal_count then recency then id; keep top 25 active proposals
    proposals = sorted(
        active_proposals,
        key=lambda p: (-int(p["signal_count"]), -float(p.get("last_seen_ts", 0.0)), p["id"]),
    )[:25]

    frontier_list = sorted(
        frontier_rows.values(),
        key=lambda r: (-int(r.get("priority_score", 1)), r["id"]),
    )

    # Build Queue 3: Speculative Drafter Queue over rolling window (7d / last 200 turns)
    # Prevents historical slow turns from latching needs_bng_refresh=True forever.
    recent_records = [r for r in decode_records if r[0] >= drafter_window_cutoff]
    if not recent_records and decode_records:
        # Fallback to most recent turns if all trace timestamps are older than the rolling window
        recent_records = list(decode_records)
    recent_records.sort(key=lambda r: r[0], reverse=True)
    recent_records = recent_records[:DRAFTER_WINDOW_MAX_TURNS]

    decode_speeds = [r[1] for r in recent_records]
    low_speed_turns = sum(1 for r in recent_records if r[5])
    low_speed_samples = [
        {
            "trace_id": r[3],
            "model": r[2],
            "decode_tok_s": round(r[1], 2),
            "prompt_preview": scrub_text(r[4], 120),
            "ts": r[6],
        }
        for r in recent_records
        if r[5]
    ][:8]

    # Per-model EWMA (oldest -> newest within rolling window)
    model_ewma: dict[str, float] = {}
    for _ts, spd, mdl, *_rest in reversed(recent_records):
        if mdl not in model_ewma:
            model_ewma[mdl] = spd
        else:
            model_ewma[mdl] = DRAFTER_EWMA_ALPHA * spd + (1.0 - DRAFTER_EWMA_ALPHA) * model_ewma[mdl]
    model_ewma_rounded = {k: round(v, 2) for k, v in sorted(model_ewma.items())}

    total_scored = len(decode_speeds)
    avg_tok_s = round(sum(decode_speeds) / total_scored, 2) if total_scored else 0.0
    median_tok_s = round(statistics.median(decode_speeds), 2) if total_scored else 0.0
    sorted_speeds = sorted(decode_speeds)
    p10_tok_s = round(_percentile_linear(sorted_speeds, 0.10), 2) if total_scored else 0.0
    low_speed_ratio = round(low_speed_turns / total_scored, 4) if total_scored else 0.0

    # Resolve model-aware floor & mean target from the dominant local model in the rolling window
    model_counts = Counter(r[2] for r in recent_records)
    primary_model = model_counts.most_common(1)[0][0] if model_counts else ""
    active_tps_floor = low_decode_tps_threshold(primary_model)
    active_avg_target = drafter_avg_tok_s_threshold(primary_model)

    reasons: list[str] = []
    if total_scored == 0:
        needs_bng_refresh = False
        reason = "No turns with measured decode_tok_s available yet."
    else:
        if low_speed_turns >= DRAFTER_MIN_LOW_TURNS and low_speed_ratio >= DRAFTER_LOW_RATIO_THRESHOLD:
            reasons.append(
                f"{low_speed_turns}/{total_scored} ({low_speed_ratio * 100:.1f}%) recent local turns fell below model TPS floor ({active_tps_floor:.0f} tok/s)"
            )
        if total_scored >= 3 and avg_tok_s < active_avg_target:
            reasons.append(f"recent mean decode speed {avg_tok_s:.1f} tok/s < {active_avg_target:.0f} tok/s target")
        needs_bng_refresh = len(reasons) > 0
        reason = (
            "Refresh recommended: " + "; ".join(reasons) + "."
            if needs_bng_refresh
            else f"Healthy decode speed (avg {avg_tok_s:.1f} tok/s, median {median_tok_s:.1f} tok/s, low-speed {low_speed_turns}/{total_scored} in rolling window)."
        )

    drafter_queue = {
        "updated_at": now_iso,
        "primary_model": primary_model or None,
        "window_days": DRAFTER_WINDOW_DAYS,
        "window_max_turns": DRAFTER_WINDOW_MAX_TURNS,
        "avg_tok_s": avg_tok_s,
        "median_tok_s": median_tok_s,
        "p10_tok_s": p10_tok_s,
        "per_model_ewma_tok_s": model_ewma_rounded,
        "total_scored_turns": total_scored,
        "low_speed_turns": low_speed_turns,
        "low_speed_ratio": low_speed_ratio,
        "threshold_tok_s": active_tps_floor,
        "target_avg_tok_s": active_avg_target,
        "needs_bng_refresh": needs_bng_refresh,
        "reason": reason,
        "sample_low_speed_traces": low_speed_samples,
    }

    # Write outputs unless --dry-run
    frontier_path = out_dir / "rsi_frontier_queue.jsonl"
    drafter_path = out_dir / "drafter_queue.json"
    written_files: list[str] = []

    if not dry_run:
        proposals_dir.mkdir(parents=True, exist_ok=True)
        for prop in proposals:
            p_path = proposals_dir / f"{prop['id']}.json"
            # Preserve existing user approval/dismissal/applied/rolled_back decision if file already exists
            if p_path.exists():
                try:
                    existing = json.loads(p_path.read_text(encoding="utf-8"))
                    if isinstance(existing, dict) and existing.get("status") in (
                        "approved",
                        "dismissed",
                        "applied",
                        "rolled_back",
                    ):
                        prop["status"] = existing["status"]
                        for keep_k in ("rolled_back_at", "rollback_reason", "applied_at", "applied_by_bundle"):
                            if existing.get(keep_k) is not None:
                                prop[keep_k] = existing[keep_k]
                    if isinstance(existing, dict) and existing.get("created_at"):
                        prop["created_at"] = existing["created_at"]
                except Exception:
                    pass
            prop.setdefault("created_at", now_iso)
            atomic_write_text(p_path, json.dumps(prop, indent=2) + "\n")
            written_files.append(str(p_path))

        deduplicate_pending_proposals(proposals_dir, dry_run=False)
        prune_stale_proposals(proposals_dir, max_age_days=14)

        frontier_lines = "".join(json.dumps(r, ensure_ascii=False) + "\n" for r in frontier_list)
        atomic_write_text(frontier_path, frontier_lines)
        written_files.append(str(frontier_path))

        atomic_write_text(drafter_path, json.dumps(drafter_queue, indent=2) + "\n")
        written_files.append(str(drafter_path))

    signal_breakdown = Counter(r["signal"] for r in frontier_list)
    domain_breakdown = Counter(r["domain"] for r in frontier_list)
    layer_breakdown = Counter(p["suggested_layer"] for p in proposals)

    return {
        "dry_run": dry_run,
        "timestamp": now_iso,
        "endpoints": {
            "base_url": resolved_base_url,
            "model": resolved_model,
            "arch": rsi_endpoints.infer_arch(resolved_model),
            "decision_adapter_url": endpoint_cfg["decision_adapter_url"],
        },
        "inputs": {
            "jsonl": str(input_jsonl) if input_jsonl else None,
            "rsi_db": str(rsi_db),
            "audit_db": str(audit_db),
            "dream_journal": str(dream_journal),
            "melange_dir": str(melange_dir),
            "scopes_toml": str(scopes_toml),
        },
        "scanned": {
            "traces": total_traces_scanned,
            "audit_failures": audit_failures_scanned,
            "dream_events": len(dream_events),
            "melange_counterfactuals": len(melange_pairs),
            "skipped_pii_rows": skipped_pii_rows,
            "skipped_encrypted_melange": skipped_encrypted_melange,
        },
        "queues": {
            "harness_proposals": {
                "count": len(proposals),
                "by_layer": dict(layer_breakdown),
                "top": [
                    {
                        "id": p["id"],
                        "title": p["title"],
                        "suggested_layer": p["suggested_layer"],
                        "signal_count": p["signal_count"],
                        "status": p["status"],
                    }
                    for p in proposals[:5]
                ],
                "target_dir": str(proposals_dir),
            },
            "rlvr_frontier": {
                "count": len(frontier_list),
                "by_signal": dict(signal_breakdown),
                "by_domain": dict(domain_breakdown),
                "target_path": str(frontier_path),
            },
            "speculative_drafter": {
                "avg_tok_s": drafter_queue["avg_tok_s"],
                "low_speed_turns": drafter_queue["low_speed_turns"],
                "total_scored_turns": drafter_queue["total_scored_turns"],
                "needs_bng_refresh": drafter_queue["needs_bng_refresh"],
                "reason": drafter_queue["reason"],
                "target_path": str(drafter_path),
            },
        },
        "written_files_count": len(written_files),
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Pillar 4 — Modesty Co-Evolution Router")
    ap.add_argument("--input", type=Path, default=None, help="Optional RSI JSONL export path")
    ap.add_argument("--rsi-db", type=Path, default=DEFAULT_RSI_DB, help="Path to Modesty rsi.db")
    ap.add_argument("--audit-db", type=Path, default=DEFAULT_AUDIT_DB, help="Path to Modesty audit.db")
    ap.add_argument("--dream-journal", type=Path, default=DEFAULT_DREAM_JOURNAL, help="Path to dream-journal.md")
    ap.add_argument("--melange-dir", type=Path, default=DEFAULT_MELANGE_DIR, help="Path to ~/.modesty/melange")
    ap.add_argument("--scopes-toml", type=Path, default=DEFAULT_SCOPES_TOML, help="Path to ~/.modesty/scopes.toml")
    ap.add_argument("--out-dir", type=Path, default=DEFAULT_MODESTY_DIR, help="Output base directory (default ~/.modesty)")
    ap.add_argument("--config", type=Path, default=None, help="Optional config.toml path (default ~/.modesty/config.toml)")
    ap.add_argument("--base-url", default=None, help="Optional LLM endpoint override (defaults via rsi_endpoints)")
    ap.add_argument("--model", default=None, help="Optional model override (defaults via rsi_endpoints)")
    ap.add_argument(
        "--tir-mode",
        default=None,
        help="config.toml tir_mode; when 'off', tir_bypass_burst is not treated as a failure signal",
    )
    ap.add_argument("--dry-run", action="store_true", help="Classify and report without writing queue files")
    ap.add_argument("--json", action="store_true", help="Print JSON summary to stdout")
    ap.add_argument(
        "--dedup-pending",
        action="store_true",
        help="Deduplicate on-disk pending prop_*.json files by canonical root-cause key and exit",
    )
    ap.add_argument(
        "--prune-stale",
        action="store_true",
        help="Archive stale auto-generated prop_*.json files into proposals/archive and exit",
    )
    ap.add_argument(
        "--stale-days",
        type=int,
        default=14,
        help="Age cutoff in days for --prune-stale (default 14)",
    )
    args = ap.parse_args(argv)

    if args.dedup_pending:
        proposals_dir = args.out_dir / "proposals"
        dedup_res = deduplicate_pending_proposals(proposals_dir, dry_run=args.dry_run)
        if args.json:
            print(json.dumps(dedup_res, indent=2))
        else:
            mode = "DRY-RUN" if args.dry_run else "APPLIED"
            print(
                f"[coevolution-router] dedup-pending {mode} pending={dedup_res['pending']} "
                f"merged_groups={dedup_res['merged_groups']} backfilled={dedup_res['backfilled']} "
                f"archived={dedup_res['archived']} dir={dedup_res['archive_dir']}"
            )
        return 0

    if args.prune_stale:
        proposals_dir = args.out_dir / "proposals"
        if args.dry_run:
            # Dry-run counts candidates without moving files.
            cutoff = time.time() - args.stale_days * 86400.0
            candidates = 0
            for p in sorted(proposals_dir.glob("prop_*.json")):
                try:
                    data = json.loads(p.read_text(encoding="utf-8"))
                except Exception:
                    data = {}
                if isinstance(data, dict):
                    st = str(data.get("status") or "pending").strip().lower()
                    if st not in ("pending", "failed", ""):
                        continue
                    ts = _proposal_effective_ts(data, p.stat().st_mtime)
                else:
                    ts = p.stat().st_mtime
                if ts < cutoff:
                    candidates += 1
            if args.json:
                print(json.dumps({"dry_run": True, "stale_days": args.stale_days, "would_archive": candidates}, indent=2))
            else:
                print(f"[coevolution-router] prune-stale DRY-RUN would_archive={candidates} days={args.stale_days}")
            return 0
        moved = prune_stale_proposals(proposals_dir, max_age_days=args.stale_days)
        if args.json:
            print(json.dumps({"dry_run": False, "stale_days": args.stale_days, "archived": moved}, indent=2))
        else:
            print(f"[coevolution-router] prune-stale archived={moved} days={args.stale_days} dir={proposals_dir / 'archive'}")
        return 0

    resolved_ep = rsi_endpoints.discover_endpoints(
        config_path=args.config,
        data_dir=args.out_dir if args.out_dir != DEFAULT_MODESTY_DIR else None,
        base_url=args.base_url,
        model=args.model,
        offline=args.dry_run,
    )

    summary = route_coevolution(
        input_jsonl=args.input,
        rsi_db=args.rsi_db,
        audit_db=args.audit_db,
        dream_journal=args.dream_journal,
        melange_dir=args.melange_dir,
        scopes_toml=args.scopes_toml,
        out_dir=args.out_dir,
        dry_run=args.dry_run,
        config_path=args.config,
        base_url=args.base_url or resolved_ep["base_url"],
        model=args.model or resolved_ep["model"],
        tir_mode=args.tir_mode,
    )

    if args.json:
        print(json.dumps(summary, indent=2))
    else:
        mode = "DRY-RUN" if summary["dry_run"] else "APPLIED"
        sc = summary["scanned"]
        q = summary["queues"]
        print(f"[coevolution-router] mode={mode} traces={sc['traces']} audit_failures={sc['audit_failures']} "
              f"dream_events={sc['dream_events']} melange_pairs={sc['melange_counterfactuals']} "
              f"skipped_pii={sc['skipped_pii_rows']} skipped_enc_melange={sc['skipped_encrypted_melange']}")
        print(f"  1. Harness/TIR Queue : {q['harness_proposals']['count']} proposals -> {q['harness_proposals']['target_dir']}")
        for item in q["harness_proposals"]["top"]:
            print(f"     - {item['id']} [{item['suggested_layer']}] x{item['signal_count']}: {item['title']}")
        print(f"  2. RLVR Frontier     : {q['rlvr_frontier']['count']} rows ({q['rlvr_frontier']['by_signal']}) -> {q['rlvr_frontier']['target_path']}")
        dr = q["speculative_drafter"]
        print(f"  3. Speculative Draft : avg={dr['avg_tok_s']} tok/s, low_speed={dr['low_speed_turns']}/{dr['total_scored_turns']}, "
              f"needs_bng_refresh={dr['needs_bng_refresh']} ({dr['reason']})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
