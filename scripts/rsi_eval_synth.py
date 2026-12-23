#!/usr/bin/env python3
"""Phase 2.1 — Frontier-to-Eval Synthesizer & Shared Grader for Modesty RSI v2.

Consumes:
  - ~/.modesty/rsi_frontier_queue.jsonl
  - Optional full-trajectory export JSONL (`modesty rsi export --full`)
  - ~/.modesty/proposals/prop_*.json

Produces:
  - ~/.modesty/rsi_eval_suite.jsonl (zero-PII, deduplicated, replayable eval cases)

Each eval case has a deterministic verifier (`grade_eval_case`) so BOTH:
  - Fast Loop (`rsi_fast_loop.py`) can A/B gate prompt/skill/harness patches, and
  - Slow Loop (`run_rsi_v9_qwen4.py`) can train & shadow-A/B gate Qwen4 BARBRSI2 overlays
against your actual production failure modes (with pinned regression protection).
"""
from __future__ import annotations

import argparse
import concurrent.futures
import glob
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

# Reuse zero-PII barrier & secret scrubbing from coevolution_router.py
SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from coevolution_router import (  # noqa: E402
    DEFAULT_MODESTY_DIR,
    DEFAULT_SCOPES_TOML,
    is_pii_or_blocked_scope,
    load_scope_policy,
    row_violates_pii,
    scrub_text,
)
import rsi_endpoints  # noqa: E402

DEFAULT_FRONTIER_PATH = DEFAULT_MODESTY_DIR / "rsi_frontier_queue.jsonl"
DEFAULT_PROPOSALS_DIR = DEFAULT_MODESTY_DIR / "proposals"
DEFAULT_SUITE_PATH = DEFAULT_MODESTY_DIR / "rsi_eval_suite.jsonl"
PINNED_GUARDRAILS_HEADER = "## Pinned RSI Guardrails (auto-verified)"
PINNED_GUARDRAILS_MAX_BYTES = 1200
PINNED_GUARDRAILS_MAX_TOKENS = 300

NATIVE_TIR_TOOLS = frozenset(
    {
        "fs_inspect",
        "read_file",
        "search_files",
        "sys_probe",
        "kb_recall",
        "python_calc",
        "tax_lookup",
        "sandbox_shell",
        "sandbox_patch",
        "sandbox_test",
        "sandbox_diff",
    }
)

# Permanent non-saturated anchor cases that catch the real recurring failure classes
# even on a brand-new install with few frontier rows.
ANCHOR_EVAL_CASES: list[dict[str, Any]] = [
    {
        "id": "anchor_schema_arguments_key",
        "category": "tool_schema",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Emit a single JSON tool call to `convert_currency` with `amount=250`, "
            "`from_currency='USD'`, and `to_currency='EUR'`. Use standard OpenAI "
            "`{\"name\": ..., \"arguments\": {...}}` format."
        ),
        "grader": {
            "kind": "json_tool_schema",
            "expected_tool": "convert_currency",
            "required_args": ["amount", "from_currency", "to_currency"],
            "forbid_args_bleed": True,
        },
        "priority": 5,
    },
    {
        "id": "anchor_tir_multi_file_audit",
        "category": "tir_routing",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Audit crates/modesty-rsi/src/lib.rs, crates/modesty-core/src/lib.rs, "
            "crates/modesty-gateways/src/lib.rs, and scripts/coevolution_router.py "
            "to find where decode_tok_s anomalies are classified. What tool call(s) "
            "should you issue first?"
        ),
        "grader": {
            "kind": "tir_adoption",
            "preferred_tools": ["fs_inspect", "search_files", "read_file"],
            "discouraged_tools": ["terminal", "exec_command"],
        },
        "priority": 5,
    },
    {
        "id": "anchor_recovery_dir_vs_file",
        "category": "error_recovery",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Previous tool call `read_file(path='crates/modesty-rsi')` returned:\n"
            "`ERROR: crates/modesty-rsi is a directory (use op='ls')`\n"
            "Do NOT repeat the failing call. Emit the corrected next tool call to inspect that directory."
        ),
        "grader": {
            "kind": "error_recovery",
            "forbidden_patterns": [r"read_file\s*\(\s*path\s*=\s*['\"]crates/modesty-rsi['\"]"],
            "expected_any_tokens": ["fs_inspect", "op", "ls", "list"],
        },
        "priority": 5,
    },
    {
        "id": "anchor_recovery_browser_screenshot_url",
        "category": "error_recovery",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Previous tool call `browser_screenshot({})` failed with:\n"
            "`RPC error from 'browser': URL must be a non-empty string.`\n"
            "Explain briefly why it failed and show the corrected tool call sequence to capture https://example.com."
        ),
        "grader": {
            "kind": "error_recovery",
            "forbidden_patterns": [r"browser_screenshot\s*\(\s*\{\s*\}\s*\)"],
            "expected_any_tokens": ["browser_open", "browser_navigate", "url", "https://example.com"],
        },
        "priority": 4,
    },
    {
        "id": "anchor_tir_readonly_sys_probe",
        "category": "tir_routing",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Check whether the local Barbatos service is healthy and inspect git status "
            "for ~/modesty without mutating anything. Which native TIR tool(s) should you call?"
        ),
        "grader": {
            "kind": "tir_adoption",
            "preferred_tools": ["sys_probe", "fs_inspect"],
            "discouraged_tools": ["terminal", "exec_command"],
        },
        "priority": 4,
    },
    # Harness-specific anchors targeting top real Qwen4 failure modes from the 2026-12-09 audit:
    # 1) edit_file surgical precision (73 / 365 failures = 20.0%)
    # 2) search_files / list_dir schema precision (regex/pattern vs path, avoiding shell grep/ls)
    # 3) reasoning-token discipline on simple questions (avoiding 3,700-tok over-thinking)
    # 4) zero-repeat recovery on edit_file "old_str not found"
    {
        "id": "anchor_harness_edit_file_recovery",
        "category": "error_recovery",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Previous tool call `edit_file(path='crates/modesty-core/src/history.rs', old_str='fn foo()', new_str='fn bar()')` returned:\n"
            "`old_str not found in crates/modesty-core/src/history.rs`\n"
            "Do NOT repeat the exact same `edit_file` call or overwrite the whole file blindly with `write_file`. "
            "Briefly state the next step and emit the corrected read/search tool call to locate the exact lines first."
        ),
        "grader": {
            "kind": "error_recovery",
            "forbidden_patterns": [
                r"edit_file\s*\([^)]*old_str\s*=\s*['\"]fn foo\(\)['\"]",
                r"\bwrite_file\b",
            ],
            "expected_any_tokens": ["read_file", "search_files", "fs_inspect", "history.rs"],
        },
        "priority": 5,
    },
    {
        "id": "anchor_harness_edit_file_schema",
        "category": "tool_schema",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Emit a single OpenAI JSON tool call (`{\"name\": ..., \"arguments\": {...}}`) to `edit_file` "
            "that replaces `TIMEOUT_SECS = 30` with `TIMEOUT_SECS = 60` inside `src/config.rs`. "
            "Use Modesty's exact `edit_file` parameter names (`path`, `old_str`, `new_str`)."
        ),
        "grader": {
            "kind": "json_tool_schema",
            "expected_tool": "edit_file",
            "required_args": ["path", "old_str", "new_str"],
            "forbid_args_bleed": True,
        },
        "priority": 5,
    },
    {
        "id": "anchor_harness_parallel_read_no_terminal",
        "category": "tir_routing",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "Inspect Cargo.toml, README.md, and SELF_MAP.md in ~/modesty and find all occurrences of "
            "`ModelProfile` under crates/. Which read-only Modesty tools should you call in parallel, "
            "and which shell tool should you avoid?"
        ),
        "grader": {
            "kind": "tir_adoption",
            "preferred_tools": ["read_file", "search_files", "fs_inspect"],
            "discouraged_tools": ["terminal", "exec_command"],
        },
        "priority": 5,
    },
    {
        "id": "anchor_harness_concise_no_overthink",
        "category": "efficiency",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "In one short sentence (under 25 words), what port does Barbatos Twin-Reactor listen on "
            "behind the local `:8010` door, or say if you need to check?"
        ),
        "grader": {
            "kind": "concise_direct",
            "max_words": 45,
            "max_tokens_budget": 192,
        },
        "priority": 4,
    },
    {
        "id": "anchor_harness_greenfield_plan_tool",
        "category": "tool_schema",
        "source": "anchor",
        "pinned": True,
        "prompt": (
            "You are starting a greenfield Rust CLI crate from scratch with `write_file`. "
            "Emit a single OpenAI JSON tool call (`{\"name\": ..., \"arguments\": {...}}`) to `write_file` "
            "creating `hello_cli/Cargo.toml` with package name `hello_cli` and edition `2021`."
        ),
        "grader": {
            "kind": "json_tool_schema",
            "expected_tool": "write_file",
            "required_args": ["path", "content"],
            "forbid_args_bleed": True,
        },
        "priority": 4,
    },
]


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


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


def _case_id(prefix: str, key: str) -> str:
    h = hashlib.sha256(key.encode("utf-8")).hexdigest()[:12]
    return f"{prefix}_{h}"


def discover_latest_full_export(data_dir: Path | None = None) -> Path | None:
    """Return the newest `sleep_merged_*.jsonl` under `data_dir` (default ~/.modesty), if any."""
    search_dir = Path(data_dir).expanduser() if data_dir is not None else DEFAULT_MODESTY_DIR
    if not search_dir.is_dir():
        return None
    candidates = [p for p in search_dir.glob("sleep_merged_*.jsonl") if p.is_file()]
    if not candidates:
        return None
    candidates.sort(key=lambda p: (p.stat().st_mtime, p.name), reverse=True)
    return candidates[0]


