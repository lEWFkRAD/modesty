#!/usr/bin/env python3
"""Phase 2.2 / R1-R3 — Fast Loop: Pinned Guardrails, Tier-A/B Synthesis, Eval & 7d Rollback.

Turns actionable pending proposals (`~/.modesty/proposals/prop_*.json`) into:
  - Tier-A: LLM-synthesized (with deterministic offline fallback) compact pinned
    guardrails (`<= 300` tokens / `<= 1200` bytes) injected at Modesty's exact
    runtime prompt position (`## Pinned RSI Guardrails (auto-verified)`),
    deduplicated by root cause / Jaccard overlap (`>= 0.72`), TTL-expired,
    A/B gated with real system prompt + tool specs + MOD-289, auto-promoted
    when live A/B gates pass, and auto-rolled-back after 7 days if target
    signals fail to drop.
  - Tier-B: Structured harness/tool-schema/error-hint patches constrained to a
    strict safety file allowlist (rejecting `policy`/`secrets`/`vault`/`scopes`/
    `audit`), tested in an isolated git worktree (`try/finally` cleanup, shared
    `CARGO_TARGET_DIR`, `CARGO_BUILD_JOBS=2`), and staged as
    `verified_tierb_<id>.json` without merging to main.
"""
from __future__ import annotations

import argparse
import difflib
import hashlib
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.request
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import mod289_gate  # noqa: E402
import rsi_endpoints  # noqa: E402
from coevolution_router import (  # noqa: E402
    DEFAULT_MODESTY_DIR,
    DEFAULT_SCOPES_TOML,
    _parse_iso_ts,
    canonical_root_cause_key,
    scrub_text,
)
from rsi_eval_synth import (  # noqa: E402
    DEFAULT_FRONTIER_PATH,
    DEFAULT_PROPOSALS_DIR,
    DEFAULT_SUITE_PATH,
    PINNED_GUARDRAILS_HEADER,
    PINNED_GUARDRAILS_MAX_BYTES,
    PINNED_GUARDRAILS_MAX_TOKENS,
    atomic_write_text,
    estimate_pinned_tokens,
    evaluate_suite_against_endpoint,
    pack_pinned_guardrails_block,
    resolve_modesty_prompt_spec,
    synthesize_eval_suite,
    utc_now_iso,
)

DEFAULT_FAST_REPORT = DEFAULT_MODESTY_DIR / "fast_loop_report.json"
DEFAULT_LEARNED_SKILL = DEFAULT_MODESTY_DIR / "skills" / "rsi-learned-routing" / "SKILL.md"
DEFAULT_PINNED_GUARDRAILS = DEFAULT_MODESTY_DIR / "pinned_guardrails.json"
DEFAULT_BARBATOS_URL = "http://127.0.0.1:8019"
DEFAULT_MODEL = "glimmer-1.5-abliterated"
DEFAULT_TIER_A_TTL_DAYS = 21
DEFAULT_ROLLBACK_MIN_DAYS = 7
TIER_A_JACCARD_THRESHOLD = 0.72

TIER_B_ALLOWED_PREFIXES = (
    "crates/modesty-llm/src/tool_adapt/",
    "crates/modesty-core/src/runtime/",
    "crates/modesty-core/src/tools_builtin.rs",
    "crates/modesty-effects/src/engine.rs",
    "scripts/",
)
TIER_B_FORBIDDEN_MARKERS = ("policy", "secrets", "vault", "scopes", "audit")