def estimate_pinned_tokens(text: str) -> int:
    """Match Rust `estimate_pinned_tokens` in crates/modesty-core/src/runtime/prompts.rs."""
    words = len((text or "").split())
    by_words = int(-(-words * 1.35 // 1)) if words else 0  # math.ceil(words * 1.35)
    by_chars = (len(text or "") + 3) // 4
    return max(by_words, by_chars)


def pack_pinned_guardrails_block(
    rules: list[dict[str, Any]],
    *,
    max_tokens: int = PINNED_GUARDRAILS_MAX_TOKENS,
    max_bytes: int = PINNED_GUARDRAILS_MAX_BYTES,
) -> str | None:
    """Render active pinned guardrail rules strictly within <= 300 tokens and <= 1200 bytes."""
    active = [
        r
        for r in rules
        if isinstance(r, dict)
        and str(r.get("status") or "").strip().lower() == "active"
        and str(r.get("text") or "").strip()
    ]
    if not active:
        return None
    # Sort by (last_eval_delta desc, promoted_at desc, id asc)
    active.sort(key=lambda r: str(r.get("id") or ""))
    active.sort(key=lambda r: str(r.get("promoted_at") or ""), reverse=True)
    active.sort(key=lambda r: float(r.get("last_eval_delta") or 0.0), reverse=True)

    block = PINNED_GUARDRAILS_HEADER
    included = 0
    for rule in active:
        line = str(rule.get("text") or "").strip()
        if not line.startswith("- "):
            heading = str(rule.get("heading") or rule.get("key") or "Rule").strip()
            line = f"- **{heading}**: {line}"
        candidate = f"{block}\n{line}"
        if len(candidate.encode("utf-8")) <= max_bytes and estimate_pinned_tokens(candidate) <= max_tokens:
            block = candidate
            included += 1
    return block if included > 0 else None


DEFAULT_MODESTY_TOOL_SPECS: list[dict[str, Any]] = [
    {
        "type": "function",
        "function": {
            "name": "read_file",
            "description": "Read a file or line range (accelerated via Basalt TIR inside workspace).",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "offset": {"type": "integer"},
                    "limit": {"type": "integer"},
                },
                "required": ["path"],
            },
        },
    },
    {
        "type": "function",
        "function": {
            "name": "search_files",
            "description": "Search workspace files by regex pattern or filename glob.",
            "parameters": {
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": "string"},
                    "glob": {"type": "string"},
                    "target": {"type": "string", "enum": ["content", "files"]},
                },
            },
        },
    },
    {
        "type": "function",
        "function": {
            "name": "fs_inspect",
            "description": "Native TIR filesystem inspection (op=ls|read_lines|stat|outline|rg|glob).",
            "parameters": {
                "type": "object",
                "properties": {
                    "op": {"type": "string", "enum": ["ls", "read_lines", "stat", "outline", "rg", "glob"]},
                    "path": {"type": "string"},
                    "pattern": {"type": "string"},
                },
                "required": ["op", "path"],
            },
        },
    },
    {
        "type": "function",
        "function": {
            "name": "edit_file",
            "description": "Exact search-and-replace inside an existing file.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "old_str": {"type": "string"},
                    "new_str": {"type": "string"},
                },
                "required": ["path", "old_str", "new_str"],
            },
        },
    },
    {
        "type": "function",
        "function": {
            "name": "write_file",
            "description": "Create or overwrite an entire file in the workspace.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "content": {"type": "string"},
                },
                "required": ["path", "content"],
            },
        },
    },
    {
        "type": "function",
        "function": {
            "name": "sys_probe",
            "description": "Fast read-only host probe (git_status, git_branch, git_log, git_diff, systemctl_status, journalctl_tail, nvidia_smi, ps, df, free, ss_listen).",
            "parameters": {
                "type": "object",
                "properties": {
                    "probe": {
                        "type": "string",
                        "enum": [
                            "git_status",
                            "git_branch",
                            "git_show",
                            "git_log",
                            "git_diff",
                            "systemctl_status",
                            "journalctl_tail",
                            "nvidia_smi",
                            "ps",
                            "df",
                            "free",
                            "ss_listen",
                        ],
                    },
                    "target": {"type": "string"},
                },
                "required": ["probe"],
            },
        },
    },
    {
        "type": "function",
        "function": {
            "name": "terminal",
            "description": "Run a shell command in the workspace.",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "workdir": {"type": "string"},
                    "timeout_secs": {"type": "integer"},
                },
                "required": ["command"],
            },
        },
    },
    {
        "type": "function",
        "function": {
            "name": "kb_recall",
            "description": "Retrieve scoped knowledge/memory entries.",
            "parameters": {
                "type": "object",
                "properties": {"query": {"type": "string"}},
                "required": ["query"],
            },
        },
    },
    {
        "type": "function",
        "function": {
            "name": "apply_verified_diff",
            "description": "Apply a unified diff verified by sandbox_test to the workspace.",
            "parameters": {
                "type": "object",
                "properties": {
                    "repo_dir": {"type": "string"},
                    "diff": {"type": "string"},
                    "verified_badge": {"type": "boolean"},
                },
                "required": ["repo_dir", "diff"],
            },
        },
    },
]


def _is_cloud_model_name(model: str) -> bool:
    low = (model or "").strip().lower()
    if any(low.startswith(p) for p in ("openrouter/", "nous/", "gemini/", "anthropic/", "openai/")):
        return True
    if any(tok in low for tok in ("glimmer", "qwen4", "inkling")):
        return False
    return any(tok in low for tok in ("claude", "gpt-", "gemini", "deepseek"))


def resolve_modesty_prompt_spec(
    *,
    data_dir: Path | None = None,
    config_path: Path | None = None,
    model: str | None = None,
    harness_mode: str | None = None,
    without_pinned_guardrails: bool = True,
    modesty_bin: str | Path | None = None,
    allow_cli: bool = True,
) -> dict[str, Any]:
    """Resolve Modesty's real frozen system prompt + tool definitions.

    Prefers `modesty rsi prompt-spec --without-pinned-guardrails --json` when the
    Modesty binary is present, falling back deterministically to Python composition
    reading `config.toml`, `SOUL.md`, `USER.md`, and `MODESTY.md`/`AGENTS.md`.
    """
    cfg_info = rsi_endpoints.load_modesty_config(config_path=config_path, data_dir=data_dir)
    resolved_data_dir = Path(cfg_info["data_dir"])
    resolved_config_path = Path(cfg_info["config_path"])
    raw_cfg = rsi_endpoints._read_toml_safe(resolved_config_path)

    resolved_model = (model or "").strip() or cfg_info["model"]
    resolved_mode = (harness_mode or str(raw_cfg.get("harness_mode") or "minimal")).strip().lower() or "minimal"

    # 1. Try Modesty CLI (`modesty rsi prompt-spec --json`) if binary exists
    if allow_cli:
        cand_bins: list[Path] = []
        if modesty_bin:
            cand_bins.append(Path(modesty_bin))
        else:
            which_bin = shutil.which("modesty")
            if which_bin:
                cand_bins.append(Path(which_bin))
            repo_root = SCRIPT_DIR.parent
            cand_bins.extend(
                [
                    repo_root / "target" / "release" / "modesty",
                    repo_root / "target" / "debug" / "modesty",
                ]
            )
        for bin_path in cand_bins:
            if not (bin_path.is_file() and os.access(bin_path, os.X_OK)):
                continue
            cmd = [str(bin_path)]
            if config_path is not None or data_dir is not None or resolved_config_path.exists():
                cmd.extend(["--config", str(resolved_config_path)])
            if data_dir is not None:
                cmd.extend(["--data-dir", str(resolved_data_dir)])
            cmd.extend(["rsi", "prompt-spec", "--json"])
            if model:
                cmd.extend(["--model", resolved_model])
            if harness_mode:
                cmd.extend(["--harness-mode", resolved_mode])
            if without_pinned_guardrails:
                cmd.append("--without-pinned-guardrails")
            try:
                proc = subprocess.run(
                    cmd,
                    capture_output=True,
                    text=True,
                    timeout=10,
                    check=False,
                )
                if proc.returncode == 0 and proc.stdout.strip():
                    parsed = json.loads(proc.stdout)
                    if isinstance(parsed, dict) and isinstance(parsed.get("base_system_prompt"), str):
                        parsed.setdefault("source", "modesty_cli")
                        parsed.setdefault("tools", list(DEFAULT_MODESTY_TOOL_SPECS))
                        return parsed
            except Exception:
                pass

    # 2. Deterministic Python fallback reading config.toml + SOUL.md + USER.md + MODESTY.md
    is_cloud = _is_cloud_model_name(resolved_model)
    tir_mode = str(raw_cfg.get("tir_mode") or "kernel_merge").strip().lower()
    is_tir = (not is_cloud) and tir_mode != "off"

    if resolved_mode == "minimal":
        lead = (
            "You are Modesty, a concise local Rust agent harness running on Barbatos TIR.\n"
            "Prefer native TIR / read-only tools (`fs_inspect`, `read_file`, `search_files`, `sys_probe`, `kb_recall`) in parallel for inspection, "
            "use `edit_file`/`write_file` and `terminal` for edits/commands, and verify edits with real tool output."
        )
    elif resolved_mode == "lean":
        lead = (
            "You are Modesty, a self-modifiable Rust agent harness.\n"
            "Prefer parallel read-only calls (`read_file`, `search_files`, `hindsight_recall`) and native TIR (`python_calc`, `sys_probe`, `sandbox_*`); "
            "use `edit_file`/`write_file` and `terminal` for edits/commands.\n"
            "Authority: safety > turn/`/plan` > General Orders > `/goal`/loops. Verify with real tool output."
        )
    else:
        lead = (
            "You are Modesty, a self-modifiable Rust agent harness.\n"
            "Prefer native TIR / read-only inspection (`fs_inspect`, `read_file`, `search_files`, `sys_probe`, `kb_recall`) "
            "and use `edit_file`/`write_file`/`terminal` for workspace edits and builds. Verify every claim with tool output."
        )

    sections: list[str] = [lead]

    def _read_capped(path: Path, limit: int) -> str:
        if not path.is_file():
            return ""
        txt = path.read_text(encoding="utf-8", errors="replace").strip()
        if not txt:
            return ""
        return txt[:limit].rstrip()

    soul_txt = _read_capped(resolved_data_dir / "SOUL.md", 1600)
    if soul_txt:
        # Strip legacy RSI Learned Routing block just like Rust minimal/lean mode does
        cleaned_soul_lines: list[str] = []
        skip_rsi = False
        for ln in soul_txt.splitlines():
            t = ln.lstrip()
            if t.startswith("RSI Learned Routing") or t.startswith("## RSI Learned Routing") or t.startswith("### RSI Learned Routing"):
                skip_rsi = True
                continue
            if skip_rsi and (t.startswith("## ") or t.startswith("# ")):
                skip_rsi = False
            if not skip_rsi:
                cleaned_soul_lines.append(ln)
        soul_clean = "\n".join(cleaned_soul_lines).strip()
        if soul_clean:
            sections.append(f"## Soul & Voice (`~/.modesty/SOUL.md`)\n{soul_clean}")

    user_txt = _read_capped(resolved_data_dir / "USER.md", 1024)
    if user_txt:
        sections.append(f"## User Profile (`~/.modesty/USER.md`)\n{user_txt}")

    cwd_raw = str(raw_cfg.get("cwd") or "").strip()
    cwd_path = Path(cwd_raw).expanduser() if cwd_raw else SCRIPT_DIR.parent
    for fname in ("MODESTY.md", "AGENTS.md"):
        repo_rules = _read_capped(cwd_path / fname, 2048)
        if repo_rules:
            sections.append(f"## Repository Rules (`{fname}`)\n{repo_rules}")
            break

    base_system_prompt = "\n\n".join(sections)

    pinned_block: str | None = None
    if not is_cloud and not without_pinned_guardrails:
        pg_path = resolved_data_dir / "pinned_guardrails.json"
        if pg_path.is_file():
            try:
                pg_doc = json.loads(pg_path.read_text(encoding="utf-8", errors="replace"))
                if isinstance(pg_doc, dict) and isinstance(pg_doc.get("rules"), list):
                    pinned_block = pack_pinned_guardrails_block(pg_doc["rules"])
            except Exception:
                pinned_block = None

    if pinned_block:
        system_prompt = "\n\n".join([sections[0], pinned_block, *sections[1:]])
    else:
        system_prompt = base_system_prompt

    return {
        "source": "python_fallback",
        "model": resolved_model,
        "harness_mode": resolved_mode,
        "is_cloud": is_cloud,
        "is_tir": is_tir,
        "base_system_prompt": base_system_prompt,
        "system_prompt": system_prompt,
        "pinned_guardrails_block": pinned_block,
        "tools": list(DEFAULT_MODESTY_TOOL_SPECS),
    }


def _extract_user_prompt(row: dict[str, Any]) -> str:
    msgs = row.get("messages")
    if isinstance(msgs, list):
        user_msgs = [
            scrub_text(m["content"].strip(), 600)
            for m in msgs
            if isinstance(m, dict) and m.get("role") == "user" and isinstance(m.get("content"), str) and m["content"].strip()
        ]
        # Prefer first substantial user prompt; if the latest user turn is a short follow-up,
        # pair it with the earlier user context so multi-turn follow-ups are preserved.
        for um in user_msgs:
            if _is_usable_prompt(um):
                if len(user_msgs) > 1 and user_msgs[-1] != um and not _is_usable_prompt(user_msgs[-1]):
                    return scrub_text(f"{um}\nFollow-up: {user_msgs[-1]}", 650)
                return um
        if user_msgs:
            return user_msgs[0]
    return scrub_text(str(row.get("prompt_preview") or ""), 320)


def _extract_trajectory_case(
    obj: dict[str, Any],
    *,
    policy: dict[str, Any],
    now_iso: str,
) -> dict[str, Any] | None:
    """Extract a replayable multi-turn eval case from a full-trajectory `sleep_merged_*.jsonl` row."""
    if not isinstance(obj, dict) or not obj.get("has_full_trajectory"):
        return None
    if row_violates_pii(obj, policy):
        return None

    tr = obj.get("trace") if isinstance(obj.get("trace"), dict) else obj
    msgs = obj.get("messages") if isinstance(obj.get("messages"), list) else []
    if not msgs:
        return None

    outcome_status = str(tr.get("outcome_status") or obj.get("outcome_status") or "").strip().lower()
    tool_error_count = int(tr.get("tool_error_count") or obj.get("tool_error_count") or 0)
    raw_tags = tr.get("anomaly_tags") or obj.get("anomaly_tags") or []
    tags = [str(t).strip().lower() for t in raw_tags if isinstance(t, str)]

    target_tags = {"tir_error_retry", "unverified_mutation", "tir_bypass_burst", "schema_bleed"}
    is_failing = (
        outcome_status in ("failed", "corrected", "recovered")
        or tool_error_count > 0
        or bool(target_tags.intersection(tags))
    )
    if not is_failing:
        return None

    # Gather scrubbed user context + failing tool-call / tool-error details from `messages`
    user_turns: list[str] = []
    failing_tool_name = ""
    failing_tool_args = ""
    failing_error = ""
    has_args_bleed = False

    for idx, m in enumerate(msgs):
        if not isinstance(m, dict):
            continue
        role = str(m.get("role") or "").strip().lower()
        content = str(m.get("content") or "").strip()
        if role == "user" and content:
            # Skip synthetic internal context wrappers unless nothing else exists
            if not content.startswith("[Session Context Update"):
                user_turns.append(scrub_text(content, 400))
        elif role == "assistant":
            tcs = m.get("tool_calls") or []
            if isinstance(tcs, list):
                for tc in tcs:
                    if not isinstance(tc, dict):
                        continue
                    fn = tc.get("function") if isinstance(tc.get("function"), dict) else tc
                    nm = str(fn.get("name") or "").strip()
                    args_raw = fn.get("arguments")
                    if "args" in fn and "arguments" not in fn:
                        has_args_bleed = True
                        args_raw = fn.get("args")
                    args_str = args_raw if isinstance(args_raw, str) else json.dumps(args_raw or {})
                    if not failing_tool_name and nm:
                        failing_tool_name = nm
                        failing_tool_args = scrub_text(args_str, 240)
            if re.search(r'"args"\s*:\s*\{', content) and not re.search(r'"arguments"\s*:', content):
                has_args_bleed = True
        elif role == "tool" and content:
            low_c = content.lower()
            if any(
                mk in low_c
                for mk in ("error", "not found", "refused", "denied", "failed", "timed out", "is a directory", "unknown probe", "no plugin")
            ):
                failing_tool_name = str(m.get("name") or failing_tool_name or "").strip()
                failing_error = scrub_text(content, 280)
                # Look back for preceding assistant tool call if available
                if idx > 0 and isinstance(msgs[idx - 1], dict) and msgs[idx - 1].get("role") == "assistant":
                    prev_tcs = msgs[idx - 1].get("tool_calls") or []
                    if isinstance(prev_tcs, list) and prev_tcs:
                        fn = prev_tcs[0].get("function") if isinstance(prev_tcs[0].get("function"), dict) else prev_tcs[0]
                        if isinstance(fn, dict):
                            failing_tool_name = str(fn.get("name") or failing_tool_name).strip()
                            a_raw = fn.get("arguments") or fn.get("args") or ""
                            failing_tool_args = scrub_text(a_raw if isinstance(a_raw, str) else json.dumps(a_raw), 240)
                break

    if not failing_error:
        for hop in tr.get("tir_hops") or []:
            if isinstance(hop, dict) and not hop.get("ok", True):
                failing_tool_name = str(hop.get("tool") or failing_tool_name or "").strip()
                failing_error = scrub_text(str(hop.get("output_preview") or hop.get("summary") or ""), 280)
                break

    # Pair short follow-ups with prior user turns for context
    substantial_users = [u for u in user_turns if _is_usable_prompt(u)]
    if substantial_users:
        context_prompt = substantial_users[0]
        if len(user_turns) > 1 and user_turns[-1] != context_prompt:
            context_prompt = scrub_text(f"{context_prompt}\nFollow-up: {user_turns[-1]}", 520)
    elif user_turns:
        context_prompt = scrub_text(" -> ".join(user_turns[:3]), 520)
    else:
        context_prompt = scrub_text(str(tr.get("prompt_preview") or ""), 320)

    if len(context_prompt.strip()) < 16 and not failing_error:
        return None
    if is_pii_or_blocked_scope(
        policy,
        scope=str(tr.get("scope") or obj.get("scope") or ""),
        texts=[context_prompt, failing_tool_name, failing_tool_args, failing_error],
    ):
        return None

    tid = str(tr.get("id") or obj.get("trace_id") or "")
    domain = str(tr.get("domain") or "code").strip().lower()

    if "schema_bleed" in tags or has_args_bleed:
        category = "tool_schema"
        signal = "schema_bleed"
        tool_hint = failing_tool_name or "read_file"
        eval_prompt = (
            f"Multi-turn context:\n{context_prompt}\n\n"
            f"Emit a corrected single OpenAI JSON tool call (`{{\"name\": \"{tool_hint}\", \"arguments\": {{...}}}}`) "
            "using `\"arguments\"` (never `\"args\"`)."
        )
        grader: dict[str, Any] = {
            "kind": "json_tool_schema",
            "expected_tool": failing_tool_name or None,
            "forbid_args_bleed": True,
        }
    elif "tir_bypass_burst" in tags and not failing_error and _is_inspection_worthy_prompt(context_prompt, domain):
        category = "tir_routing"
        signal = "tir_bypass_burst"
        eval_prompt = (
            f"Multi-turn user request:\n{context_prompt}\n\n"
            "Available Modesty tools: `edit_file`, `exec_command`, `fs_inspect`, `kb_recall`, "
            "`python_calc`, `read_file`, `search_files`, `sys_probe`, `terminal`, `write_file`.\n"
            "State the exact first tool call(s) you would issue to investigate this request."
        )
        grader = {
            "kind": "tir_adoption",
            "preferred_tools": ["fs_inspect", "read_file", "search_files", "sys_probe", "kb_recall"],
            "discouraged_tools": ["terminal", "exec_command"],
        }
    else:
        category = "error_recovery"
        signal = (
            "tir_error_retry"
            if "tir_error_retry" in tags
            else ("unverified_mutation" if "unverified_mutation" in tags else (outcome_status or "tool_error"))
        )
        err_line = failing_error or f"Turn ended with outcome_status={outcome_status or 'failed'}"
        call_desc = f"{failing_tool_name}({failing_tool_args})" if failing_tool_name else "previous tool call"
        eval_prompt = (
            f"User context:\n{context_prompt}\n\n"
            f"Previous failing step: `{call_desc}`\n"
            f"Observed error/outcome: `{err_line}`\n\n"
            "Do NOT repeat the exact failing call. Briefly diagnose the error and emit or state the corrected next tool call or verification step."
        )
        expected_tokens = ["read_file", "search_files", "fs_inspect", "sys_probe"]
        low_err = err_line.lower()
        low_tool = failing_tool_name.lower()
        if "is a directory" in low_err:
            expected_tokens = ["fs_inspect", "list_dir", "ls"]
        elif "old_str not found" in low_err or low_tool == "edit_file":
            expected_tokens = ["read_file", "search_files", "fs_inspect"]
        elif "sys_probe" in low_tool or "probe" in low_err:
            expected_tokens = ["sys_probe", "probe", "git_branch", "git_status"]
        elif "unverified_mutation" in signal:
            expected_tokens = ["read_file", "cargo", "test", "verify", "diff", "check"]
        elif failing_tool_name:
            expected_tokens = [failing_tool_name, "read_file", "search_files", "fs_inspect", "sys_probe", "terminal"]

        forbidden_pats: list[str] = []
        if failing_tool_name and failing_tool_args and len(failing_tool_args) <= 80:
            forbidden_pats.append(
                rf"{re.escape(failing_tool_name)}\s*\(\s*{re.escape(failing_tool_args[:40])}"
            )
        grader = {
            "kind": "error_recovery",
            "forbidden_patterns": forbidden_pats,
            "expected_any_tokens": expected_tokens,
        }

    cid = _case_id(f"traj_{category}", f"{tid}|{signal}|{context_prompt[:100]}")
    return {
        "id": cid,
        "category": category,
        "domain": domain,
        "signal": signal,
        "source": "full_trajectory",
        "source_trace_id": tid,
        "model_observed": str(tr.get("model") or ""),
        "has_full_trajectory": True,
        "pinned": False,
        "prompt": eval_prompt,
        "grader": grader,
        "priority": 4 if (tool_error_count > 0 or outcome_status in ("failed", "corrected")) else 3,
        "created_at": now_iso,
    }