def _load_jsonl(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    out: list[dict[str, Any]] = []
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
            if isinstance(obj, dict):
                out.append(obj)
        except json.JSONDecodeError:
            continue
    return out


def _extract_existing_rules(existing_skill: str) -> list[tuple[str, str]]:
    """Extract existing `- **Rule Name**: ...` bullets from an existing skill file so applied rules are preserved."""
    out: list[tuple[str, str]] = []
    for line in (existing_skill or "").splitlines():
        s = line.strip()
        if s.startswith("- **") and "**:" in s:
            heading = s[4 : s.index("**:")].strip().lower()
            key = "existing_" + "".join(ch if ch.isalnum() else "_" for ch in heading).strip("_")
            out.append((key, s))
    return out


def _rule_tokens(text: str) -> set[str]:
    return set(re.findall(r"[a-z0-9_]{2,}", (text or "").lower()))


def _jaccard_similarity(a: str, b: str) -> float:
    ta = _rule_tokens(a)
    tb = _rule_tokens(b)
    if not ta or not tb:
        return 0.0
    return len(ta & tb) / float(len(ta | tb))


def _normalize_heading(text: str) -> str:
    return re.sub(r"[^a-z0-9]+", " ", (text or "").lower()).strip()


def _rule_id_for(key: str, heading: str, text: str) -> str:
    digest = hashlib.sha256(f"{key}|{heading}|{text}".encode("utf-8")).hexdigest()[:12]
    return f"rule_{digest}"


def _expires_iso(ttl_days: int, *, base_epoch: float | None = None) -> str:
    ts = (base_epoch if base_epoch is not None else time.time()) + max(1, int(ttl_days)) * 86400.0
    return datetime.fromtimestamp(ts, tz=timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _parse_rule_bullet(line: str) -> tuple[str, str]:
    s = line.strip()
    if s.startswith("- **") and "**:" in s:
        heading = s[4 : s.index("**:")].strip()
        return heading, s
    return "Guardrail", s if s.startswith("- ") else f"- {s}"


def _format_rule_bullet(heading: str, body_text: str) -> str:
    clean_heading = re.sub(r"\s+", " ", (heading or "RSI Guardrail")).strip().strip("*:")
    clean_body = re.sub(r"\s+", " ", (body_text or "")).strip()
    if clean_body.startswith(f"- **{clean_heading}**:"):
        return clean_body
    if clean_body.startswith("- **") and "**:" in clean_body:
        return clean_body
    clean_body = clean_body.lstrip("- ").strip()
    words = clean_body.split()
    if len(words) > 45:
        clean_body = " ".join(words[:45]).rstrip(",;") + "."
    return f"- **{clean_heading}**: {clean_body}"


# ---------------------------------------------------------------------------
# R1: Prompt Injection Parity + Pinned Guardrails Document Persistence
# ---------------------------------------------------------------------------


def strip_pinned_guardrails_section(prompt: str) -> str:
    """Remove any existing `## Pinned RSI Guardrails (auto-verified)` section so headers never duplicate."""
    if not prompt or PINNED_GUARDRAILS_HEADER not in prompt:
        return prompt
    lines = prompt.splitlines()
    out: list[str] = []
    skipping = False
    for ln in lines:
        trimmed = ln.lstrip()
        if trimmed.startswith(PINNED_GUARDRAILS_HEADER):
            skipping = True
            continue
        if skipping and trimmed.startswith("## "):
            skipping = False
        if not skipping:
            out.append(ln)
    cleaned = "\n".join(out)
    cleaned = re.sub(r"\n{3,}", "\n\n", cleaned).strip()
    return cleaned


def inject_pinned_guardrails_block(base_system_prompt: str, pinned_block: str | None) -> str:
    """Inject `pinned_block` at Modesty's exact runtime prompt position (after lead, before `## ` sections).

    Guarantees `PINNED_GUARDRAILS_HEADER` appears at most once even if `base_system_prompt`
    previously contained a pinned block.
    """
    cleaned = strip_pinned_guardrails_section(base_system_prompt or "")
    if not pinned_block or not pinned_block.strip():
        return cleaned
    block = pinned_block.strip()
    if not cleaned:
        return block
    m = re.search(r"\n\n(?=## )", cleaned)
    if m:
        idx = m.start()
        return f"{cleaned[:idx]}\n\n{block}{cleaned[idx:]}"
    return f"{cleaned}\n\n{block}"


def load_pinned_guardrails_doc(pinned_path: Path) -> dict[str, Any]:
    if not pinned_path.is_file():
        return {"version": 1, "updated_at": utc_now_iso(), "max_tokens": PINNED_GUARDRAILS_MAX_TOKENS, "estimated_tokens": 0, "rules": []}
    try:
        doc = json.loads(pinned_path.read_text(encoding="utf-8", errors="replace"))
        if isinstance(doc, dict) and isinstance(doc.get("rules"), list):
            doc.setdefault("version", 1)
            doc.setdefault("max_tokens", PINNED_GUARDRAILS_MAX_TOKENS)
            return doc
    except Exception:
        pass
    return {"version": 1, "updated_at": utc_now_iso(), "max_tokens": PINNED_GUARDRAILS_MAX_TOKENS, "estimated_tokens": 0, "rules": []}


def prune_expired_tier_a_rules(rules: list[dict[str, Any]], *, now_epoch: float | None = None) -> list[dict[str, Any]]:
    now = now_epoch if now_epoch is not None else time.time()
    kept: list[dict[str, Any]] = []
    for r in rules:
        if not isinstance(r, dict):
            continue
        exp = _parse_iso_ts(r.get("expires_at"))
        if exp is not None and exp <= now and str(r.get("status") or "active").lower() == "active":
            r = dict(r)
            r["status"] = "expired"
            r["expired_at"] = utc_now_iso()
        kept.append(r)
    return kept


def save_pinned_guardrails_doc(
    pinned_path: Path,
    rules: list[dict[str, Any]],
    *,
    now_iso: str | None = None,
) -> dict[str, Any]:
    ts = now_iso or utc_now_iso()
    cleaned_rules = prune_expired_tier_a_rules(rules)
    block = pack_pinned_guardrails_block(cleaned_rules)
    est_tokens = estimate_pinned_tokens(block) if block else 0
    doc = {
        "version": 1,
        "updated_at": ts,
        "max_tokens": PINNED_GUARDRAILS_MAX_TOKENS,
        "estimated_tokens": est_tokens,
        "rules": cleaned_rules,
    }
    atomic_write_text(pinned_path, json.dumps(doc, indent=2) + "\n")
    return doc


# ---------------------------------------------------------------------------
# R2: Tier-A LLM Guardrail Synthesizer (+ Deterministic Fallback & Dedup/TTL)
# ---------------------------------------------------------------------------

# Rust code + runtime error hints already enforce these failure classes cleanly,
# so fast-loop pinning must not re-bloat `pinned_guardrails.json` with them.
RUST_ENFORCED_GUARDRAIL_KEYS = frozenset(
    {
        "edit_file_read_first_guard",
        "browser_ssrf_guard",
    }
)

# Declarative rule table (replaces hardcoded if/elif cascade) + generic fallback for novel proposals
_TIER_A_CATALOG: list[tuple[tuple[str, ...], str, str, str]] = [
    (
        ("tir bypass", "tir_bypass_burst"),
        "tir_routing",
        "TIR-First Read Inspection",
        "Never chain 3+ read-only `terminal` calls (`ls`, `grep`, `cat`, `sed`, `git status`, `systemctl status`). Use parallel native `fs_inspect`, `read_file`, `search_files`, `sys_probe`, or `kb_recall` calls directly.",
    ),
    (
        ("url must be a non-empty string", "browser_screenshot", "no active browser tab"),
        "browser_url_guard",
        "Browser Tab & Screenshot Guard",
        "Before calling `browser_screenshot` or DOM interaction tools, ensure a tab is open with a non-empty `url` (call `browser_open(url=...)` or `browser_navigate(url=...)` first; never pass `{}` to `browser_screenshot`).",
    ),
    (
        ("ssrf refused", "allow_localhost", "scheme 'file' is not allowed"),
        "browser_ssrf_guard",
        "Browser SSRF & URL Guard",
        "Pass `allow_localhost=true` when opening `127.0.0.1`/`localhost` URLs in `browser_open`, and never pass `file://` paths to `browser_open` (only `http`/`https` URLs are allowed; inspect local files with `read_file` or `fs_inspect`).",
    ),
    (
        ("edit_file", "old_str not found"),
        "edit_file_read_first_guard",
        "Read-Before-Edit Discipline",
        "Always read the target line range with `read_file` immediately before calling `edit_file`, and copy exact surrounding lines and whitespace verbatim so `old_str` matches on the first attempt.",
    ),
    (
        ("exec_command", "timed out", "timeout"),
        "exec_timeout_guard",
        "Bounded Command & Timeout Discipline",
        "Never run unbounded scans across `target/`, `node_modules/`, or `~` in `exec_command`; exclude build artifacts, use `search_files`/`fs_inspect`, and pass an explicit `timeout_secs` (or SSH `ConnectTimeout`) for long-running builds or remote commands.",
    ),
    (
        ("tir tool failure in `terminal`", "systemctl_status"),
        "tir_tool_scope_guard",
        "TIR Tool Scope & Parameter Discipline",
        "Use `fs_inspect`/`read_file`/`search_files` instead of piped/mutating `terminal` read-only intercepts (which TIR refuses), and always pass an explicit service unit name to `sys_probe(systemctl_status <unit>)`.",
    ),
    (
        ("directory-vs-file", "is a directory"),
        "dir_vs_file_guard",
        "Directory vs File Guard",
        "Never pass a directory path to `read_file`. Use `fs_inspect(op='ls', path=...)` for directories and `read_file` / `fs_inspect(op='read_lines')` strictly for files.",
    ),
    (
        ("kv rollback", "pain-loop"),
        "error_recovery_guard",
        "Zero-Repeat Error Recovery",
        "If any TIR or MCP tool fails once, never invoke the identical tool+arguments again; inspect the error message, adjust parameters or switch tools immediately.",
    ),
    (
        ("schema", "args_bleed", '"args"'),
        "tool_schema_guard",
        "Strict Tool Schema Discipline",
        "Always emit OpenAI-standard `\"arguments\"` (never `\"args\"`) with all required parameters present.",
    ),
]


def _fallback_synthesize_tier_a_rule(prop: dict[str, Any]) -> dict[str, Any] | None:
    title = str(prop.get("title") or "")
    root = str(prop.get("root_cause") or "")
    sigs = [str(s) for s in (prop.get("source_signals") or []) if isinstance(s, str)]
    combined = f"{title}\n{root}\n{' '.join(sigs)}".lower()
    if not combined.strip():
        return None

    matched_key = ""
    matched_heading = ""
    matched_body = ""
    rule_source = "catalog"

    # Match declarative catalog by signal/root tokens
    if "tir bypass" in combined or "tir_bypass_burst" in sigs:
        matched_key, matched_heading, matched_body = _TIER_A_CATALOG[0][1:]
    elif "plugin_tool" in combined and any(k in combined for k in ("url must be a non-empty string", "browser_screenshot", "no active browser tab")):
        matched_key, matched_heading, matched_body = _TIER_A_CATALOG[1][1:]
    elif "plugin_tool" in combined and any(k in combined for k in ("ssrf refused", "allow_localhost", "scheme 'file' is not allowed")):
        matched_key, matched_heading, matched_body = _TIER_A_CATALOG[2][1:]
    elif "edit_file" in combined and ("old_str not found" in combined or "old_str" in combined):
        matched_key, matched_heading, matched_body = _TIER_A_CATALOG[3][1:]
    elif "exec_command" in combined and ("timed out" in combined or "timeout" in combined):
        matched_key, matched_heading, matched_body = _TIER_A_CATALOG[4][1:]
    elif ("tir tool failure in `terminal`" in combined and "refused" in combined) or (
        "tir tool failure in `sys_probe`" in combined and "systemctl_status" in combined
    ):
        matched_key, matched_heading, matched_body = _TIER_A_CATALOG[5][1:]
    elif "directory-vs-file" in combined or "is a directory" in combined:
        matched_key, matched_heading, matched_body = _TIER_A_CATALOG[6][1:]
    elif "kv rollback" in combined or "pain-loop" in combined:
        matched_key, matched_heading, matched_body = _TIER_A_CATALOG[7][1:]
    elif "schema" in combined or "args" in root.lower():
        matched_key, matched_heading, matched_body = _TIER_A_CATALOG[8][1:]
    else:
        # Generic deterministic synthesizer for arbitrary novel proposals (beyond fixed templates!)
        norm_title = re.sub(r"[`'\"]", "", title).strip() or "Tool Execution Guard"
        if len(norm_title) > 48:
            norm_title = norm_title[:45].rsplit(" ", 1)[0]
        clean_root = scrub_text(root, 180)
        if not clean_root:
            return None
        matched_key = "gen_" + hashlib.sha256(canonical_root_cause_key(title=title, root_cause=root).encode("utf-8")).hexdigest()[:8]
        matched_heading = norm_title
        matched_body = f"Avoid repeating `{clean_root}`; validate required parameters and inspect tool error details before retrying."
        rule_source = "generic_fallback"

    rc_norm = canonical_root_cause_key(
        title=title,
        root_cause=root,
        signature=str(prop.get("signature") or ""),
    )
    text = _format_rule_bullet(matched_heading, matched_body)
    return {
        "key": matched_key,
        "heading": matched_heading,
        "rule_text": text,
        "source": rule_source,
        "target_signals": sigs or ["unknown"],
        "ttl_days": DEFAULT_TIER_A_TTL_DAYS,
        "root_cause_norm": rc_norm,
        "source_proposal_ids": [str(prop.get("id") or "")],
    }


def _llm_synthesize_tier_a_rules(
    proposals: list[dict[str, Any]],
    *,
    base_url: str,
    model: str,
    timeout_s: float = 12.0,
) -> list[dict[str, Any]]:
    """Call OpenAI-compatible endpoint to synthesize compact <=45-word Tier-A guardrails."""
    endpoint = f"{rsi_endpoints.normalize_root_url(base_url)}/v1/chat/completions"
    compact_props = [
        {
            "id": p.get("id"),
            "title": scrub_text(str(p.get("title") or ""), 120),
            "root_cause": scrub_text(str(p.get("root_cause") or ""), 220),
            "signals": p.get("source_signals") or [],
            "signal_count": int(p.get("signal_count") or 0),
        }
        for p in proposals[:8]
    ]
    sys_msg = (
        "You synthesize ultra-compact runtime guardrails for Modesty. "
        "Return strictly a JSON object {\"rules\": [{\"proposal_ids\": [...], \"key\": \"snake_case\", "
        "\"heading\": \"Short Title\", \"rule_text\": \"<=45 word imperative rule\", "
        "\"target_signals\": [...], \"ttl_days\": 21, \"root_cause_norm\": \"canonical_key\"}]}. "
        "Never touch secrets, policy, scopes, or audit."
    )
    payload = {
        "model": model,
        "messages": [
            {"role": "system", "content": sys_msg},
            {"role": "user", "content": json.dumps({"proposals": compact_props}, ensure_ascii=False)},
        ],
        "temperature": 0.0,
        "max_tokens": 700,
        "stream": False,
    }
    req = urllib.request.Request(
        endpoint,
        data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json", "X-Basalt-TIR": "off"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=timeout_s) as resp:
        data = json.loads(resp.read().decode("utf-8", errors="replace"))
    content = str(((data.get("choices") or [{}])[0].get("message") or {}).get("content") or "").strip()
    m = re.search(r"\{.*\}", content, re.DOTALL)
    if not m:
        return []
    parsed = json.loads(m.group(0))
    raw_rules = parsed.get("rules") if isinstance(parsed, dict) else None
    if not isinstance(raw_rules, list):
        return []
    out: list[dict[str, Any]] = []
    for item in raw_rules:
        if not isinstance(item, dict):
            continue
        heading = str(item.get("heading") or item.get("key") or "Guardrail").strip()
        rtext = _format_rule_bullet(heading, str(item.get("rule_text") or ""))
        if len(rtext) < 20:
            continue
        pids = [str(x) for x in (item.get("proposal_ids") or []) if isinstance(x, str) and x]
        sigs = [str(x) for x in (item.get("target_signals") or []) if isinstance(x, str) and x]
        ttl = max(1, min(90, int(item.get("ttl_days") or DEFAULT_TIER_A_TTL_DAYS)))
        out.append(
            {
                "key": re.sub(r"[^a-z0-9_]+", "_", str(item.get("key") or heading).lower()).strip("_") or "llm_rule",
                "heading": heading,
                "rule_text": rtext,
                "source": "llm",
                "target_signals": sigs,
                "ttl_days": ttl,
                "root_cause_norm": str(item.get("root_cause_norm") or _normalize_heading(heading)),
                "source_proposal_ids": pids,
            }
        )
    return out


def deduplicate_tier_a_rules(
    rules: list[dict[str, Any]],
    *,
    existing_rules: list[dict[str, Any]] | None = None,
    jaccard_threshold: float = TIER_A_JACCARD_THRESHOLD,
) -> list[dict[str, Any]]:
    """Deduplicate Tier-A rules by `root_cause_norm`, heading, and token Jaccard overlap (`>= 0.72`)."""
    merged: list[dict[str, Any]] = []
    now_iso = utc_now_iso()

    def _upsert(cand: dict[str, Any]) -> None:
        heading = str(cand.get("heading") or "").strip()
        text = str(cand.get("rule_text") or cand.get("text") or "").strip()
        if not text:
            return
        if not heading:
            heading, text = _parse_rule_bullet(text)
        key = str(cand.get("key") or "").strip() or "rule"
        source = str(cand.get("source") or "").strip().lower()
        if not source:
            source = "generic_fallback" if key.startswith("gen_") else "existing"
        rc_norm = str(cand.get("root_cause_norm") or "").strip() or _normalize_heading(heading)
        head_norm = _normalize_heading(heading)
        pids = [str(x) for x in (cand.get("source_proposal_ids") or []) if x]
        sigs = [str(x) for x in (cand.get("target_signals") or cand.get("source_signals") or []) if x]
        ttl = int(cand.get("ttl_days") or DEFAULT_TIER_A_TTL_DAYS)
        exp = str(cand.get("expires_at") or _expires_iso(ttl))

        for ex in merged:
            ex_rc = str(ex.get("root_cause_norm") or "").strip()
            ex_head = _normalize_heading(str(ex.get("heading") or ""))
            ex_text = str(ex.get("text") or "")
            same_rc = bool(rc_norm and ex_rc and rc_norm == ex_rc)
            same_head = bool(head_norm and ex_head and head_norm == ex_head)
            overlap = _jaccard_similarity(text, ex_text) >= jaccard_threshold
            if same_rc or same_head or overlap:
                # Reinforce existing rule and keep fresher TTL/wording if new rule has proposal backing
                if pids:
                    ex["text"] = text
                    ex["heading"] = heading
                    if source in ("llm", "catalog"):
                        ex["source"] = source
                ex["baseline_signal_count"] = max(
                    int(ex.get("baseline_signal_count") or 0),
                    int(cand.get("baseline_signal_count") or 0),
                )
                ex["source_proposal_ids"] = sorted(set(ex.get("source_proposal_ids") or []) | set(pids))
                ex["source_signals"] = sorted(set(ex.get("source_signals") or []) | set(sigs))
                ex["expires_at"] = exp
                ex["ttl_days"] = ttl
                return

        merged.append(
            {
                "id": str(cand.get("id") or _rule_id_for(key, heading, text)),
                "key": key,
                "heading": heading,
                "text": text,
                "source": source,
                "root_cause_norm": rc_norm,
                "source_proposal_ids": sorted(set(pids)),
                "source_signals": sorted(set(sigs)),
                "promoted_at": str(cand.get("promoted_at") or now_iso),
                "pre_signal_rate": cand.get("pre_signal_rate"),
                "baseline_signal_count": int(cand.get("baseline_signal_count") or 0),
                "status": str(cand.get("status") or "active"),
                "last_eval_delta": float(cand.get("last_eval_delta") or 0.0),
                "ttl_days": ttl,
                "expires_at": exp,
            }
        )

    for r in existing_rules or []:
        if isinstance(r, dict) and str(r.get("status") or "active").lower() == "active":
            _upsert(r)
    for r in rules:
        if isinstance(r, dict):
            _upsert(r)
    return merged


def synthesize_tier_a_rules(
    proposals: list[dict[str, Any]],
    *,
    existing_skill: str = "",
    existing_rules: list[dict[str, Any]] | None = None,
    base_url: str | None = None,
    model: str | None = None,
    use_llm: bool = False,
    include_rust_enforced: bool = True,
) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """Synthesize deduplicated, TTL-tagged Tier-A rules via LLM (with deterministic fallback)."""
    actionable = [
        p
        for p in proposals
        if isinstance(p, dict)
        and p.get("status") in ("pending", "approved")
        and int(p.get("signal_count") or 0) >= 2
    ]
    if not actionable:
        return [], []

    # Preserve existing bullets from SKILL.md when no structured existing_rules passed
    seeded_existing: list[dict[str, Any]] = [
        r
        for r in (existing_rules or [])
        if include_rust_enforced or str(r.get("key") or "").strip() not in RUST_ENFORCED_GUARDRAIL_KEYS
    ]
    for ex_key, ex_line in _extract_existing_rules(existing_skill):
        h, b = _parse_rule_bullet(ex_line)
        seeded_existing.append(
            {
                "key": ex_key,
                "heading": h,
                "text": b,
                "root_cause_norm": _normalize_heading(h),
                "status": "active",
            }
        )

    llm_rules: list[dict[str, Any]] = []
    if use_llm and base_url:
        try:
            llm_rules = _llm_synthesize_tier_a_rules(
                actionable,
                base_url=base_url,
                model=model or DEFAULT_MODEL,
            )
        except Exception:
            llm_rules = []

    covered_pids: set[str] = set()
    for r in llm_rules:
        covered_pids.update(r.get("source_proposal_ids") or [])

    synthesized: list[dict[str, Any]] = []
    targeted: list[dict[str, Any]] = []
    prop_by_id = {str(p.get("id") or ""): p for p in actionable}

    for r in llm_rules:
        if not include_rust_enforced and str(r.get("key") or "").strip() in RUST_ENFORCED_GUARDRAIL_KEYS:
            continue
        pids = [pid for pid in (r.get("source_proposal_ids") or []) if pid in prop_by_id]
        base_cnt = sum(int(prop_by_id[pid].get("signal_count") or 0) for pid in pids)
        r["baseline_signal_count"] = base_cnt
        synthesized.append(r)
        for pid in pids:
            if prop_by_id[pid] not in targeted:
                targeted.append(prop_by_id[pid])

    for prop in actionable:
        pid = str(prop.get("id") or "")
        if pid in covered_pids:
            continue
        fb = _fallback_synthesize_tier_a_rule(prop)
        if fb is not None:
            if not include_rust_enforced and str(fb.get("key") or "").strip() in RUST_ENFORCED_GUARDRAIL_KEYS:
                continue
            fb["baseline_signal_count"] = int(prop.get("signal_count") or 0)
            synthesized.append(fb)
            targeted.append(prop)

    if not synthesized:
        return [], []

    # Map legacy heading aliases cleanly before deduplicating
    heading_aliases = {
        "browser screenshot guard": "Browser Tab & Screenshot Guard",
    }
    for ex in seeded_existing:
        hn = _normalize_heading(str(ex.get("heading") or ""))
        if hn in heading_aliases:
            ex["heading"] = heading_aliases[hn]
            ex["root_cause_norm"] = _normalize_heading(heading_aliases[hn])

    deduped = deduplicate_tier_a_rules(synthesized, existing_rules=seeded_existing)
    return deduped, targeted[:10]


def _is_generic_fallback_rule(rule: dict[str, Any]) -> bool:
    src = str(rule.get("source") or "").strip().lower()
    key = str(rule.get("key") or "").strip().lower()
    txt = str(rule.get("text") or "").strip().lower()
    return src == "generic_fallback" or key.startswith("gen_") or "avoid repeating `" in txt


def select_pinned_candidate_rules(
    rules: list[dict[str, Any]],
    *,
    max_tokens: int = PINNED_GUARDRAILS_MAX_TOKENS,
    max_bytes: int = PINNED_GUARDRAILS_MAX_BYTES,
) -> list[dict[str, Any]]:
    """Select the highest-signal non-boilerplate active rules that fit the pinned budget.

    Prioritizes LLM-synthesized and curated catalog rules over raw-log fallback echoes so
    the <=300-token / <=1200-byte KV-pinned message-0 block never wastes space on noisy logs,
    and Rust/Python loaders render the exact same rule set.
    """
    active = [
        r
        for r in (rules or [])
        if isinstance(r, dict)
        and str(r.get("status") or "active").strip().lower() == "active"
        and str(r.get("key") or "").strip() not in RUST_ENFORCED_GUARDRAIL_KEYS
        and str(r.get("text") or "").strip()
    ]
    if not active:
        return []

    non_generic = [r for r in active if not _is_generic_fallback_rule(r)]
    pool = non_generic if non_generic else active

    def _priority_tier(r: dict[str, Any]) -> int:
        src = str(r.get("source") or "").strip().lower()
        sig = int(r.get("baseline_signal_count") or 0)
        if src == "llm":
            return 4
        if src == "catalog" and sig > 0:
            return 3
        if src == "existing":
            return 2
        if not _is_generic_fallback_rule(r):
            return 1
        return 0

    ranked = sorted(
        pool,
        key=lambda r: (
            -_priority_tier(r),
            -int(r.get("baseline_signal_count") or 0),
            -float(r.get("last_eval_delta") or 0.0),
            str(r.get("id") or ""),
        ),
    )

    selected: list[dict[str, Any]] = []
    block = PINNED_GUARDRAILS_HEADER
    for rule in ranked:
        line = str(rule.get("text") or "").strip()
        if not line.startswith("- "):
            heading = str(rule.get("heading") or rule.get("key") or "Rule").strip()
            line = f"- **{heading}**: {line}"
        candidate = f"{block}\n{line}"
        if len(candidate.encode("utf-8")) <= max_bytes and estimate_pinned_tokens(candidate) <= max_tokens:
            block = candidate
            selected.append(rule)
    return selected


def _synthesize_skill_rules_from_proposals(
    proposals: list[dict[str, Any]],
    *,
    existing_skill: str = "",
    include_frontmatter: bool = False,
    base_url: str | None = None,
    model: str | None = None,
    use_llm: bool = False,
) -> tuple[str, list[dict[str, Any]]]:
    """Generate compact routing & schema guardrails targeting active proposals (Tier-A)."""
    rules, targeted = synthesize_tier_a_rules(
        proposals,
        existing_skill=existing_skill,
        base_url=base_url,
        model=model,
        use_llm=use_llm,
    )
    if not rules or not targeted:
        return "", []

    frontmatter = ""
    if include_frontmatter:
        frontmatter = (
            "---\n"
            "name: rsi-learned-routing\n"
            "description: Verified RSI v2 Fast Loop guardrails for native TIR routing, read-before-edit, bounded execution, error recovery, and browser safety.\n"
            "---\n\n"
        )
    header = (
        f"{frontmatter}"
        "# RSI Learned Routing & Tool Guardrails\n\n"
        "<!-- Auto-synthesized by Modesty RSI v2 Fast Loop. Verified against ~/.modesty/rsi_eval_suite.jsonl. -->\n\n"
    )
    body = "\n".join(str(r["text"]) for r in rules) + "\n"
    return header + body, targeted


# ---------------------------------------------------------------------------
# R2: Tier-B Structured Harness Patch Specs & Worktree Verification
# ---------------------------------------------------------------------------


def is_tier_b_path_allowed(rel_path: str) -> bool:
    """Strict safety allowlist for Tier-B patches; rejects policy/secrets/vault/scopes/audit."""
    norm = (rel_path or "").replace("\\", "/").lstrip("./").strip()
    if not norm or norm.startswith("/") or ".." in norm.split("/"):
        return False
    low = norm.lower()
    if any(marker in low for marker in TIER_B_FORBIDDEN_MARKERS):
        return False
    return any(norm.startswith(prefix) for prefix in TIER_B_ALLOWED_PREFIXES)


def extract_diff_paths(diff_text: str) -> list[str]:
    paths: list[str] = []
    for line in (diff_text or "").splitlines():
        if line.startswith("+++ ") or line.startswith("--- "):
            raw = line[4:].strip().split("\t", 1)[0]
            if raw == "/dev/null":
                continue
            if raw.startswith("a/") or raw.startswith("b/"):
                raw = raw[2:]
            if raw and raw not in paths:
                paths.append(raw)
    return paths


def validate_tier_b_diff(diff_text: str, target_files: list[str] | None = None) -> tuple[bool, list[str], str]:
    """Fail-closed validation of Tier-B diff paths against the safety allowlist."""
    touched = extract_diff_paths(diff_text)
    if not touched and target_files:
        touched = list(target_files)
    if not touched:
        return False, [], "empty_diff_or_no_target_files"
    for p in touched:
        if not is_tier_b_path_allowed(p):
            return False, touched, f"forbidden_tier_b_path:{p}"
    if target_files:
        for p in target_files:
            if not is_tier_b_path_allowed(p):
                return False, touched, f"forbidden_tier_b_target:{p}"
    return True, touched, "ok"


_TIER_B_LANDED_MARKERS: dict[str, tuple[str, str]] = {
    "tierb_mcp_external_alias": ("crates/modesty-llm/src/tool_adapt/alias.rs", "mcp__external__"),
    "tierb_sys_probe_hint": ("crates/modesty-llm/src/tool_adapt/alias.rs", ":git_branch"),
    "tierb_edit_file_hint": ("crates/modesty-effects/src/engine.rs", "diagnose_edit_mismatch"),
    "tierb_fs_tool_hints": ("crates/modesty-core/src/tools_builtin.rs", "/proc/"),
    "tierb_unverified_mutation": ("crates/modesty-core/src/runtime/turn_loop/tool_waves.rs", "/dev/null"),
}


def is_tier_b_candidate_already_implemented(candidate_id: str, repo_dir: Path) -> bool:
    """Return True when the repository already contains the concrete Tier-B fix."""
    marker = _TIER_B_LANDED_MARKERS.get(candidate_id)
    if not marker:
        return False
    rel_path, needle = marker
    target = Path(repo_dir) / rel_path
    if not target.is_file():
        return False
    try:
        return needle in target.read_text(encoding="utf-8", errors="ignore")
    except OSError:
        return False


def synthesize_tier_b_candidates(
    proposals: list[dict[str, Any]],
    *,
    repo_dir: Path | None = None,
) -> list[dict[str, Any]]:
    """Build structured Tier-B harness/tool-schema/error-hint patch specs from recurring proposals."""
    specs: list[dict[str, Any]] = []
    seen_classes: set[str] = set()

    def _maybe_append(spec: dict[str, Any]) -> None:
        if repo_dir is not None and is_tier_b_candidate_already_implemented(str(spec.get("id") or ""), repo_dir):
            return
        specs.append(spec)

    for prop in proposals:
        if not isinstance(prop, dict) or prop.get("status") not in ("pending", "approved"):
            continue
        if int(prop.get("signal_count") or 0) < 2:
            continue
        pid = str(prop.get("id") or "")
        title = str(prop.get("title") or "").lower()
        root = str(prop.get("root_cause") or "").lower()
        sigs = [str(s).lower() for s in (prop.get("source_signals") or []) if isinstance(s, str)]
        combined = f"{title}\n{root}\n{' '.join(sigs)}"

        if ("mcp__external__" in combined or "plugin 'external' not started" in combined) and "mcp_external_alias" not in seen_classes:
            seen_classes.add("mcp_external_alias")
            _maybe_append(
                {
                    "id": "tierb_mcp_external_alias",
                    "kind": "tier_b_patch",
                    "failure_class": "mcp_external_alias",
                    "source_proposal_ids": [pid],
                    "target_files": [
                        "crates/modesty-llm/src/tool_adapt/alias.rs",
                        "crates/modesty-core/src/runtime/mod.rs",
                    ],
                    "crate": "modesty-llm",
                    "patch_summary": "Unwrap hallucinated `mcp__external__<tool>` / `external.<tool>` prefixes to built-in/TIR tools.",
                    "verification_cmd": "CARGO_BUILD_JOBS=2 cargo test --offline -p modesty-llm",
                }
            )
        elif ("sys_probe" in combined or ":git_branch" in combined) and "sys_probe_hint" not in seen_classes:
            seen_classes.add("sys_probe_hint")
            _maybe_append(
                {
                    "id": "tierb_sys_probe_hint",
                    "kind": "tier_b_patch",
                    "failure_class": "sys_probe_syntax_rescue",
                    "source_proposal_ids": [pid],
                    "target_files": [
                        "crates/modesty-llm/src/tool_adapt/alias.rs",
                        "crates/modesty-core/src/runtime/mod.rs",
                    ],
                    "crate": "modesty-core",
                    "patch_summary": "Rescue `:git_branch` / alias keys on `sys_probe` and emit exact JSON syntax hint.",
                    "verification_cmd": "CARGO_BUILD_JOBS=2 cargo test --offline -p modesty-core --lib",
                }
            )
        elif ("edit_file" in combined and "old_str" in combined) and "edit_file_hint" not in seen_classes:
            seen_classes.add("edit_file_hint")
            _maybe_append(
                {
                    "id": "tierb_edit_file_hint",
                    "kind": "tier_b_patch",
                    "failure_class": "edit_file_mismatch_hint",
                    "source_proposal_ids": [pid],
                    "target_files": ["crates/modesty-effects/src/engine.rs"],
                    "crate": "modesty-effects",
                    "patch_summary": "Emit nearest candidate lines and `read_file` reminder on `edit_file` `old_str` mismatch.",
                    "verification_cmd": "CARGO_BUILD_JOBS=2 cargo test --offline -p modesty-effects",
                }
            )
        elif any(t in combined for t in ("read_file", "search_files", "fs_inspect")) and "fs_tool_hints" not in seen_classes:
            seen_classes.add("fs_tool_hints")
            _maybe_append(
                {
                    "id": "tierb_fs_tool_hints",
                    "kind": "tier_b_patch",
                    "failure_class": "fs_tool_error_hints",
                    "source_proposal_ids": [pid],
                    "target_files": [
                        "crates/modesty-core/src/tools_builtin.rs",
                        "crates/modesty-llm/src/tool_adapt/alias.rs",
                    ],
                    "crate": "modesty-core",
                    "patch_summary": "Add directory/`/sys/`/`/proc/` error hints and `search_files`/`fs_inspect` arg normalization.",
                    "verification_cmd": "CARGO_BUILD_JOBS=2 cargo test --offline -p modesty-core --lib",
                }
            )
        elif "unverified_mutation" in combined and "unverified_mutation_precision" not in seen_classes:
            seen_classes.add("unverified_mutation_precision")
            _maybe_append(
                {
                    "id": "tierb_unverified_mutation",
                    "kind": "tier_b_patch",
                    "failure_class": "unverified_mutation_precision",
                    "source_proposal_ids": [pid],
                    "target_files": ["crates/modesty-core/src/runtime/turn_loop/tool_waves.rs"],
                    "crate": "modesty-core",
                    "patch_summary": "Avoid false `unverified_mutation` flags on benign `/dev/null` or `/tmp` shell commands.",
                    "verification_cmd": "CARGO_BUILD_JOBS=2 cargo test --offline -p modesty-core --lib",
                }
            )
    return specs


def create_tier_b_worktree_candidate(
    candidate_spec: dict[str, Any],
    *,
    repo_dir: Path = REPO_ROOT,
    proposals_dir: Path = DEFAULT_PROPOSALS_DIR,
    shared_target_dir: Path | None = None,
    diff_text: str | None = None,
    run_tests: bool = True,
    test_cmd: list[str] | None = None,
    base_url: str | None = None,
    model: str | None = None,
    use_llm: bool = False,
) -> dict[str, Any]:
    """Verify a Tier-B patch in an isolated git worktree (`try/finally` cleanup, shared CARGO_TARGET_DIR)."""
    cid = re.sub(r"[^a-zA-Z0-9_-]+", "_", str(candidate_spec.get("id") or "tierb")).strip("_")[:32]
    target_files = [str(p) for p in (candidate_spec.get("target_files") or []) if isinstance(p, str)]
    raw_diff = diff_text if diff_text is not None else str(candidate_spec.get("unified_diff") or "")

    # Optional LLM diff synthesis when caller enables `use_llm=True` and no diff was supplied
    if not raw_diff.strip() and use_llm and base_url:
        try:
            endpoint = f"{rsi_endpoints.normalize_root_url(base_url)}/v1/chat/completions"
            prompt = (
                f"Generate a minimal unified diff touching only {target_files} to fix: "
                f"{candidate_spec.get('patch_summary')}. Never touch policy, secrets, vault, scopes, or audit."
            )
            payload = {
                "model": model or DEFAULT_MODEL,
                "messages": [{"role": "user", "content": prompt}],
                "temperature": 0.0,
                "max_tokens": 1200,
                "stream": False,
            }
            req = urllib.request.Request(
                endpoint,
                data=json.dumps(payload).encode("utf-8"),
                headers={"Content-Type": "application/json", "X-Basalt-TIR": "off"},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=15) as resp:
                data = json.loads(resp.read().decode("utf-8", errors="replace"))
            raw_diff = str(((data.get("choices") or [{}])[0].get("message") or {}).get("content") or "")
        except Exception:
            raw_diff = ""

    allowed, touched, reason = validate_tier_b_diff(raw_diff, target_files=target_files)
    if not allowed:
        return {
            "id": f"verified_tierb_{cid}",
            "kind": "tier_b_patch",
            "status": "rejected_safety_allowlist",
            "reason": reason,
            "touched_files": touched,
            "cargo_test_passed": False,
            "staged_path": None,
        }

    if not raw_diff.strip():
        # No concrete diff text provided — stage spec-only unverified record without touching worktree
        return {
            "id": f"verified_tierb_{cid}",
            "kind": "tier_b_patch",
            "status": "pending_diff",
            "reason": "no_diff_supplied",
            "touched_files": touched,
            "cargo_test_passed": False,
            "staged_path": None,
        }

    repo_path = Path(repo_dir).resolve()
    target_dir = Path(shared_target_dir).resolve() if shared_target_dir else (repo_path / "target")
    branch_name = f"rsi/tierb-{cid}-{hashlib.sha256(raw_diff.encode('utf-8')).hexdigest()[:6]}"
    wt_dir = Path(tempfile.mkdtemp(prefix=f"rsi_tierb_{cid}_"))

    cargo_test_passed = False
    test_tail = ""
    apply_ok = False
    status = "failed_verification"
    actual_touched: list[str] = list(touched)

    try:
        add_proc = subprocess.run(
            ["git", "-C", str(repo_path), "worktree", "add", "-b", branch_name, str(wt_dir), "HEAD"],
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        if add_proc.returncode != 0:
            raise RuntimeError(f"git worktree add failed: {add_proc.stderr.strip() or add_proc.stdout.strip()}")

        apply_proc = subprocess.run(
            ["git", "-C", str(wt_dir), "apply", "--whitespace=nowarn", "-"],
            input=raw_diff,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        if apply_proc.returncode != 0:
            raise RuntimeError(f"git apply failed: {apply_proc.stderr.strip() or apply_proc.stdout.strip()}")
        apply_ok = True

        st_proc = subprocess.run(
            ["git", "-C", str(wt_dir), "diff", "--name-only"],
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
        )
        actual_touched = [ln.strip() for ln in (st_proc.stdout or "").splitlines() if ln.strip()]
        for p in actual_touched:
            if not is_tier_b_path_allowed(p):
                raise RuntimeError(f"forbidden_tier_b_path:{p}")

        if run_tests:
            env = dict(os.environ)
            env["CARGO_TARGET_DIR"] = str(target_dir)
            env["CARGO_BUILD_JOBS"] = "2"
            if test_cmd:
                cmd = list(test_cmd)
            elif all(p.endswith(".py") for p in actual_touched):
                cmd = [sys.executable, "-m", "unittest", *actual_touched]
            else:
                crate = str(candidate_spec.get("crate") or "modesty-core")
                cmd = ["cargo", "test", "--offline", "-j2", "-p", crate]
            t_proc = subprocess.run(
                cmd,
                cwd=str(wt_dir),
                env=env,
                capture_output=True,
                text=True,
                timeout=300,
                check=False,
            )
            cargo_test_passed = t_proc.returncode == 0
            combined_out = (t_proc.stdout or "") + ("\n" + t_proc.stderr if t_proc.stderr else "")
            test_tail = combined_out[-1200:]
            status = "verified_tierb_candidate" if cargo_test_passed else "failed_tests"
        else:
            cargo_test_passed = True
            status = "verified_tierb_candidate"
    except Exception as exc:
        test_tail = str(exc)[:600]
        status = "rejected_safety_allowlist" if "forbidden_tier_b_path" in test_tail else "failed_verification"
    finally:
        subprocess.run(
            ["git", "-C", str(repo_path), "worktree", "remove", "--force", str(wt_dir)],
            capture_output=True,
            text=True,
            timeout=20,
            check=False,
        )
        shutil.rmtree(wt_dir, ignore_errors=True)
        subprocess.run(
            ["git", "-C", str(repo_path), "branch", "-D", branch_name],
            capture_output=True,
            text=True,
            timeout=20,
            check=False,
        )

    bundle_id = f"verified_tierb_{cid}"
    staged_path = proposals_dir / f"{bundle_id}.json"
    record = {
        "id": bundle_id,
        "kind": "tier_b_patch",
        "failure_class": candidate_spec.get("failure_class"),
        "source_proposal_ids": candidate_spec.get("source_proposal_ids") or [],
        "target_files": actual_touched,
        "patch_summary": candidate_spec.get("patch_summary"),
        "unified_diff": raw_diff,
        "apply_ok": apply_ok,
        "cargo_test_passed": cargo_test_passed,
        "status": status,
        "test_output_tail": test_tail,
        "staged_path": str(staged_path),
        "created_at": utc_now_iso(),
    }
    proposals_dir.mkdir(parents=True, exist_ok=True)
    atomic_write_text(staged_path, json.dumps(record, indent=2) + "\n")
    return record


# ---------------------------------------------------------------------------
# R1: 7-Day Recurrence Measurement & Automatic Rollback
# ---------------------------------------------------------------------------


def _load_signal_events(
    frontier_rows: list[dict[str, Any]],
    *,
    rsi_db_path: Path | None = None,
) -> list[tuple[float, set[str]]]:
    events: list[tuple[float, set[str]]] = []
    for row in frontier_rows:
        ts = _parse_iso_ts(row.get("ts"))
        sig = str(row.get("signal") or "").strip().lower()
        if ts is not None and sig:
            events.append((ts, {sig}))

    if rsi_db_path is not None and rsi_db_path.is_file():
        try:
            conn = sqlite3.connect(f"file:{rsi_db_path}?mode=ro", uri=True)
            cur = conn.cursor()
            cur.execute("PRAGMA table_info(turns)")
            cols = {str(r[1]).strip().lower() for r in cur.fetchall() if len(r) > 1}
            if "ts" in cols:
                sel_tags = "anomaly_tags" if "anomaly_tags" in cols else "'[]'"
                sel_outcome = "outcome_status" if "outcome_status" in cols else "''"
                cur.execute(f"SELECT ts, {sel_tags}, {sel_outcome} FROM turns")
                for raw_ts, raw_tags, raw_outcome in cur.fetchall():
                    ts = _parse_iso_ts(raw_ts)
                    if ts is None:
                        continue
                    sigs: set[str] = set()
                    if isinstance(raw_tags, str) and raw_tags.strip():
                        stripped_tags = raw_tags.strip()
                        parsed_list = None
                        if stripped_tags.startswith("["):
                            try:
                                maybe_list = json.loads(stripped_tags)
                                if isinstance(maybe_list, list):
                                    parsed_list = maybe_list
                            except json.JSONDecodeError:
                                parsed_list = None
                        if parsed_list is not None:
                            sigs.update(str(t).strip().lower() for t in parsed_list if t)
                        else:
                            sigs.update(
                                part.strip().lower()
                                for part in stripped_tags.split(",")
                                if part.strip()
                            )
                    if isinstance(raw_outcome, str) and raw_outcome.strip().lower() in ("failed", "corrected"):
                        sigs.add(f"turn_{raw_outcome.strip().lower()}")
                    events.append((ts, sigs))
            conn.close()
        except Exception:
            pass
    return events


def compute_post_apply_recurrence(
    proposals_dir: Path,
    frontier_rows: list[dict[str, Any]],
    *,
    rsi_db_path: Path | None = None,
    window_days: int = 7,
    now_epoch: float | None = None,
) -> list[dict[str, Any]]:
    """Measure whether previously applied proposals dropped failure recurrence over `window_days`.

    Counts turns, not frontier rows: the frontier queue keeps one signal per turn and never
    carries anomaly tags such as `unverified_mutation`, so on its own it reports zero
    recurrence for exactly the signals most proposals are built from.
    """
    now = now_epoch if now_epoch is not None else time.time()
    window_sec = window_days * 86400.0
    results: list[dict[str, Any]] = []
    if not proposals_dir.is_dir():
        return results
    have_db = rsi_db_path is not None and rsi_db_path.is_file()
    # Frontier rows are built from the same turns, so reading both would count a turn twice.
    events = _load_signal_events([] if have_db else frontier_rows, rsi_db_path=rsi_db_path)
    measured_from = "rsi_db" if have_db else "frontier_only"

    for p_file in sorted(proposals_dir.glob("prop_*.json")):
        try:
            prop = json.loads(p_file.read_text(encoding="utf-8"))
        except Exception:
            continue
        if not isinstance(prop, dict) or prop.get("status") != "applied":
            continue
        applied_at = prop.get("applied_at") or prop.get("updated_at")
        applied_ts = _parse_iso_ts(applied_at)
        if applied_ts is None:
            continue
        sigs = {str(s).strip().lower() for s in (prop.get("source_signals") or []) if s}
        post_turns = 0
        post_count = 0
        for ev_ts, ev_sigs in events:
            if ev_ts <= applied_ts or ev_ts > now or (now - ev_ts) > window_sec:
                continue
            post_turns += 1
            if sigs & ev_sigs:
                post_count += 1
        results.append(
            {
                "proposal_id": prop.get("id"),
                "title": prop.get("title"),
                "applied_at": applied_at,
                "pre_signal_count": int(prop.get("pre_signal_count") or prop.get("signal_count") or 0),
                "post_apply_7d_recurrence": post_count,
                "post_apply_7d_turns": post_turns,
                "measured_from": measured_from,
                # No turns since the rule was applied is "not measured yet", not "worked".
                "effective": (post_count == 0) if post_turns > 0 else None,
            }
        )
    return results


def rollback_ineffective_rules(
    *,
    proposals_dir: Path,
    pinned_path: Path,
    frontier_rows: list[dict[str, Any]],
    rsi_db_path: Path | None = None,
    rollback_min_days: int = DEFAULT_ROLLBACK_MIN_DAYS,
    now_epoch: float | None = None,
    dry_run: bool = False,
) -> list[dict[str, Any]]:
    """Roll back active pinned rules & applied proposals whose signals persist >= `rollback_min_days`."""
    now = now_epoch if now_epoch is not None else time.time()
    now_iso = datetime.fromtimestamp(now, tz=timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    events = _load_signal_events(frontier_rows, rsi_db_path=rsi_db_path)

    def _evaluate_window(applied_ts: float, sigs: set[str], pre_rate: float | None, baseline_cnt: int) -> tuple[bool, int, float | None, str]:
        post_turns = 0
        post_hits = 0
        for ev_ts, ev_sigs in events:
            if ev_ts <= applied_ts or ev_ts > now:
                continue
            post_turns += 1
            if sigs & ev_sigs:
                post_hits += 1
        if post_hits == 0:
            return False, 0, (0.0 if post_turns > 0 else None), "effective_zero_recurrence"
        post_rate = (post_hits / float(post_turns)) if post_turns > 0 else None
        threshold_cnt = max(1, int(baseline_cnt * 0.15)) if baseline_cnt > 0 else 1
        if pre_rate is not None and pre_rate > 0.0 and post_rate is not None:
            ineffective = (post_rate >= pre_rate * 0.85) or (post_hits >= threshold_cnt)
        else:
            ineffective = post_hits >= threshold_cnt
        reason = (
            f"post_7d_recurrence_persisted(post_hits={post_hits},baseline={baseline_cnt}"
            + (f",post_rate={post_rate:.3f},pre_rate={pre_rate:.3f})" if (post_rate is not None and pre_rate is not None) else ")")
        )
        return ineffective, post_hits, post_rate, reason

    rollbacks: list[dict[str, Any]] = []
    rolled_back_prop_ids: dict[str, str] = {}

    # 1. Inspect active rules in pinned_guardrails.json
    pinned_doc = load_pinned_guardrails_doc(pinned_path) if pinned_path.is_file() else None
    pinned_modified = False
    if pinned_doc is not None:
        for rule in pinned_doc.get("rules") or []:
            if not isinstance(rule, dict) or str(rule.get("status") or "").lower() != "active":
                continue
            prom_ts = _parse_iso_ts(rule.get("promoted_at"))
            if prom_ts is None:
                continue
            age_days = (now - prom_ts) / 86400.0
            if age_days < float(rollback_min_days):
                continue
            sigs = {str(s).strip().lower() for s in (rule.get("source_signals") or []) if s}
            if not sigs:
                continue
            pre_rate_raw = rule.get("pre_signal_rate")
            pre_rate = float(pre_rate_raw) if isinstance(pre_rate_raw, (int, float)) else None
            baseline_cnt = int(rule.get("baseline_signal_count") or 0)
            ineffective, post_hits, post_rate, reason = _evaluate_window(prom_ts, sigs, pre_rate, baseline_cnt)
            if ineffective:
                rule["status"] = "rolled_back"
                rule["rolled_back_at"] = now_iso
                rule["rollback_reason"] = reason
                pinned_modified = True
                pids = [str(x) for x in (rule.get("source_proposal_ids") or []) if x]
                for pid in pids:
                    rolled_back_prop_ids[pid] = reason
                rollbacks.append(
                    {
                        "target": "pinned_rule",
                        "rule_id": rule.get("id"),
                        "heading": rule.get("heading"),
                        "proposal_ids": pids,
                        "age_days": round(age_days, 2),
                        "post_signal_count": post_hits,
                        "post_signal_rate": round(post_rate, 4) if post_rate is not None else None,
                        "rolled_back_at": now_iso,
                        "reason": reason,
                    }
                )
        if pinned_modified and not dry_run:
            save_pinned_guardrails_doc(pinned_path, pinned_doc["rules"], now_iso=now_iso)

    # 2. Inspect on-disk `prop_*.json` (`status == "applied"`, including legacy Dec-9 entries)
    if proposals_dir.is_dir():
        for p_file in sorted(proposals_dir.glob("prop_*.json")):
            try:
                prop = json.loads(p_file.read_text(encoding="utf-8"))
            except Exception:
                continue
            if not isinstance(prop, dict):
                continue
            pid = str(prop.get("id") or "")
            status = str(prop.get("status") or "").lower()

            if pid in rolled_back_prop_ids and status != "rolled_back":
                prop["status"] = "rolled_back"
                prop["rolled_back_at"] = now_iso
                prop["rollback_reason"] = rolled_back_prop_ids[pid]
                prop["updated_at"] = now_iso
                if not dry_run:
                    atomic_write_text(p_file, json.dumps(prop, indent=2) + "\n")
                continue

            if status != "applied":
                continue
            applied_at = prop.get("applied_at") or prop.get("updated_at")
            applied_ts = _parse_iso_ts(applied_at)
            if applied_ts is None:
                continue
            age_days = (now - applied_ts) / 86400.0
            if age_days < float(rollback_min_days):
                continue
            sigs = {str(s).strip().lower() for s in (prop.get("source_signals") or []) if s}
            if not sigs:
                continue
            baseline_cnt = int(prop.get("pre_signal_count") or prop.get("signal_count") or 0)
            pre_rate_raw = prop.get("pre_signal_rate")
            pre_rate = float(pre_rate_raw) if isinstance(pre_rate_raw, (int, float)) else None
            ineffective, post_hits, post_rate, reason = _evaluate_window(applied_ts, sigs, pre_rate, baseline_cnt)
            if ineffective:
                prop["status"] = "rolled_back"
                prop["rolled_back_at"] = now_iso
                prop["rollback_reason"] = reason
                prop["updated_at"] = now_iso
                if not dry_run:
                    atomic_write_text(p_file, json.dumps(prop, indent=2) + "\n")
                rollbacks.append(
                    {
                        "target": "proposal",
                        "proposal_id": pid,
                        "title": prop.get("title"),
                        "age_days": round(age_days, 2),
                        "baseline_signal_count": baseline_cnt,
                        "post_signal_count": post_hits,
                        "post_signal_rate": round(post_rate, 4) if post_rate is not None else None,
                        "rolled_back_at": now_iso,
                        "reason": reason,
                    }
                )
    return rollbacks


# ---------------------------------------------------------------------------
# Fast Loop Orchestrator
# ---------------------------------------------------------------------------


def run_fast_loop(
    *,
    frontier_path: Path = DEFAULT_FRONTIER_PATH,
    proposals_dir: Path = DEFAULT_PROPOSALS_DIR,
    suite_path: Path = DEFAULT_SUITE_PATH,
    scopes_toml: Path = DEFAULT_SCOPES_TOML,
    skill_target: Path = DEFAULT_LEARNED_SKILL,
    pinned_path: Path | None = None,
    report_path: Path = DEFAULT_FAST_REPORT,
    data_dir: Path | None = None,
    config_path: Path | None = None,
    repo_dir: Path = REPO_ROOT,
    base_url: str | None = None,
    model: str | None = None,
    live_eval: bool = False,
    tir_mode: str | None = None,
    auto_promote: bool = False,
    sync_skill: bool = False,
    use_llm: bool = False,
    run_mod289: bool = False,
    mod289_limit: int | None = 12,
    mod289_manifest: Path = mod289_gate.DEFAULT_MANIFEST_PATH,
    mod289_score_script: Path = mod289_gate.DEFAULT_SCORE_SCRIPT,
    rollback_min_days: int = DEFAULT_ROLLBACK_MIN_DAYS,
    dry_run: bool = False,
    max_eval_cases: int = 32,
    modesty_bin: str | Path | None = None,
    allow_cli_prompt_spec: bool = True,
) -> dict[str, Any]:
    now_iso = utc_now_iso()

    resolved_data_dir = Path(data_dir).expanduser() if data_dir is not None else frontier_path.parent
    resolved_pinned_path = pinned_path if pinned_path is not None else (resolved_data_dir / "pinned_guardrails.json")

    cfg_defaults = rsi_endpoints.load_modesty_config(config_path=config_path, data_dir=resolved_data_dir)
    resolved_base_url = rsi_endpoints.normalize_root_url(base_url) or cfg_defaults["base_url"]
    resolved_model = (model or "").strip() or cfg_defaults["model"]

    # 0. Enforce 7-day recurrence rollback on active pinned rules & applied proposals first
    frontier_rows = _load_jsonl(frontier_path)
    rsi_db_path = resolved_data_dir / "rsi.db"
    rollbacks = rollback_ineffective_rules(
        proposals_dir=proposals_dir,
        pinned_path=resolved_pinned_path,
        frontier_rows=frontier_rows,
        rsi_db_path=rsi_db_path if rsi_db_path.is_file() else None,
        rollback_min_days=rollback_min_days,
        dry_run=dry_run,
    )

    # 1. Refresh synthesized eval suite (including auto-discovered sleep_merged_*.jsonl)
    cases, synth_stats = synthesize_eval_suite(
        frontier_path=frontier_path,
        data_dir=resolved_data_dir,
        proposals_dir=proposals_dir,
        scopes_toml=scopes_toml,
        existing_suite_path=suite_path,
        max_cases=max(max_eval_cases, 40),
    )
    if not dry_run:
        atomic_write_text(suite_path, "".join(json.dumps(c, ensure_ascii=False) + "\n" for c in cases))

    # 2. Load active proposals
    proposals: list[dict[str, Any]] = []
    if proposals_dir.is_dir():
        for p_file in sorted(proposals_dir.glob("prop_*.json")):
            try:
                obj = json.loads(p_file.read_text(encoding="utf-8"))
                if isinstance(obj, dict):
                    proposals.append(obj)
            except Exception:
                continue
    if str(tir_mode or "").strip().lower() in ("off", "false", "none", "disabled"):
        # With TIR off, "the agent did not use TIR" is not a failure to write a rule for.
        proposals = [
            p
            for p in proposals
            if "tir_bypass_burst" not in {str(s).strip().lower() for s in (p.get("source_signals") or [])}
            and not str(p.get("signature") or "").strip().lower().startswith("tir_bypass_burst")
        ]
    proposals.sort(key=lambda p: (-int(p.get("signal_count") or 0), str(p.get("id") or "")))

    # 3. Synthesize Tier-A pinned guardrails + Tier-B structured specs
    pinned_doc = load_pinned_guardrails_doc(resolved_pinned_path)
    existing_pinned_rules = prune_expired_tier_a_rules(pinned_doc.get("rules") or [])
    existing_skill = skill_target.read_text(encoding="utf-8") if skill_target.exists() else ""

    cand_rules, targeted = synthesize_tier_a_rules(
        proposals,
        existing_skill=existing_skill,
        existing_rules=existing_pinned_rules,
        base_url=resolved_base_url,
        model=resolved_model,
        use_llm=use_llm,
        include_rust_enforced=False,
    )
    tier_b_specs = synthesize_tier_b_candidates(proposals, repo_dir=repo_dir)

    pinned_cand_rules = select_pinned_candidate_rules(cand_rules)
    candidate_pinned_block = pack_pinned_guardrails_block(pinned_cand_rules) or ""
    active_pinned_block = pack_pinned_guardrails_block(existing_pinned_rules)

    candidate_skill, _ = _synthesize_skill_rules_from_proposals(
        proposals,
        existing_skill=existing_skill,
        include_frontmatter=(skill_target.name == "SKILL.md"),
        base_url=resolved_base_url,
        model=resolved_model,
        use_llm=use_llm,
    )
    diff_lines = list(
        difflib.unified_diff(
            existing_skill.splitlines(keepends=True),
            candidate_skill.splitlines(keepends=True),
            fromfile=f"a/{skill_target.name}",
            tofile=f"b/{skill_target.name}",
        )
    )
    unified_diff = "".join(diff_lines)
    has_patch = bool(candidate_pinned_block.strip()) and (
        candidate_pinned_block != (active_pinned_block or "") or bool(unified_diff.strip())
    )

    # 4. Resolve Modesty's real frozen system prompt (WITHOUT pinned guardrails) + tools
    prompt_spec = resolve_modesty_prompt_spec(
        data_dir=resolved_data_dir,
        config_path=config_path,
        model=resolved_model,
        without_pinned_guardrails=True,
        modesty_bin=modesty_bin,
        allow_cli=allow_cli_prompt_spec,
    )
    base_system_prompt = str(prompt_spec.get("base_system_prompt") or "")
    tools = prompt_spec.get("tools") if isinstance(prompt_spec.get("tools"), list) else []

    eval_slice = cases[:max_eval_cases]
    gate_result: dict[str, Any] = {
        "mode": "live_ab" if live_eval else "offline_preflight",
        "prompt_spec_source": prompt_spec.get("source"),
        "tools_count": len(tools),
        "eval_cases": len(eval_slice),
        "pinned_est_tokens": estimate_pinned_tokens(candidate_pinned_block) if candidate_pinned_block else 0,
        "accepted": False,
        "reason": "no_new_patch_needed" if not has_patch else "offline_preflight_only",
    }

    mod289_result: dict[str, Any] | None = None
    if has_patch and live_eval:
        # Exact A/B prompt parity: same base_system_prompt + same runtime insertion position, zero duplicate headers
        base_prompt = inject_pinned_guardrails_block(base_system_prompt, active_pinned_block)
        cand_prompt = inject_pinned_guardrails_block(base_system_prompt, candidate_pinned_block)

        base_res = evaluate_suite_against_endpoint(
            eval_slice,
            base_url=resolved_base_url,
            model=resolved_model,
            system_prompt=base_prompt,
            tools=tools,
        )
        cand_res = evaluate_suite_against_endpoint(
            eval_slice,
            base_url=resolved_base_url,
            model=resolved_model,
            system_prompt=cand_prompt,
            tools=tools,
        )
        pinned_regressed = cand_res["pinned_passed"] < base_res["pinned_passed"]
        rep_regressed = cand_res["rep_loops"] > base_res["rep_loops"]
        http_broken = cand_res["http_errors"] > 0 or base_res["http_errors"] > 0
        improved = (cand_res["accuracy"] > base_res["accuracy"]) or (
            cand_res["accuracy"] >= base_res["accuracy"]
            and cand_res["mean_score"] > base_res["mean_score"]
        )

        mod289_ok = True
        if run_mod289 and (not pinned_regressed) and (not rep_regressed) and (not http_broken) and improved:
            mod289_result = mod289_gate.run_mod289_gate(
                manifest_path=mod289_manifest,
                score_script=mod289_score_script,
                ledger_path=resolved_data_dir / "mod289_fast_loop_ledger.csv",
                split="held_out",
                limit=mod289_limit,
                control_url=resolved_base_url,
                candidate_url=resolved_base_url,
                control_model=resolved_model,
                candidate_model=resolved_model,
                control_system_prompt=base_prompt,
                candidate_system_prompt=cand_prompt,
                tools=tools,
            )
            mod289_ok = bool(mod289_result.get("passed"))

        accepted = (not pinned_regressed) and (not rep_regressed) and (not http_broken) and improved and mod289_ok
        delta_acc = round(cand_res["accuracy"] - base_res["accuracy"], 4)
        delta_score = round(cand_res["mean_score"] - base_res["mean_score"], 4)
        gate_result.update(
            {
                "baseline": {k: v for k, v in base_res.items() if k != "rows"},
                "candidate": {k: v for k, v in cand_res.items() if k != "rows"},
                "delta_accuracy": delta_acc,
                "delta_mean_score": delta_score,
                "pinned_regressed": pinned_regressed,
                "rep_regressed": rep_regressed,
                "mod289": mod289_result,
                "accepted": accepted,
                "reason": (
                    "accepted_strict_gain"
                    if accepted
                    else (
                        "http_error"
                        if http_broken
                        else (
                            "pinned_regression"
                            if pinned_regressed
                            else (
                                "rep_loop_regression"
                                if rep_regressed
                                else ("mod289_regression" if not mod289_ok else "no_measurable_gain")
                            )
                        )
                    )
                ),
            }
        )
    elif has_patch and not live_eval:
        gate_result["accepted"] = False
        gate_result["reason"] = "staged_for_live_ab_gate"

    # 5. Auto-promote pinned_guardrails.json + mark targeted proposals applied when live A/B passes
    promoted = False
    should_promote = (live_eval or auto_promote) and bool(gate_result.get("accepted")) and not dry_run
    if should_promote and pinned_cand_rules:
        total_frontier = max(1, len(frontier_rows))
        delta_val = float(gate_result.get("delta_accuracy") or gate_result.get("delta_mean_score") or 0.0)
        promoted_rules: list[dict[str, Any]] = []
        targeted_ids = {str(p.get("id") or "") for p in targeted}
        existing_active_by_id = {
            str(er.get("id") or ""): er
            for er in existing_pinned_rules
            if isinstance(er, dict) and str(er.get("status") or "").lower() == "active" and er.get("id")
        }
        existing_active_by_key = {
            str(er.get("key") or ""): er
            for er in existing_pinned_rules
            if isinstance(er, dict) and str(er.get("status") or "").lower() == "active" and er.get("key")
        }
        seen_rule_ids: set[str] = set()
        for r in pinned_cand_rules:
            r_copy = dict(r)
            prev_active = existing_active_by_id.get(str(r_copy.get("id") or "")) or existing_active_by_key.get(
                str(r_copy.get("key") or "")
            )
            r_copy["status"] = "active"
            if prev_active and str(prev_active.get("promoted_at") or "").strip():
                r_copy["promoted_at"] = str(prev_active["promoted_at"])
            else:
                r_copy["promoted_at"] = now_iso
            r_copy["last_eval_delta"] = max(float(r_copy.get("last_eval_delta") or 0.0), delta_val)
            base_cnt = int(r_copy.get("baseline_signal_count") or 0)
            if r_copy.get("pre_signal_rate") is None and base_cnt > 0:
                r_copy["pre_signal_rate"] = round(min(1.0, base_cnt / float(total_frontier)), 4)
            promoted_rules.append(r_copy)
            if r_copy.get("id"):
                seen_rule_ids.add(str(r_copy["id"]))

        for hist_rule in existing_pinned_rules:
            if not isinstance(hist_rule, dict):
                continue
            st = str(hist_rule.get("status") or "").lower()
            hid = str(hist_rule.get("id") or "")
            if st in ("rolled_back", "expired") and (not hid or hid not in seen_rule_ids):
                promoted_rules.append(dict(hist_rule))
                if hid:
                    seen_rule_ids.add(hid)

        save_pinned_guardrails_doc(resolved_pinned_path, promoted_rules, now_iso=now_iso)
        if sync_skill:
            atomic_write_text(skill_target, candidate_skill)

        # Mark targeted proposals as applied on disk
        if proposals_dir.is_dir():
            for p_file in sorted(proposals_dir.glob("prop_*.json")):
                try:
                    prop = json.loads(p_file.read_text(encoding="utf-8"))
                except Exception:
                    continue
                if not isinstance(prop, dict) or str(prop.get("id") or "") not in targeted_ids:
                    continue
                prop["status"] = "applied"
                prop["applied_at"] = now_iso
                prop["pre_signal_count"] = int(prop.get("signal_count") or 0)
                prop["updated_at"] = now_iso
                atomic_write_text(p_file, json.dumps(prop, indent=2) + "\n")
        promoted = True

    # 6. Stage verified candidate bundle in proposals_dir
    candidate_bundle_path: str | None = None
    if has_patch and not dry_run:
        bundle_id = "verified_" + hashlib.sha256((unified_diff or candidate_pinned_block).encode("utf-8")).hexdigest()[:12]
        bundle = {
            "id": bundle_id,
            "kind": "skill_routing_patch",
            "title": f"Verified RSI Skill Guardrails ({len(targeted)} failure classes)",
            "target_path": str(skill_target),
            "pinned_guardrails_path": str(resolved_pinned_path),
            "status": "applied" if promoted else ("verified_candidate" if gate_result.get("accepted") else "pending_gate"),
            "targeted_proposal_ids": [p.get("id") for p in targeted],
            "unified_diff": unified_diff,
            "candidate_content": candidate_skill,
            "candidate_pinned_block": candidate_pinned_block,
            "tier_b_specs": tier_b_specs,
            "gate": gate_result,
            "created_at": now_iso,
        }
        b_path = proposals_dir / f"{bundle_id}.json"
        atomic_write_text(b_path, json.dumps(bundle, indent=2) + "\n")
        candidate_bundle_path = str(b_path)

    recurrence = compute_post_apply_recurrence(
        proposals_dir,
        frontier_rows,
        rsi_db_path=rsi_db_path if rsi_db_path.is_file() else None,
    )

    report = {
        "timestamp": now_iso,
        "dry_run": dry_run,
        "promoted": promoted,
        "pinned_guardrails_path": str(resolved_pinned_path),
        "eval_synth": synth_stats,
        "proposals_scanned": len(proposals),
        "targeted_proposals": [p.get("id") for p in targeted],
        "tier_b_candidates_count": len(tier_b_specs),
        "tier_b_candidates": tier_b_specs,
        "has_candidate_patch": has_patch,
        "candidate_bundle_path": candidate_bundle_path,
        "gate": gate_result,
        "post_apply_recurrence_7d": recurrence,
        "rollbacks": rollbacks,
    }
    if not dry_run:
        atomic_write_text(report_path, json.dumps(report, indent=2) + "\n")
    return report


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Modesty RSI v2 Fast Loop (harness/skill/prompt eval & gating).")
    ap.add_argument("--frontier", type=Path, default=DEFAULT_FRONTIER_PATH)
    ap.add_argument("--proposals-dir", type=Path, default=DEFAULT_PROPOSALS_DIR)
    ap.add_argument("--suite", type=Path, default=DEFAULT_SUITE_PATH)
    ap.add_argument("--scopes-toml", type=Path, default=DEFAULT_SCOPES_TOML)
    ap.add_argument("--skill-target", type=Path, default=DEFAULT_LEARNED_SKILL)
    ap.add_argument("--pinned-path", type=Path, default=None)
    ap.add_argument("--report", type=Path, default=DEFAULT_FAST_REPORT)
    ap.add_argument("--data-dir", type=Path, default=None)
    ap.add_argument("--config", type=Path, default=None)
    ap.add_argument("--repo-dir", type=Path, default=REPO_ROOT)
    ap.add_argument("--base-url", default=None)
    ap.add_argument("--model", default=None)
    ap.add_argument("--tir-mode", default=None, help="config.toml tir_mode; when 'off', TIR-bypass proposals are skipped")
    ap.add_argument("--live-eval", action="store_true", help="Run live before/after A/B eval against Barbatos")
    ap.add_argument("--auto-promote", action="store_true", help="Promote pinned_guardrails.json when gates pass")
    ap.add_argument("--sync-skill", action="store_true", help="Mirror promoted guardrails to SKILL.md")
    ap.add_argument("--use-llm", action="store_true", help="Use endpoint LLM to synthesize Tier-A rules")
    ap.add_argument("--run-mod289", action="store_true", help="Run MOD-289 paired qualification gate during live A/B")
    ap.add_argument("--mod289-limit", type=int, default=12)
    ap.add_argument("--rollback-min-days", type=int, default=DEFAULT_ROLLBACK_MIN_DAYS)
    ap.add_argument("--max-eval-cases", type=int, default=32)
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args(argv)

    rep = run_fast_loop(
        frontier_path=args.frontier,
        proposals_dir=args.proposals_dir,
        suite_path=args.suite,
        scopes_toml=args.scopes_toml,
        skill_target=args.skill_target,
        pinned_path=args.pinned_path,
        report_path=args.report,
        data_dir=args.data_dir,
        config_path=args.config,
        repo_dir=args.repo_dir,
        base_url=args.base_url,
        model=args.model,
        live_eval=args.live_eval,
        tir_mode=args.tir_mode,
        auto_promote=args.auto_promote,
        sync_skill=args.sync_skill,
        use_llm=args.use_llm,
        run_mod289=args.run_mod289,
        mod289_limit=args.mod289_limit,
        rollback_min_days=args.rollback_min_days,
        dry_run=args.dry_run,
        max_eval_cases=args.max_eval_cases,
    )
    if args.json:
        print(json.dumps(rep, indent=2))
    else:
        g = rep["gate"]
        print(
            f"[rsi-fast-loop] eval_cases={g['eval_cases']} targeted={len(rep['targeted_proposals'])} "
            f"has_patch={rep['has_candidate_patch']} mode={g['mode']} accepted={g['accepted']} "
            f"promoted={rep['promoted']} rollbacks={len(rep['rollbacks'])} reason={g['reason']}"
        )
        if rep.get("candidate_bundle_path"):
            print(f"  staged bundle -> {rep['candidate_bundle_path']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