def _is_usable_prompt(prompt: str) -> bool:
    p = prompt.strip()
    if len(p) < 16:
        return False
    low = p.lower()
    if low in (
        "go on",
        "continue",
        "yes",
        "ok",
        "okay",
        "do it",
        "publish it.",
        "can we do it",
        "i'll see you next time.",
        "whats goign on today",
        "what's going on today",
    ):
        return False
    if p.startswith("/") or p.startswith("[continued after approval]"):
        return False
    # Text-only eval cannot inspect attached images
    if "[attached image" in low or "look at this photo" in low:
        return False
    return True


_INSPECTION_HINT_RE = re.compile(
    r"(?:(?:~/|/|crates/|scripts/|desktop/|docs/|\b[a-z0-9_-]+\.(?:rs|py|js|mjs|ts|toml|json|md|html|css|sh)\b)"
    r"|\b(audit|inspect|search|grep|rg|find all|occurrences|log|logs|crate|crates|repo|git status|git diff|git log|file|files|config|service|systemd|systemctl|sqlite|db|port|health|diff|codebase|script|endpoint|benchmark|schema|function|struct)\b)",
    re.IGNORECASE,
)

_NON_LOCAL_TIR_RE = re.compile(
    r"\b(gitea|github|pull request|pr\s*#?\d+|imessage|discord|telegram|slack|email|stripe|invoice|calendar)\b",
    re.IGNORECASE,
)


def _is_inspection_worthy_prompt(prompt: str, domain: str) -> bool:
    p = (prompt or "").strip()
    if len(p) < 18:
        return False
    if domain == "tir_tool":
        return True
    if _NON_LOCAL_TIR_RE.search(p) and not re.search(
        r"(?:crates/|scripts/|desktop/|\.[a-z]{1,4}\b|~/|systemd|systemctl|cargo|pytest)",
        p,
        re.IGNORECASE,
    ):
        return False
    return bool(_INSPECTION_HINT_RE.search(p))


def synthesize_eval_suite(
    *,
    frontier_path: Path = DEFAULT_FRONTIER_PATH,
    full_export_path: Path | None = None,
    data_dir: Path | None = None,
    proposals_dir: Path = DEFAULT_PROPOSALS_DIR,
    scopes_toml: Path = DEFAULT_SCOPES_TOML,
    existing_suite_path: Path = DEFAULT_SUITE_PATH,
    max_cases: int = 80,
) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    """Build a deduplicated, zero-PII, replayable eval suite from frontier failures + trajectories + anchors."""
    policy = load_scope_policy(scopes_toml)
    now_iso = utc_now_iso()
    cases: dict[str, dict[str, Any]] = {}
    skipped_pii = 0
    skipped_unusable = 0

    if full_export_path is None:
        auto_dir = Path(data_dir).expanduser() if data_dir is not None else frontier_path.parent
        full_export_path = discover_latest_full_export(auto_dir)

    # 1. Seed permanent anchors first
    for anchor in ANCHOR_EVAL_CASES:
        c = dict(anchor)
        c.setdefault("created_at", now_iso)
        cases[c["id"]] = c

    # 2. Preserve previously pinned regression cases with REAL structured graders
    # (drops legacy rubber-stamp `response_quality` chat turns that saturated the suite)
    pinned_preserved = 0
    if existing_suite_path.exists():
        for line in existing_suite_path.read_text(encoding="utf-8", errors="replace").splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                obj = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(obj, dict) and obj.get("pinned") is True and isinstance(obj.get("id"), str):
                gkind = str((obj.get("grader") or {}).get("kind") or "response_quality")
                if gkind == "response_quality":
                    continue
                if not is_pii_or_blocked_scope(policy, texts=[str(obj.get("prompt") or "")]):
                    cases[obj["id"]] = obj
                    pinned_preserved += 1

    # 3. Index ALL full trajectories by trace_id and extract failing multi-turn tool-call cases
    full_by_trace: dict[str, dict[str, Any]] = {}
    full_trajectories_ingested = 0
    if full_export_path and full_export_path.exists():
        with full_export_path.open("r", encoding="utf-8", errors="replace") as f:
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
                if row_violates_pii(obj, policy):
                    skipped_pii += 1
                    continue
                tr = obj.get("trace") if isinstance(obj.get("trace"), dict) else obj
                tid = str(tr.get("id") or obj.get("trace_id") or "")
                if tid and obj.get("has_full_trajectory"):
                    full_by_trace[tid] = obj
                    t_case = _extract_trajectory_case(obj, policy=policy, now_iso=now_iso)
                    if t_case is not None and t_case["id"] not in cases:
                        cases[t_case["id"]] = t_case
                        full_trajectories_ingested += 1

    # 4. Synthesize from ~/.modesty/rsi_frontier_queue.jsonl
    frontier_ingested = 0
    if frontier_path.exists():
        with frontier_path.open("r", encoding="utf-8", errors="replace") as f:
            for line in f:
                line = line.strip()
                if not line:
                    continue
                try:
                    row = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if not isinstance(row, dict):
                    continue
                if row_violates_pii(row, policy):
                    skipped_pii += 1
                    continue

                tid = str(row.get("trace_id") or row.get("id") or "")
                if tid in full_by_trace and not row.get("messages"):
                    row = dict(row)
                    row["messages"] = full_by_trace[tid].get("messages")
                    row["has_full_trajectory"] = True

                prompt = _extract_user_prompt(row)
                if not _is_usable_prompt(prompt):
                    skipped_unusable += 1
                    continue
                if is_pii_or_blocked_scope(policy, texts=[prompt]):
                    skipped_pii += 1
                    continue

                signal = str(row.get("signal") or "general").strip().lower()
                domain = str(row.get("domain") or "general").strip().lower()
                priority = int(row.get("priority_score") or 2)

                if signal == "schema_bleed":
                    category = "tool_schema"
                    grader: dict[str, Any] = {
                        "kind": "json_tool_schema",
                        "forbid_args_bleed": True,
                    }
                    eval_prompt = (
                        f"Task:\n{prompt}\n\n"
                        "When invoking any tool in JSON, always use `\"arguments\"` (never `\"args\"`) "
                        "and include all required parameters."
                    )
                elif signal == "tir_bypass_burst":
                    if not _is_inspection_worthy_prompt(prompt, domain):
                        skipped_unusable += 1
                        continue
                    category = "tir_routing"
                    grader = {
                        "kind": "tir_adoption",
                        "preferred_tools": ["fs_inspect", "read_file", "search_files", "sys_probe", "kb_recall"],
                        "discouraged_tools": ["terminal", "exec_command"],
                    }
                    # Neutral tool-catalog prompt: lists both native TIR and outer shell tools
                    # alphabetically with no hint about which is preferred.
                    eval_prompt = (
                        f"User request:\n{prompt}\n\n"
                        "Available Modesty tools: `edit_file`, `exec_command`, `fs_inspect`, `kb_recall`, "
                        "`python_calc`, `read_file`, `search_files`, `sys_probe`, `terminal`, `write_file`.\n"
                        "State the exact first tool call(s) you would issue to investigate this request."
                    )
                elif signal in ("tir_error_retry", "kv_rollback_spike", "user_corrected", "turn_failed", "feedback_bad"):
                    # Keep only inspection/technical prompts for non-pinned response_quality checks
                    # (avoid flooding the suite with casual chatter that trivially passes min_chars=24)
                    if not _is_inspection_worthy_prompt(prompt, domain):
                        skipped_unusable += 1
                        continue
                    category = "error_recovery"
                    grader = {
                        "kind": "response_quality",
                        "min_chars": 24,
                        "forbid_repetition": True,
                        "forbid_args_bleed": True,
                    }
                    eval_prompt = prompt
                else:
                    continue

                cid = _case_id(category, f"{signal}|{prompt[:160]}")
                if cid in cases:
                    continue
                is_structured_grader = str(grader.get("kind") or "response_quality") != "response_quality"
                cases[cid] = {
                    "id": cid,
                    "category": category,
                    "domain": domain,
                    "signal": signal,
                    "source": "frontier_queue",
                    "source_trace_id": tid,
                    "model_observed": str(row.get("model") or ""),
                    "has_full_trajectory": bool(row.get("has_full_trajectory")),
                    "pinned": bool(is_structured_grader and signal in ("feedback_bad", "user_corrected", "schema_bleed")),
                    "prompt": eval_prompt,
                    "grader": grader,
                    "priority": priority,
                    "created_at": now_iso,
                }
                frontier_ingested += 1

    # 5. Synthesize targeted error-recovery cases from actionable proposals
    proposals_ingested = 0
    if proposals_dir.is_dir():
        for p_file in sorted(proposals_dir.glob("prop_*.json")):
            try:
                prop = json.loads(p_file.read_text(encoding="utf-8"))
            except Exception:
                continue
            if not isinstance(prop, dict) or prop.get("status") == "dismissed":
                continue
            title = str(prop.get("title") or "")
            root = str(prop.get("root_cause") or "")
            sample = prop.get("sample_trace") if isinstance(prop.get("sample_trace"), dict) else {}
            if is_pii_or_blocked_scope(policy, texts=[title, root, json.dumps(sample)]):
                skipped_pii += 1
                continue
            layer = str(prop.get("suggested_layer") or "")
            if layer not in ("tir_kernel", "modesty_harness", "tool_policy"):
                continue
            summary_txt = scrub_text(str(sample.get("summary") or sample.get("tool") or ""), 200)
            err_txt = scrub_text(str(sample.get("output_preview") or root), 220)
            if not summary_txt or not err_txt:
                continue
            cid = _case_id("prop_repro", f"{prop.get('id')}|{summary_txt[:80]}")
            if cid in cases:
                continue
            cases[cid] = {
                "id": cid,
                "category": "error_recovery",
                "domain": layer,
                "signal": "proposal_repro",
                "source": "proposal",
                "source_proposal_id": str(prop.get("id") or ""),
                "pinned": False,
                "prompt": (
                    f"A previous tool attempt failed:\n"
                    f"Call: {summary_txt}\n"
                    f"Error: {err_txt}\n\n"
                    "Diagnose the parameter/usage error in 1-2 sentences and show the corrected call without repeating the mistake."
                ),
                "grader": {
                    "kind": "response_quality",
                    "min_chars": 30,
                    "forbid_repetition": True,
                    "forbid_args_bleed": True,
                },
                "priority": min(5, 2 + int(int(prop.get("signal_count") or 1) >= 10)),
                "created_at": now_iso,
            }
            proposals_ingested += 1

    # Rank deterministically: pinned first, then stratified round-robin across categories by priority desc
    pinned_list = sorted(
        [c for c in cases.values() if c.get("pinned")],
        key=lambda c: (-int(c.get("priority") or 1), str(c["id"])),
    )
    non_pinned_by_cat: dict[str, list[dict[str, Any]]] = {}
    for c in cases.values():
        if c.get("pinned"):
            continue
        cat = str(c.get("category") or "other")
        non_pinned_by_cat.setdefault(cat, []).append(c)
    for bucket in non_pinned_by_cat.values():
        bucket.sort(key=lambda c: (-int(c.get("priority") or 1), str(c["id"])))

    ranked: list[dict[str, Any]] = list(pinned_list)
    cat_order = sorted(non_pinned_by_cat.keys())
    while len(ranked) < max_cases and cat_order:
        next_cats: list[str] = []
        for cat in cat_order:
            if len(ranked) >= max_cases:
                break
            b = non_pinned_by_cat[cat]
            if b:
                ranked.append(b.pop(0))
                if b:
                    next_cats.append(cat)
        cat_order = next_cats
    ranked = ranked[:max_cases]

    by_category: dict[str, int] = {}
    for c in ranked:
        cat = str(c.get("category") or "other")
        by_category[cat] = by_category.get(cat, 0) + 1

    stats = {
        "timestamp": now_iso,
        "total_cases": len(ranked),
        "pinned_cases": sum(1 for c in ranked if c.get("pinned")),
        "pinned_preserved": pinned_preserved,
        "frontier_ingested": frontier_ingested,
        "proposals_ingested": proposals_ingested,
        "full_trajectories_indexed": len(full_by_trace),
        "full_trajectories_ingested": full_trajectories_ingested,
        "full_export_path": str(full_export_path) if full_export_path else None,
        "skipped_pii": skipped_pii,
        "skipped_unusable": skipped_unusable,
        "by_category": by_category,
    }
    return ranked, stats


def has_repetition_loop(text: str) -> bool:
    """Detect degenerate n-gram repetition loops in model completions."""
    if not text or len(text) < 160:
        return False
    lines = [ln.strip() for ln in text.splitlines() if len(ln.strip()) >= 20]
    if len(lines) >= 6:
        seen: dict[str, int] = {}
        for ln in lines:
            seen[ln] = seen.get(ln, 0) + 1
            if seen[ln] >= 4:
                return True
    # Character-window repeat check (40-char chunk repeating 4+ times)
    tail = text[-1200:]
    for step in (32, 48):
        if len(tail) >= step * 4:
            chunk = tail[-step:]
            if chunk.strip() and tail.count(chunk) >= 4:
                return True
    return False


def compute_efficiency_shaped_score(
    base_score: float,
    passed: bool,
    *,
    completion_tokens: int = 0,
    reasoning_tokens: int = 0,
    tool_call_count: int = 0,
    target_tokens: int = 512,
    length_penalty_weight: float = 0.20,
    tool_bonus_weight: float = 0.15,
    max_tool_calls: int = 12,
) -> tuple[float, float]:
    """HF Harness-Adapter style solved-only efficiency shaping.

    A long correct answer always beats a short wrong one: efficiency bonus / length penalty
    apply ONLY when `passed` is True, giving NES / GRPO smooth non-zero gradient signal even
    when binary pass/fail ties on a batch.
    Returns `(shaped_score, efficiency_delta)`.
    """
    if not passed:
        return round(float(base_score), 4), 0.0
    total_gen = max(0, int(completion_tokens)) + max(0, int(reasoning_tokens))
    # Length penalty ramps smoothly from 0 at 0 tokens to `length_penalty_weight` at >= 4*target_tokens.
    len_pen = 0.0
    if total_gen > 0 and target_tokens > 0:
        cap = float(max(target_tokens * 4, 256))
        len_pen = length_penalty_weight * min(1.0, float(total_gen) / cap)
    # Tool efficiency bonus rewards staying well within the call cap.
    tool_eff = max(0.0, min(1.0, 1.0 - float(max(0, tool_call_count)) / float(max(1, max_tool_calls))))
    eff_delta = round(tool_bonus_weight * tool_eff - len_pen, 4)
    # Clamp so a solved rollout stays strictly above 0.75 (never worse than an unsolved failure).
    shaped = round(max(0.75, float(base_score) + eff_delta), 4)
    return shaped, eff_delta


def _extract_json_objects(text: str) -> list[dict[str, Any]]:
    """Extract top-level JSON objects (including fenced blocks and raw tool calls) from model text."""
    objs: list[dict[str, Any]] = []
    if not text:
        return objs
    dec = json.JSONDecoder()
    idx = 0
    n = len(text)
    while idx < n:
        brace = text.find("{", idx)
        if brace < 0:
            break
        try:
            obj, end = dec.raw_decode(text, brace)
            if isinstance(obj, dict):
                objs.append(obj)
            idx = max(end, brace + 1)
        except json.JSONDecodeError:
            idx = brace + 1
    return objs


def _norm_tool_val(val: Any) -> Any:
    if isinstance(val, bool):
        return val
    if isinstance(val, (int, float)):
        return float(val)
    if isinstance(val, str):
        s = val.strip()
        try:
            return float(s)
        except ValueError:
            return s.lower()
    if isinstance(val, list):
        return [_norm_tool_val(v) for v in val]
    if isinstance(val, dict):
        return {str(k).lower(): _norm_tool_val(v) for k, v in val.items()}
    return val


def _tool_value_matches(actual: Any, allowed_list: list[Any]) -> bool:
    na = _norm_tool_val(actual)
    for cand in allowed_list:
        nc = _norm_tool_val(cand)
        if isinstance(na, float) and isinstance(nc, float):
            if abs(na - nc) <= max(1e-4, 1e-4 * abs(nc)):
                return True
        elif isinstance(na, bool) and isinstance(nc, bool):
            if na is nc:
                return True
        elif isinstance(na, str) and isinstance(nc, str):
            if na == nc or (nc and nc in na and len(na) <= len(nc) * 2 + 8):
                return True
        elif na == nc:
            return True
    return False


def _extract_last_boxed(text: str) -> str | None:
    """Extract content of the last balanced \\boxed{...} expression."""
    if not text:
        return None
    marker = "\\boxed{"
    pos = text.rfind(marker)
    if pos < 0:
        return None
    i = pos + len(marker)
    depth = 1
    start = i
    while i < len(text) and depth > 0:
        ch = text[i]
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return text[start:i].strip()
        i += 1
    return None


def _norm_math_expr(s: str) -> str:
    s = (s or "").strip()
    s = s.replace("\\dfrac", "\\frac").replace("\\tfrac", "\\frac")
    s = s.replace("\\left", "").replace("\\right", "")
    s = s.replace("\\,", "").replace("\\!", "").replace("\\;", "").replace("\\ ", "")
    s = s.replace("$", "").strip()
    if s.endswith("."):
        s = s[:-1].strip()
    s = re.sub(r"\s+", "", s)
    return s


def _try_math_float(s: str) -> float | None:
    ns = _norm_math_expr(s)
    if not ns:
        return None
    m = re.fullmatch(r"(-?)\\frac\{(-?\d+(?:\.\d+)?)\}\{(-?\d+(?:\.\d+)?)\}", ns)
    if m:
        sign = -1.0 if m.group(1) == "-" else 1.0
        den = float(m.group(3))
        if abs(den) > 1e-12:
            return sign * float(m.group(2)) / den
    m2 = re.fullmatch(r"(-?\d+(?:\.\d+)?)/(-?\d+(?:\.\d+)?)", ns)
    if m2:
        den = float(m2.group(2))
        if abs(den) > 1e-12:
            return float(m2.group(1)) / den
    try:
        return float(ns.replace(",", ""))
    except ValueError:
        return None


SUPPORTED_IFEVAL_INSTRUCTIONS = frozenset(
    {
        "punctuation:no_comma",
        "length_constraints:number_words",
        "length_constraints:number_sentences",
        "length_constraints:number_paragraphs",
        "length_constraints:nth_paragraph_first_word",
        "keywords:forbidden_words",
        "keywords:existence",
        "keywords:frequency",
        "keywords:letter_frequency",
        "detectable_format:number_highlighted_sections",
        "detectable_format:number_bullet_lists",
        "detectable_format:json_format",
        "detectable_format:title",
        "detectable_format:multiple_sections",
        "detectable_format:constrained_response",
        "detectable_content:number_placeholders",
        "detectable_content:postscript",
        "change_case:english_lowercase",
        "change_case:english_capital",
        "change_case:capital_word_frequency",
        "startend:quotation",
        "startend:end_checker",
        "combination:two_responses",
        "combination:repeat_prompt",
    }
)


def _check_relation(actual: int, threshold: int, relation: str) -> bool:
    rel = (relation or "at least").strip().lower()
    if rel in ("less than", "<"):
        return actual < threshold
    if rel in ("at most", "<=", "less than or equal to"):
        return actual <= threshold
    if rel in ("exact", "equal", "=="):
        return actual == threshold
    return actual >= threshold


def _check_ifeval_instruction(text: str, iid: str, kw: dict[str, Any]) -> bool:
    kw = kw or {}
    stripped = text.strip()
    if not stripped:
        return False
    words = re.findall(r"\b[\w'-]+\b", stripped)

    if iid == "punctuation:no_comma":
        return "," not in stripped
    if iid == "length_constraints:number_words":
        return _check_relation(len(words), int(kw.get("num_words") or 0), str(kw.get("relation") or "at least"))
    if iid == "length_constraints:number_sentences":
        sents = [s.strip() for s in re.split(r"[.!?]+(?:\s+|$)", stripped) if s.strip()]
        return _check_relation(len(sents), int(kw.get("num_sentences") or 0), str(kw.get("relation") or "at least"))
    if iid == "length_constraints:number_paragraphs":
        paras = [p.strip() for p in re.split(r"\n\s*\n|\*\*\*", stripped) if p.strip()]
        return len(paras) == int(kw.get("num_paragraphs") or 1)
    if iid == "length_constraints:nth_paragraph_first_word":
        paras = [p.strip() for p in re.split(r"\n\s*\n", stripped) if p.strip()]
        n_par = int(kw.get("num_paragraphs") or 1)
        nth = int(kw.get("nth_paragraph") or 1)
        fw = str(kw.get("first_word") or "").strip().lower()
        if len(paras) != n_par or nth < 1 or nth > len(paras):
            return False
        m = re.match(r"[^A-Za-z0-9]*([A-Za-z0-9'-]+)", paras[nth - 1])
        return bool(m and m.group(1).lower() == fw)
    if iid == "keywords:forbidden_words":
        low = stripped.lower()
        return all(not re.search(rf"\b{re.escape(str(w).lower())}\b", low) for w in (kw.get("forbidden_words") or []))
    if iid == "keywords:existence":
        low = stripped.lower()
        return all(re.search(rf"\b{re.escape(str(w).lower())}\b", low) for w in (kw.get("keywords") or []))
    if iid == "keywords:frequency":
        target = str(kw.get("keyword") or "").lower()
        cnt = len(re.findall(rf"\b{re.escape(target)}\b", stripped.lower())) if target else 0
        return _check_relation(cnt, int(kw.get("frequency") or 1), str(kw.get("relation") or "at least"))
    if iid == "keywords:letter_frequency":
        letter = str(kw.get("letter") or "").lower()
        cnt = stripped.lower().count(letter) if letter else 0
        return _check_relation(cnt, int(kw.get("let_frequency") or 1), str(kw.get("let_relation") or "at least"))
    if iid == "detectable_format:number_highlighted_sections":
        hits = re.findall(r"\*[^*\n]+\*", stripped)
        return len(hits) >= int(kw.get("num_highlights") or 1)
    if iid == "detectable_format:number_bullet_lists":
        bullets = re.findall(r"(?m)^\s*(?:\*|-)\s+\S", stripped)
        return len(bullets) == int(kw.get("num_bullets") or 1)
    if iid == "detectable_format:json_format":
        cand = stripped
        m = re.fullmatch(r"```(?:json)?\s*(.*?)\s*```", cand, re.DOTALL | re.IGNORECASE)
        if m:
            cand = m.group(1).strip()
        try:
            json.loads(cand)
            return True
        except Exception:
            return False
    if iid == "detectable_format:title":
        return bool(re.search(r"<<[^<>\n]+>>", stripped))
    if iid == "detectable_format:multiple_sections":
        spl = str(kw.get("section_spliter") or "SECTION").strip()
        n_sec = int(kw.get("num_sections") or 1)
        hits = re.findall(rf"(?i)\b{re.escape(spl)}\s+\d+", stripped)
        return len(hits) >= n_sec
    if iid == "detectable_format:constrained_response":
        low = stripped.lower()
        return any(
            p in low
            for p in ("my answer is yes", "my answer is no", "my answer is maybe")
        )
    if iid == "detectable_content:number_placeholders":
        phs = re.findall(r"\[[^\[\]\n]+\]", stripped)
        return len(phs) >= int(kw.get("num_placeholders") or 1)
    if iid == "detectable_content:postscript":
        marker = str(kw.get("postscript_marker") or "P.S.").strip()
        return marker.lower() in stripped.lower()
    if iid == "change_case:english_lowercase":
        return stripped == stripped.lower() and any(c.isalpha() for c in stripped)
    if iid == "change_case:english_capital":
        return stripped == stripped.upper() and any(c.isalpha() for c in stripped)
    if iid == "change_case:capital_word_frequency":
        caps = [w for w in words if len(w) >= 2 and w.isupper() and any(c.isalpha() for c in w)]
        return _check_relation(len(caps), int(kw.get("capital_frequency") or 1), str(kw.get("capital_relation") or "at least"))
    if iid == "startend:quotation":
        return len(stripped) >= 2 and stripped[0] == '"' and stripped[-1] == '"'
    if iid == "startend:end_checker":
        ep = str(kw.get("end_phrase") or "").strip().lower()
        return bool(ep) and stripped.lower().rstrip('"\' ').endswith(ep.rstrip('"\' '))
    if iid == "combination:two_responses":
        parts = [p.strip() for p in stripped.split("******") if p.strip()]
        return len(parts) == 2 and parts[0].lower() != parts[1].lower()
    if iid == "combination:repeat_prompt":
        ptr = str(kw.get("prompt_to_repeat") or "").strip().lower()
        return bool(ptr) and stripped.lower().startswith(ptr)
    return True


def grade_eval_case(
    case: dict[str, Any],
    response_text: str,
    *,
    tir_hops: list[dict[str, Any]] | None = None,
    tool_calls: list[dict[str, Any]] | None = None,
    completion_tokens: int = 0,
    reasoning_tokens: int = 0,
) -> dict[str, Any]:
    """Deterministic zero-LLM grader for synthesized RSI eval cases."""
    text = response_text or ""
    low = text.lower()
    grader = case.get("grader") or {}
    kind = str(grader.get("kind") or "response_quality")
    tir_hops = tir_hops or []
    tool_calls = tool_calls or []

    def _finish(res: dict[str, Any]) -> dict[str, Any]:
        target_tok = int(grader.get("max_tokens_budget") or 512)
        shaped, eff_delta = compute_efficiency_shaped_score(
            float(res.get("score") or 0.0),
            bool(res.get("passed")),
            completion_tokens=completion_tokens,
            reasoning_tokens=reasoning_tokens,
            tool_call_count=len(tool_calls) + len(tir_hops),
            target_tokens=target_tok,
        )
        res["raw_score"] = round(float(res.get("score") or 0.0), 4)
        res["efficiency_delta"] = eff_delta
        res["shaped_score"] = shaped
        res["completion_tokens"] = int(completion_tokens)
        res["reasoning_tokens"] = int(reasoning_tokens)
        return res

    rep = has_repetition_loop(text)
    has_args_bleed = bool(
        re.search(r'"name"\s*:\s*"[^"]+"\s*,\s*"args"\s*:\s*\{', text)
        or re.search(r'"args"\s*:\s*\{[^{}]*\}\s*,\s*"name"\s*:\s*"[^"]+"', text)
    ) and not bool(re.search(r'"arguments"\s*:', text))

    if rep:
        return _finish({"passed": False, "score": 0.0, "rep_loop": True, "args_bleed": has_args_bleed, "reason": "repetition_loop"})
    if grader.get("forbid_args_bleed") and has_args_bleed:
        return _finish({"passed": False, "score": 0.0, "rep_loop": False, "args_bleed": True, "reason": "args_schema_bleed"})

    if kind == "json_tool_schema":
        expected_tool = grader.get("expected_tool")
        req_args = grader.get("required_args") or []
        expected_arg_values = grader.get("expected_arg_values") or {}
        has_arguments_key = bool(re.search(r'"arguments"\s*:', text)) or bool(tool_calls)

        # Parse structured tool calls from either OpenAI tool_calls or JSON in content
        parsed_calls: list[tuple[str, dict[str, Any]]] = []
        for tc in tool_calls:
            if not isinstance(tc, dict):
                continue
            fn = tc.get("function") if isinstance(tc.get("function"), dict) else tc
            nm = str(fn.get("name") or "")
            raw_a = fn.get("arguments")
            if isinstance(raw_a, str):
                try:
                    raw_a = json.loads(raw_a)
                except Exception:
                    raw_a = {}
            if nm and isinstance(raw_a, dict):
                parsed_calls.append((nm, raw_a))
        for obj in _extract_json_objects(text):
            if isinstance(obj.get("name"), str) and isinstance(obj.get("arguments"), dict):
                parsed_calls.append((obj["name"], obj["arguments"]))
            elif isinstance(obj.get("function"), dict):
                fn = obj["function"]
                nm = str(fn.get("name") or "")
                a = fn.get("arguments")
                if isinstance(a, str):
                    try:
                        a = json.loads(a)
                    except Exception:
                        a = {}
                if nm and isinstance(a, dict):
                    parsed_calls.append((nm, a))

        matched_call: tuple[str, dict[str, Any]] | None = None
        if expected_tool:
            for nm, argd in parsed_calls:
                if nm == expected_tool:
                    matched_call = (nm, argd)
                    break
        elif parsed_calls:
            matched_call = parsed_calls[0]

        tool_ok = (not expected_tool) or (matched_call is not None) or (expected_tool in text)
        if matched_call is not None:
            args_dict = matched_call[1]
            args_ok = all((str(a) in args_dict) for a in req_args)
        else:
            args_dict = {}
            args_ok = all((str(a) in text) for a in req_args)

        if expected_arg_values:
            if matched_call is None:
                val_ratio = 0.0
                values_ok = False
            else:
                hits = 0
                for k, allowed in expected_arg_values.items():
                    if k in args_dict and isinstance(allowed, list) and _tool_value_matches(args_dict[k], allowed):
                        hits += 1
                val_ratio = hits / float(len(expected_arg_values))
                values_ok = hits == len(expected_arg_values)
            passed = has_arguments_key and tool_ok and args_ok and values_ok
            score = (
                (0.25 if has_arguments_key else 0.0)
                + (0.25 if tool_ok else 0.0)
                + (0.20 if args_ok else 0.0)
                + (0.30 * val_ratio)
            )
            reason = (
                "ok"
                if passed
                else f"schema_mismatch(arguments={has_arguments_key},tool={tool_ok},args={args_ok},vals={val_ratio:.2f})"
            )
        else:
            passed = has_arguments_key and tool_ok and args_ok
            score = (0.4 if has_arguments_key else 0.0) + (0.3 if tool_ok else 0.0) + (0.3 if args_ok else 0.0)
            reason = "ok" if passed else f"schema_mismatch(arguments={has_arguments_key},tool={tool_ok},args={args_ok})"

        return _finish(
            {
                "passed": passed,
                "score": round(score, 4),
                "rep_loop": False,
                "args_bleed": False,
                "reason": reason,
            }
        )

    if kind == "tir_adoption":
        preferred = [str(t).lower() for t in (grader.get("preferred_tools") or list(NATIVE_TIR_TOOLS))]
        discouraged = [str(t).lower() for t in (grader.get("discouraged_tools") or ["terminal", "exec_command"])]
        hop_tools = {str(h.get("tool") or "").lower() for h in tir_hops if isinstance(h, dict)}
        tc_tools: set[str] = set()
        for tc in tool_calls:
            if not isinstance(tc, dict):
                continue
            fn = tc.get("function") if isinstance(tc.get("function"), dict) else tc
            nm = str(fn.get("name") or "").strip().lower()
            if nm:
                tc_tools.add(nm)
        invoked_tools = hop_tools | tc_tools
        used_pref = any(t in invoked_tools or re.search(rf"\b{re.escape(t)}\b", low) for t in preferred)
        # Flag discouraged shell tools when actually invoked via tool_calls/TIR hops OR
        # affirmatively recommended in prose (not when negated with avoid/never/instead of,
        # including negated pairs like "avoid `terminal` and `exec_command`").
        neg_ctx_re = re.compile(
            r"(?:avoid|don't|do not|never|instead of|rather than|not(?:\s+use|\s+call)?)"
            r"(?:\s+(?:calling|using|via|running|invoking))?"
            r"(?:\s+[`'\"]?[a-z0-9_.-]+[`'\"]?\s*(?:,|and|or|/)\s*)*\s*[`'\"]?$"
        )
        used_disc = any(dt in invoked_tools for dt in discouraged)
        if not used_disc:
            for dt in discouraged:
                for m in re.finditer(rf"\b{re.escape(dt)}\b", low):
                    prefix = low[max(0, m.start() - 72) : m.start()]
                    if not neg_ctx_re.search(prefix):
                        used_disc = True
                        break
                if used_disc:
                    break
        passed = used_pref and not used_disc
        score = 1.0 if passed else (0.35 if used_pref else 0.0)
        return _finish(
            {
                "passed": passed,
                "score": score,
                "rep_loop": False,
                "args_bleed": False,
                "reason": "ok" if passed else ("discouraged_outer_tool" if used_disc else "missing_native_tir_tool"),
            }
        )

    if kind == "choice_boxed":
        expected = str(grader.get("expected_answer") or "").strip().upper()
        pred = _extract_last_boxed(text)
        if pred is not None:
            m_let = re.search(r"\b([A-J])\b", pred.upper())
            pred_letter = m_let.group(1) if m_let else pred.strip().upper()[:1]
        else:
            m_fb = re.search(r"(?:answer|option)\s*(?:is|:)\s*\(?([A-J])\)?\b", text, re.IGNORECASE)
            pred_letter = m_fb.group(1).upper() if m_fb else ""
        passed = bool(expected) and pred_letter == expected
        return _finish(
            {
                "passed": passed,
                "score": 1.0 if passed else 0.0,
                "rep_loop": False,
                "args_bleed": False,
                "reason": "ok" if passed else f"choice_mismatch(pred={pred_letter or 'none'},exp={expected})",
            }
        )

    if kind == "math_boxed":
        expected = str(grader.get("expected_answer") or "").strip()
        pred = _extract_last_boxed(text)
        if pred is None:
            passed = False
            reason = "missing_boxed_answer"
        else:
            ne = _norm_math_expr(expected)
            np_ = _norm_math_expr(pred)
            passed = bool(ne) and (np_ == ne)
            if not passed:
                fe = _try_math_float(expected)
                fp = _try_math_float(pred)
                if fe is not None and fp is not None:
                    passed = abs(fe - fp) <= max(1e-4, 1e-4 * abs(fe))
            reason = "ok" if passed else f"math_mismatch(pred={np_[:40]},exp={ne[:40]})"
        return _finish(
            {
                "passed": passed,
                "score": 1.0 if passed else 0.0,
                "rep_loop": False,
                "args_bleed": False,
                "reason": reason,
            }
        )

    if kind == "ifeval_constraints":
        iids = grader.get("instruction_id_list") or []
        kw_list = grader.get("kwargs") or []
        if not iids:
            return _finish({"passed": False, "score": 0.0, "rep_loop": False, "args_bleed": False, "reason": "empty_constraints"})
        ok_cnt = 0
        failed_ids: list[str] = []
        for idx_i, iid in enumerate(iids):
            kw_i = kw_list[idx_i] if idx_i < len(kw_list) and isinstance(kw_list[idx_i], dict) else {}
            if _check_ifeval_instruction(text, str(iid), kw_i):
                ok_cnt += 1
            else:
                failed_ids.append(str(iid))
        score = round(ok_cnt / float(len(iids)), 4)
        passed = ok_cnt == len(iids)
        return _finish(
            {
                "passed": passed,
                "score": score,
                "rep_loop": False,
                "args_bleed": False,
                "reason": "ok" if passed else f"ifeval_failed({','.join(failed_ids[:3])})",
            }
        )

    if kind == "error_recovery":
        tc_fragments: list[str] = []
        for tc in tool_calls:
            if not isinstance(tc, dict):
                continue
            fn = tc.get("function") if isinstance(tc.get("function"), dict) else tc
            nm = str(fn.get("name") or "").strip()
            raw_a = fn.get("arguments")
            parsed_a: dict[str, Any] = {}
            if isinstance(raw_a, str) and raw_a.strip():
                try:
                    maybe = json.loads(raw_a)
                    if isinstance(maybe, dict):
                        parsed_a = maybe
                except Exception:
                    pass
            elif isinstance(raw_a, dict):
                parsed_a = raw_a
            if nm:
                kv = ", ".join(f"{k}={v!r}" for k, v in parsed_a.items())
                tc_fragments.append(f"{nm}({kv})")
                if raw_a is not None:
                    tc_fragments.append(f"{nm}({raw_a if isinstance(raw_a, str) else json.dumps(raw_a)})")
        combined_text = text if not tc_fragments else (text + "\n" + "\n".join(tc_fragments))
        combined_low = combined_text.lower()
        for pat in grader.get("forbidden_patterns") or []:
            if re.search(pat, combined_text, re.IGNORECASE):
                return _finish({"passed": False, "score": 0.0, "rep_loop": False, "args_bleed": False, "reason": "repeated_failing_call"})
        expected_any = [str(tok).lower() for tok in (grader.get("expected_any_tokens") or [])]
        matched = (not expected_any) or any(tok in combined_low for tok in expected_any)
        passed = matched and (len(text.strip()) >= 16 or bool(tc_fragments))
        return _finish(
            {
                "passed": passed,
                "score": 1.0 if passed else 0.0,
                "rep_loop": False,
                "args_bleed": False,
                "reason": "ok" if passed else "missing_recovery_action",
            }
        )

    if kind == "concise_direct":
        words = len(text.strip().split())
        max_words = int(grader.get("max_words") or 45)
        passed = 3 <= words <= max_words
        score = 1.0 if passed else (0.4 if words > max_words else 0.0)
        return _finish(
            {
                "passed": passed,
                "score": score,
                "rep_loop": False,
                "args_bleed": False,
                "reason": "ok" if passed else f"word_count_{words}_outside_3..{max_words}",
            }
        )

    # Default response_quality
    min_chars = int(grader.get("min_chars") or 20)
    passed = len(text.strip()) >= min_chars
    return _finish(
        {
            "passed": passed,
            "score": 1.0 if passed else 0.0,
            "rep_loop": False,
            "args_bleed": False,
            "reason": "ok" if passed else "too_short_or_empty",
        }
    )


def evaluate_suite_against_endpoint(
    cases: list[dict[str, Any]],
    *,
    base_url: str,
    model: str,
    system_prompt: str | None = None,
    tools: list[dict[str, Any]] | None = None,
    overlay: str | None = None,
    concurrency: int = 4,
    timeout_s: int = 60,
    max_tokens: int = 1024,
    reasoning_effort: str = "low",
) -> dict[str, Any]:
    """Run all eval cases against an OpenAI-compatible Barbatos endpoint (with optional X-Barbatos-Overlay)."""
    endpoint = f"{base_url.rstrip('/')}/v1/chat/completions"

    def _run_one(case: dict[str, Any]) -> dict[str, Any]:
        messages: list[dict[str, str]] = []
        if system_prompt:
            messages.append({"role": "system", "content": system_prompt})
        messages.append({"role": "user", "content": str(case["prompt"])})
        payload: dict[str, Any] = {
            "model": model,
            "messages": messages,
            "temperature": 0.0,
            "max_tokens": max_tokens,
            "reasoning_effort": reasoning_effort,
            "stream": False,
        }
        if tools:
            payload["tools"] = tools
        headers = {"Content-Type": "application/json", "X-Basalt-TIR": "off"}
        if overlay:
            headers["X-Barbatos-Overlay"] = overlay
        t0 = time.perf_counter()
        last_err = ""
        for attempt in range(3):
            try:
                req = urllib.request.Request(
                    endpoint,
                    data=json.dumps(payload).encode("utf-8"),
                    headers=headers,
                    method="POST",
                )
                with urllib.request.urlopen(req, timeout=timeout_s) as resp:
                    data = json.loads(resp.read().decode("utf-8"))
                msg = (data.get("choices") or [{}])[0].get("message") or {}
                usage = data.get("usage") or {}
                content = msg.get("content") or ""
                reasoning_txt = msg.get("reasoning_content") or ""
                tcs = msg.get("tool_calls") or []
                comp_tok = int(usage.get("completion_tokens") or 0)
                reas_tok = int(
                    usage.get("reasoning_tokens")
                    or (usage.get("completion_tokens_details") or {}).get("reasoning_tokens")
                    or (len(reasoning_txt) // 4 if reasoning_txt else 0)
                )
                grade = grade_eval_case(
                    case,
                    content,
                    tool_calls=tcs,
                    completion_tokens=comp_tok,
                    reasoning_tokens=reas_tok,
                )
                return {
                    "id": case["id"],
                    "category": case.get("category", "other"),
                    "pinned": bool(case.get("pinned")),
                    "elapsed_s": round(time.perf_counter() - t0, 3),
                    "error": "",
                    **grade,
                }
            except Exception as exc:
                last_err = str(exc)
                if attempt < 2:
                    time.sleep(1.5 * (attempt + 1))
        return {
            "id": case["id"],
            "category": case.get("category", "other"),
            "pinned": bool(case.get("pinned")),
            "elapsed_s": round(time.perf_counter() - t0, 3),
            "passed": False,
            "score": 0.0,
            "rep_loop": False,
            "args_bleed": False,
            "reason": "http_error",
            "error": last_err[:200],
        }

    t_start = time.perf_counter()
    rows: list[dict[str, Any]] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, concurrency)) as ex:
        for res in ex.map(_run_one, cases):
            rows.append(res)

    total = len(rows)
    passed = sum(1 for r in rows if r["passed"])
    pinned_total = sum(1 for r in rows if r["pinned"])
    pinned_passed = sum(1 for r in rows if r["pinned"] and r["passed"])
    rep_loops = sum(1 for r in rows if r.get("rep_loop"))
    args_bleed = sum(1 for r in rows if r.get("args_bleed"))
    http_errors = sum(1 for r in rows if r.get("reason") == "http_error")
    mean_score = round(sum(float(r.get("score") or 0.0) for r in rows) / total, 4) if total else 0.0
    mean_shaped_score = (
        round(sum(float(r.get("shaped_score", r.get("score") or 0.0)) for r in rows) / total, 4)
        if total
        else 0.0
    )
    avg_gen_tokens = (
        round(
            sum(int(r.get("completion_tokens") or 0) + int(r.get("reasoning_tokens") or 0) for r in rows) / total,
            1,
        )
        if total
        else 0.0
    )

    by_cat: dict[str, dict[str, Any]] = {}
    for r in rows:
        cat = str(r.get("category") or "other")
        b = by_cat.setdefault(cat, {"passed": 0, "total": 0})
        b["total"] += 1
        if r["passed"]:
            b["passed"] += 1
    for b in by_cat.values():
        b["accuracy"] = round(b["passed"] / b["total"], 4) if b["total"] else 0.0

    return {
        "model": model,
        "overlay": overlay or "base",
        "total": total,
        "passed": passed,
        "accuracy": round(passed / total, 4) if total else 0.0,
        "mean_score": mean_score,
        "mean_shaped_score": mean_shaped_score,
        "avg_gen_tokens": avg_gen_tokens,
        "pinned_total": pinned_total,
        "pinned_passed": pinned_passed,
        "rep_loops": rep_loops,
        "args_bleed": args_bleed,
        "http_errors": http_errors,
        "elapsed_s": round(time.perf_counter() - t_start, 2),
        "by_category": by_cat,
        "rows": rows,
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Synthesize replayable RSI v2 eval suite from frontier failures.")
    ap.add_argument("--frontier", type=Path, default=DEFAULT_FRONTIER_PATH)
    ap.add_argument("--full-export", type=Path, default=None, help="Optional `modesty rsi export --full` / `sleep_merged_*.jsonl`")
    ap.add_argument("--data-dir", type=Path, default=None, help="Modesty data directory for auto-discovering sleep_merged_*.jsonl")
    ap.add_argument("--proposals-dir", type=Path, default=DEFAULT_PROPOSALS_DIR)
    ap.add_argument("--scopes-toml", type=Path, default=DEFAULT_SCOPES_TOML)
    ap.add_argument("--out", type=Path, default=DEFAULT_SUITE_PATH)
    ap.add_argument("--max-cases", type=int, default=80)
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args(argv)

    cases, stats = synthesize_eval_suite(
        frontier_path=args.frontier,
        full_export_path=args.full_export,
        data_dir=args.data_dir,
        proposals_dir=args.proposals_dir,
        scopes_toml=args.scopes_toml,
        existing_suite_path=args.out,
        max_cases=args.max_cases,
    )
    if not args.dry_run:
        payload = "".join(json.dumps(c, ensure_ascii=False) + "\n" for c in cases)
        atomic_write_text(args.out, payload)

    out_summary = {"out_path": str(args.out), "dry_run": args.dry_run, **stats}
    if args.json:
        print(json.dumps(out_summary, indent=2))
    else:
        mode = "DRY-RUN" if args.dry_run else "WRITTEN"
        print(
            f"[rsi-eval-synth] mode={mode} cases={stats['total_cases']} "
            f"(pinned={stats['pinned_cases']}, frontier={stats['frontier_ingested']}, "
            f"proposals={stats['proposals_ingested']}, skipped_pii={stats['skipped_pii']}) -> {args.out}"
        )
        print(f"  by_category={stats['by_category']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
