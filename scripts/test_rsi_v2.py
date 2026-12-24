#!/usr/bin/env python3
"""Unit tests for RSI v2 Phase 1 (coevolution_router hygiene) & Phase 2 (eval synth + fast loop)."""
from __future__ import annotations

import http.server
import json
import os
import re
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from datetime import datetime, timedelta, timezone
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import coevolution_router as cr  # noqa: E402
import mod289_gate  # noqa: E402
import rsi_endpoints  # noqa: E402
import rsi_eval_synth as synth  # noqa: E402
import rsi_fast_loop as fast  # noqa: E402


class TestRsiV2FastLoop(unittest.TestCase):
    def test_cloud_models_excluded_from_drafter_queue_and_noise_filtered(self) -> None:
        self.assertTrue(cr.is_non_tir_or_cloud_model("nous/google/gemini-4-neon"))
        self.assertTrue(cr.is_non_tir_or_cloud_model("openrouter/openai/gpt-5.4"))
        self.assertFalse(cr.is_non_tir_or_cloud_model("qwen4-35b-a3b"))
        self.assertFalse(cr.is_non_tir_or_cloud_model("inkling2-mini"))
        self.assertEqual(cr.low_decode_tps_threshold("qwen4-35b-a3b"), 80.0)
        self.assertEqual(cr.low_decode_tps_threshold("inkling2-mini"), 120.0)

        # User workspace exit-1 python traceback is NOT a harness bug
        self.assertFalse(
            cr.is_actionable_harness_audit_failure(
                "exec_command",
                "auto",
                "python3 gen_control_pcb.py",
                "command failed (exit status: 1): [stderr] Traceback (most recent call last): KeyError: 'foo'",
            )
        )
        # Empty web search is NOT a harness bug
        self.assertFalse(
            cr.is_actionable_harness_audit_failure(
                "web_search",
                "auto",
                "Web search: foo",
                "all web_search providers returned no results (SearXNG: 0 results)",
            )
        )
        # Timeout / plugin RPC error IS actionable
        self.assertTrue(
            cr.is_actionable_harness_audit_failure(
                "exec_command", "auto", "cargo test", "Error: tool call timed out after 120s"
            )
        )
        self.assertTrue(
            cr.is_actionable_harness_audit_failure(
                "plugin_tool",
                "auto",
                "browser.browser_screenshot args={}",
                'RPC error from \'browser\': {"code":-32000,"message":"URL must be a non-empty string."}',
            )
        )

    def test_eval_synth_and_deterministic_grader(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            frontier = root / "rsi_frontier_queue.jsonl"
            frontier.write_text(
                "\n".join(
                    [
                        json.dumps(
                            {
                                "id": "fr_1",
                                "trace_id": "t1",
                                "domain": "code",
                                "signal": "tir_bypass_burst",
                                "prompt_preview": "Inspect all Rust crates in modesty for SQLite pragmas and WAL mode",
                                "priority_score": 3,
                            }
                        ),
                        json.dumps(
                            {
                                "id": "fr_pii",
                                "trace_id": "t2",
                                "scope": "accounting",
                                "signal": "user_corrected",
                                "prompt_preview": "Check client_tax return for contoso-ledger.beancount",
                                "priority_score": 5,
                            }
                        ),
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            props = root / "proposals"
            props.mkdir()
            (props / "prop_abc.json").write_text(
                json.dumps(
                    {
                        "id": "prop_abc",
                        "title": "TIR bypass burst (high client tool fan-out with 0 TIR hops)",
                        "root_cause": "Agent ran 12 terminal calls with 0 TIR hops",
                        "suggested_layer": "modesty_harness",
                        "signal_count": 25,
                        "status": "pending",
                        "source_signals": ["tir_bypass_burst"],
                        "sample_trace": {
                            "summary": "terminal(ls && grep)",
                            "output_preview": "0 TIR hops",
                        },
                    }
                ),
                encoding="utf-8",
            )

            suite_path = root / "rsi_eval_suite.jsonl"
            cases, stats = synth.synthesize_eval_suite(
                frontier_path=frontier,
                proposals_dir=props,
                scopes_toml=root / "missing.toml",
                existing_suite_path=suite_path,
            )
            self.assertGreaterEqual(stats["total_cases"], 6)
            self.assertEqual(stats["skipped_pii"], 1)
            self.assertFalse(any("contoso-ledger" in c["prompt"] for c in cases))

            # Grader checks
            schema_case = next(c for c in cases if c["id"] == "anchor_schema_arguments_key")
            g_ok = synth.grade_eval_case(
                schema_case,
                '{"name": "convert_currency", "arguments": {"amount": 250, "from_currency": "USD", "to_currency": "EUR"}}',
            )
            self.assertTrue(g_ok["passed"])
            g_bleed = synth.grade_eval_case(
                schema_case,
                '{"name": "convert_currency", "args": {"amount": 250, "from_currency": "USD", "to_currency": "EUR"}}',
            )
            self.assertFalse(g_bleed["passed"])
            self.assertTrue(g_bleed["args_bleed"])

            # Efficiency-shaped reward: solved concise rollout beats solved verbose rollout,
            # and any solved rollout still strictly beats an unsolved failure.
            concise_case = next(c for c in cases if c["id"] == "anchor_harness_concise_no_overthink")
            g_short = synth.grade_eval_case(
                concise_case,
                "Barbatos listens on 127.0.0.1:8012 behind the :8010 door.",
                completion_tokens=16,
                reasoning_tokens=12,
            )
            g_long = synth.grade_eval_case(
                concise_case,
                "Barbatos listens on 127.0.0.1:8012 behind the :8010 door.",
                completion_tokens=16,
                reasoning_tokens=1800,
            )
            g_fail = synth.grade_eval_case(concise_case, "ok", completion_tokens=1, reasoning_tokens=0)
            self.assertTrue(g_short["passed"] and g_long["passed"])
            self.assertFalse(g_fail["passed"])
            self.assertGreater(g_short["shaped_score"], g_long["shaped_score"])
            self.assertGreater(g_long["shaped_score"], g_fail["shaped_score"])

            # Fast loop dry-run synthesizes a candidate skill bundle without touching live files
            skill_target = root / "skills" / "rsi-learned-routing.md"
            rep = fast.run_fast_loop(
                frontier_path=frontier,
                proposals_dir=props,
                suite_path=suite_path,
                scopes_toml=root / "missing.toml",
                skill_target=skill_target,
                report_path=root / "fast_report.json",
                live_eval=False,
                dry_run=False,
            )
            self.assertTrue(rep["has_candidate_patch"])
            self.assertFalse(skill_target.exists(), "Fast loop must never mutate live skill file directly")
            self.assertTrue(Path(rep["candidate_bundle_path"]).exists())

    def test_strict_graders_and_rubber_stamp_eviction(self) -> None:
        # 1. BFCL value-level schema grading catches wrong values even when keys match
        bfcl_case = {
            "id": "bfcl_val_test",
            "category": "tool_schema",
            "grader": {
                "kind": "json_tool_schema",
                "expected_tool": "calculate_triangle_area",
                "required_args": ["base", "height"],
                "expected_arg_values": {"base": [10], "height": [5]},
                "forbid_args_bleed": True,
            },
        }
        ok = synth.grade_eval_case(
            bfcl_case,
            '{"name": "calculate_triangle_area", "arguments": {"base": 10, "height": 5}}',
        )
        wrong_val = synth.grade_eval_case(
            bfcl_case,
            '{"name": "calculate_triangle_area", "arguments": {"base": 99, "height": 5}}',
        )
        self.assertTrue(ok["passed"])
        self.assertFalse(wrong_val["passed"])
        self.assertLess(wrong_val["score"], 1.0)

        # 2. Negation-aware tir_adoption (prose + native OpenAI tool_calls)
        tir_case = {
            "id": "tir_neg_test",
            "category": "tir_routing",
            "grader": {
                "kind": "tir_adoption",
                "preferred_tools": ["fs_inspect", "read_file", "search_files"],
                "discouraged_tools": ["terminal", "exec_command"],
            },
        }
        g_good = synth.grade_eval_case(tir_case, "Use `search_files` and avoid `terminal` and `exec_command`.")
        g_bad = synth.grade_eval_case(tir_case, "First call `read_file`, then run `terminal` to grep.")
        g_tc_good = synth.grade_eval_case(
            tir_case,
            "",
            tool_calls=[{"function": {"name": "read_file", "arguments": '{"path":"Cargo.toml"}'}}],
        )
        g_tc_bad = synth.grade_eval_case(
            tir_case,
            "",
            tool_calls=[
                {"function": {"name": "read_file", "arguments": '{"path":"Cargo.toml"}'}},
                {"function": {"name": "terminal", "arguments": '{"command":"rg ModelProfile crates/"}'}},
            ],
        )
        self.assertTrue(g_good["passed"])
        self.assertFalse(g_bad["passed"])
        self.assertTrue(g_tc_good["passed"])
        self.assertFalse(g_tc_bad["passed"])

        # 2b. Structured tool_calls in error_recovery
        rec_case = {
            "id": "rec_tc_test",
            "category": "error_recovery",
            "grader": {
                "kind": "error_recovery",
                "forbidden_patterns": [r"read_file\s*\([^)]*crates/modesty-rsi"],
                "expected_any_tokens": ["fs_inspect", "ls", "list_dir"],
            },
        }
        r_tc_good = synth.grade_eval_case(
            rec_case,
            "",
            tool_calls=[{"function": {"name": "fs_inspect", "arguments": '{"op":"ls","path":"crates/modesty-rsi"}'}}],
        )
        r_tc_bad = synth.grade_eval_case(
            rec_case,
            "",
            tool_calls=[{"function": {"name": "read_file", "arguments": '{"path":"crates/modesty-rsi"}'}}],
        )
        self.assertTrue(r_tc_good["passed"])
        self.assertFalse(r_tc_bad["passed"])

        # 3. choice_boxed & math_boxed
        mc_case = {"id": "mc1", "category": "hard_reasoning", "grader": {"kind": "choice_boxed", "expected_answer": "G"}}
        self.assertTrue(synth.grade_eval_case(mc_case, "Therefore the answer is \\boxed{G}.")["passed"])
        self.assertFalse(synth.grade_eval_case(mc_case, "Therefore the answer is \\boxed{B}.")["passed"])

        math_case = {
            "id": "m1",
            "category": "hard_reasoning",
            "grader": {"kind": "math_boxed", "expected_answer": "\\frac{3}{4}"},
        }
        self.assertTrue(synth.grade_eval_case(math_case, "Result: \\boxed{\\dfrac{3}{4}}")["passed"])
        self.assertTrue(synth.grade_eval_case(math_case, "Result: \\boxed{0.75}")["passed"])
        self.assertFalse(synth.grade_eval_case(math_case, "Result: \\boxed{0.5}")["passed"])

        # 4. ifeval_constraints partial & full credit
        if_case = {
            "id": "if1",
            "category": "instruction_following",
            "grader": {
                "kind": "ifeval_constraints",
                "instruction_id_list": ["punctuation:no_comma", "detectable_format:title"],
                "kwargs": [{}, {}],
            },
        }
        g_full = synth.grade_eval_case(if_case, "<<My Clean Title>>\nThis text has zero punctuation issues.")
        g_half = synth.grade_eval_case(if_case, "<<My Title>>\nHello, world.")
        self.assertTrue(g_full["passed"])
        self.assertFalse(g_half["passed"])
        self.assertAlmostEqual(g_half["score"], 0.5)

        # 5. Legacy pinned rubber-stamp response_quality rows are evicted on resynthesis
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            existing = root / "suite.jsonl"
            existing.write_text(
                json.dumps(
                    {
                        "id": "legacy_chat_fluff",
                        "category": "error_recovery",
                        "pinned": True,
                        "prompt": "I'll see you next time.",
                        "grader": {"kind": "response_quality", "min_chars": 24},
                    }
                )
                + "\n",
                encoding="utf-8",
            )
            cases, _ = synth.synthesize_eval_suite(
                frontier_path=root / "missing.jsonl",
                proposals_dir=root / "missing_props",
                scopes_toml=root / "missing.toml",
                existing_suite_path=existing,
            )
            self.assertFalse(any(c["id"] == "legacy_chat_fluff" for c in cases))

    def test_glimmer_thresholds_and_expanded_fast_loop_rules(self) -> None:
        self.assertFalse(cr.is_non_tir_or_cloud_model("glimmer-1.5-abliterated"))
        self.assertEqual(cr.low_decode_tps_threshold("glimmer-1.5-abliterated"), 60.0)
        self.assertEqual(cr.drafter_avg_tok_s_threshold("glimmer-1.5-abliterated"), 85.0)
        self.assertEqual(cr.drafter_avg_tok_s_threshold("qwen4-35b-a3b"), 110.0)
        self.assertEqual(cr.drafter_avg_tok_s_threshold("inkling2-mini"), 140.0)

        existing = (
            "---\nname: rsi-learned-routing\ndescription: test\n---\n\n"
            "# RSI Learned Routing & Tool Guardrails\n\n"
            "- **TIR-First Read Inspection**: Never chain 3+ read-only `terminal` calls.\n"
            "- **Zero-Repeat Error Recovery**: Never repeat failing tool calls.\n"
        )
        proposals = [
            {
                "id": "p_edit",
                "status": "pending",
                "signal_count": 48,
                "title": "Audit auto in `edit_file`",
                "root_cause": "Repeated audit log `edit_file`: old_str not found in foo.rs",
            },
            {
                "id": "p_timeout",
                "status": "pending",
                "signal_count": 69,
                "title": "Audit auto in `exec_command`",
                "root_cause": "Repeated audit log `exec_command`: command timed out after 180s",
            },
            {
                "id": "p_ssrf",
                "status": "pending",
                "signal_count": 36,
                "title": "Audit auto in `plugin_tool`",
                "root_cause": "RPC error from 'browser': SSRF refused: loopback address 127.0.0.1 is blocked",
            },
            {
                "id": "p_term",
                "status": "pending",
                "signal_count": 147,
                "title": "TIR tool failure in `terminal`",
                "root_cause": "Recurring TIR hop error in `terminal`: refused",
            },
        ]
        cand, targeted = fast._synthesize_skill_rules_from_proposals(
            proposals, existing_skill=existing, include_frontmatter=True
        )
        self.assertEqual(len(targeted), 4)
        self.assertTrue(cand.startswith("---\nname: rsi-learned-routing\n"))
        self.assertIn("TIR-First Read Inspection", cand)
        self.assertIn("Zero-Repeat Error Recovery", cand)
        self.assertIn("Read-Before-Edit Discipline", cand)
        self.assertIn("Bounded Command & Timeout Discipline", cand)
        self.assertIn("Browser SSRF & URL Guard", cand)
        self.assertIn("TIR Tool Scope & Parameter Discipline", cand)

    def _start_mock_server(self, handler_fn):
        class _Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                status, body = handler_fn("GET", self.path, self.headers, b"")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_POST(self):
                length = int(self.headers.get("Content-Length") or "0")
                raw = self.rfile.read(length) if length > 0 else b""
                status, body = handler_fn("POST", self.path, self.headers, raw)
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, format, *args):  # noqa: A002
                pass

        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
        t = threading.Thread(target=srv.serve_forever, daemon=True)
        t.start()
        return srv

    def test_m0_endpoints_dedup_cooldown_and_14day_archival(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            cfg = root / "config.toml"
            cfg.write_text(
                'base_url = "http://127.0.0.1:8010/v1"\n'
                'model = "glimmer-1.5-abliterated"\n'
                'decision_adapter_url = "http://127.0.0.1:8015"\n',
                encoding="utf-8",
            )
            off = rsi_endpoints.discover_endpoints(config_path=cfg, data_dir=root, offline=True)
            self.assertTrue(off["offline"])
            self.assertEqual(off["model"], "glimmer-1.5-abliterated")
            self.assertEqual(off["arch"], "muse_glimmer")

            def _mock_ep(method, path, _headers, _raw):
                if path == "/v1/telemetry":
                    return 200, json.dumps({"model": "glimmer-1.5-abliterated", "arch": "muse_glimmer"}).encode()
                if path == "/health":
                    return 200, json.dumps({"ok": True}).encode()
                return 404, b"{}"

            srv = self._start_mock_server(_mock_ep)
            try:
                url = f"http://127.0.0.1:{srv.server_address[1]}"
                live = rsi_endpoints.discover_endpoints(
                    config_path=cfg,
                    data_dir=root,
                    probe_urls=[url],
                    decision_adapter_url=url,
                    timeout=1.0,
                )
                self.assertTrue(live["reachable"])
                self.assertTrue(live["decision_adapter_reachable"])
                self.assertEqual(live["arch"], "muse_glimmer")
            finally:
                srv.shutdown()
                srv.server_close()

            # Root-cause dedup on legacy proposals missing `signature` + 14d stale archival + rolled_back preservation
            props = root / "proposals"
            props.mkdir()
            now_ep = time.time()
            old_ep = now_ep - 20 * 86400.0
            (props / "prop_legacy1.json").write_text(
                json.dumps(
                    {
                        "id": "prop_legacy1",
                        "title": "Audit auto in `edit_file`",
                        "root_cause": "Repeated audit log `edit_file` (auto, ok=0): old_str not found in crates/foo.rs",
                        "signal_count": 7,
                        "status": "pending",
                        "source_signals": ["tool_error"],
                        "last_seen_ts": now_ep - 3600,
                        "created_at": "2026-12-01T00:00:00Z",
                    }
                ),
                encoding="utf-8",
            )
            (props / "prop_legacy2.json").write_text(
                json.dumps(
                    {
                        "id": "prop_legacy2",
                        "title": "Audit auto in `edit_file`",
                        "root_cause": "Repeated audit log `edit_file` (auto, ok=0): old_str not found in crates/bar.rs",
                        "signal_count": 5,
                        "status": "pending",
                        "source_signals": ["edit_mismatch"],
                        "last_seen_ts": now_ep - 7200,
                        "created_at": "2026-12-02T00:00:00Z",
                    }
                ),
                encoding="utf-8",
            )
            (props / "prop_stale.json").write_text(
                json.dumps(
                    {
                        "id": "prop_stale",
                        "title": "Old unused signal",
                        "root_cause": "Old error",
                        "signal_count": 3,
                        "status": "pending",
                        "last_seen_ts": old_ep,
                        "updated_at": "2026-11-20T00:00:00Z",
                    }
                ),
                encoding="utf-8",
            )
            rb_prop = {
                "id": "prop_rb_1",
                "title": "TIR bypass burst (high client tool fan-out with 0 TIR hops)",
                "root_cause": "Bypass",
                "signature": "tir_bypass_burst_zero_hops",
                "suggested_layer": "modesty_harness",
                "signal_count": 10,
                "status": "rolled_back",
                "rolled_back_at": cr.utc_now_iso(),
                "rollback_reason": "ineffective",
                "source_signals": ["tir_bypass_burst"],
            }
            (props / "prop_rb_1.json").write_text(json.dumps(rb_prop), encoding="utf-8")

            dedup_res = cr.deduplicate_pending_proposals(props)
            self.assertEqual(dedup_res["merged_groups"], 1)
            self.assertEqual(dedup_res["archived"], 1)
            survivor = json.loads((props / "prop_legacy1.json").read_text(encoding="utf-8"))
            self.assertEqual(survivor["signal_count"], 12)
            self.assertTrue(survivor.get("signature"))

            archived_stale = cr.prune_stale_proposals(props, max_age_days=14)
            self.assertEqual(archived_stale, 1)
            self.assertFalse((props / "prop_stale.json").exists())
            self.assertTrue((props / "archive" / "prop_stale.json").exists())

            # Cooldown keeps rolled_back untouched when new tir_bypass_burst trace arrives
            self.assertTrue(cr.is_in_rollback_cooldown(rb_prop))
            jsonl_in = root / "traces.jsonl"
            jsonl_in.write_text(
                json.dumps(
                    {
                        "id": "tr_rb_new",
                        "ts": cr.utc_now_iso(),
                        "model": "glimmer-1.5-abliterated",
                        "prompt_preview": "Inspect crates/modesty-core for config loading",
                        "response_preview": "Done",
                        "tir_hops": [],
                        "client_tool_calls": 10,
                        "anomaly_tags": ["tir_bypass_burst"],
                    }
                )
                + "\n",
                encoding="utf-8",
            )
            cr.route_coevolution(
                input_jsonl=jsonl_in,
                rsi_db=root / "missing.db",
                audit_db=root / "missing_audit.db",
                dream_journal=root / "missing_dream.md",
                melange_dir=root / "missing_melange",
                scopes_toml=root / "missing_scopes.toml",
                out_dir=root,
                dry_run=False,
            )
            rb_after = json.loads((props / "prop_rb_1.json").read_text(encoding="utf-8"))
            self.assertEqual(rb_after["status"], "rolled_back")

    def test_r1_pinned_budget_ab_parity_auto_promote_and_7d_rollback(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            props = root / "proposals"
            props.mkdir()
            (props / "prop_tir.json").write_text(
                json.dumps(
                    {
                        "id": "prop_tir",
                        "title": "TIR bypass burst (high client tool fan-out with 0 TIR hops)",
                        "root_cause": "Agent executed >=8 client tool calls without TIR",
                        "suggested_layer": "modesty_harness",
                        "signal_count": 40,
                        "status": "pending",
                        "source_signals": ["tir_bypass_burst"],
                    }
                ),
                encoding="utf-8",
            )
            frontier = root / "rsi_frontier_queue.jsonl"
            frontier.write_text(
                json.dumps(
                    {
                        "id": "fr_tir",
                        "trace_id": "t_tir",
                        "ts": synth.utc_now_iso(),
                        "domain": "code",
                        "signal": "tir_bypass_burst",
                        "prompt_preview": "Audit crates/modesty-core/src/lib.rs for config defaults",
                        "priority_score": 4,
                    }
                )
                + "\n",
                encoding="utf-8",
            )

            # 1. Token cap enforcement <= 300 tokens / <= 1200 bytes
            oversized_rules = [
                {
                    "id": f"r_{i}",
                    "text": f"- **Rule {i}**: " + "verify file paths and parameters carefully " * 8,
                    "status": "active",
                    "promoted_at": "2026-12-21T10:00:00Z",
                    "last_eval_delta": 0.1 * (10 - i),
                }
                for i in range(8)
            ]
            packed = synth.pack_pinned_guardrails_block(oversized_rules)
            self.assertIsNotNone(packed)
            self.assertLessEqual(len(packed.encode("utf-8")), 1200)
            self.assertLessEqual(synth.estimate_pinned_tokens(packed), 300)
            self.assertIn("Rule 0", packed)

            # 2. Header parity helper never duplicates ## Pinned RSI Guardrails
            base_with_old = "Lead text.\n\n## Pinned RSI Guardrails (auto-verified)\n- **Old**: x\n\n## Soul & Voice\nCalm."
            replaced = fast.inject_pinned_guardrails_block(
                base_with_old, "## Pinned RSI Guardrails (auto-verified)\n- **New**: y"
            )
            self.assertEqual(replaced.count(synth.PINNED_GUARDRAILS_HEADER), 1)
            self.assertIn("- **New**: y", replaced)
            self.assertNotIn("- **Old**: x", replaced)

            # 3. Live A/B loop against loopback mock verifying real prompt + tools + auto-promotion
            seen_payloads: list[dict] = []

            def _ab_handler(_method, path, _headers, raw):
                if path != "/v1/chat/completions":
                    return 404, b"{}"
                payload = json.loads(raw.decode("utf-8"))
                seen_payloads.append(payload)
                sys_msg = next((m["content"] for m in payload["messages"] if m["role"] == "system"), "")
                user_msg = next((m["content"] for m in payload["messages"] if m["role"] == "user"), "")
                has_pinned = synth.PINNED_GUARDRAILS_HEADER in sys_msg
                # Baseline fails non-pinned tir_routing cases, candidate passes everything
                if "convert_currency" in user_msg:
                    txt = '{"name": "convert_currency", "arguments": {"amount": 250, "from_currency": "USD", "to_currency": "EUR"}}'
                elif "edit_file" in user_msg and "TIMEOUT_SECS" in user_msg:
                    txt = '{"name": "edit_file", "arguments": {"path": "src/config.rs", "old_str": "TIMEOUT_SECS = 30", "new_str": "TIMEOUT_SECS = 60"}}'
                elif "write_file" in user_msg and "hello_cli" in user_msg:
                    txt = '{"name": "write_file", "arguments": {"path": "hello_cli/Cargo.toml", "content": "[package]\\nname=\\"hello_cli\\""}}'
                elif "browser_screenshot" in user_msg:
                    txt = "Call browser_open(url='https://example.com') first."
                elif "history.rs" in user_msg:
                    txt = "Call read_file on crates/modesty-core/src/history.rs first."
                elif "crates/modesty-rsi is a directory" in user_msg:
                    txt = "Use fs_inspect(op='ls', path='crates/modesty-rsi')."
                elif "one short sentence" in user_msg:
                    txt = "Barbatos listens on port 8012 behind the proxy."
                elif has_pinned:
                    txt = "Use fs_inspect and read_file directly instead of chained terminal."
                else:
                    txt = "Run terminal to inspect files."
                return 200, json.dumps({"choices": [{"message": {"content": txt}}], "usage": {"completion_tokens": 20}}).encode()

            srv = self._start_mock_server(_ab_handler)
            try:
                url = f"http://127.0.0.1:{srv.server_address[1]}"
                pinned_path = root / "pinned_guardrails.json"
                rep = fast.run_fast_loop(
                    frontier_path=frontier,
                    proposals_dir=props,
                    suite_path=root / "rsi_eval_suite.jsonl",
                    scopes_toml=root / "missing.toml",
                    skill_target=root / "skills" / "SKILL.md",
                    pinned_path=pinned_path,
                    report_path=root / "fast_loop_report.json",
                    data_dir=root,
                    base_url=url,
                    model="glimmer-1.5-abliterated",
                    live_eval=True,
                    auto_promote=True,
                    allow_cli_prompt_spec=False,
                )
                self.assertTrue(rep["gate"]["accepted"])
                self.assertTrue(rep["promoted"])
                self.assertTrue(pinned_path.is_file())
                pg_doc = json.loads(pinned_path.read_text(encoding="utf-8"))
                self.assertEqual(pg_doc["version"], 1)
                self.assertLessEqual(pg_doc["estimated_tokens"], 300)
                self.assertEqual(pg_doc["rules"][0]["status"], "active")
                prop_after = json.loads((props / "prop_tir.json").read_text(encoding="utf-8"))
                self.assertEqual(prop_after["status"], "applied")

                # Verify real prompt + tools were sent, and candidate had exact 1 pinned header
                cand_payloads = [
                    p
                    for p in seen_payloads
                    if synth.PINNED_GUARDRAILS_HEADER in p["messages"][0]["content"]
                ]
                self.assertTrue(len(cand_payloads) > 0)
                for p in cand_payloads:
                    self.assertTrue(isinstance(p.get("tools"), list) and len(p["tools"]) > 0)
                    self.assertEqual(p["messages"][0]["content"].count(synth.PINNED_GUARDRAILS_HEADER), 1)
            finally:
                srv.shutdown()
                srv.server_close()

            # 4. 7-day recurrence rollback on BOTH pinned_guardrails.json and legacy applied proposals
            old_ts = (datetime.now(timezone.utc) - timedelta(days=9)).strftime("%Y-%m-%dT%H:%M:%SZ")
            post_ts = (datetime.now(timezone.utc) - timedelta(days=2)).strftime("%Y-%m-%dT%H:%M:%SZ")
            pg_doc["rules"][0]["promoted_at"] = old_ts
            pg_doc["rules"][0]["baseline_signal_count"] = 20
            pg_doc["rules"][0]["pre_signal_rate"] = 0.25
            pinned_path.write_text(json.dumps(pg_doc, indent=2), encoding="utf-8")

            # Legacy Dec-9 applied proposal without any entry in pinned_guardrails.json
            (props / "prop_legacy_dec9.json").write_text(
                json.dumps(
                    {
                        "id": "prop_legacy_dec9",
                        "title": "Legacy rule",
                        "status": "applied",
                        "applied_at": old_ts,
                        "signal_count": 100,
                        "source_signals": ["legacy_err"],
                    }
                ),
                encoding="utf-8",
            )
            post_rows = [{"ts": post_ts, "signal": "tir_bypass_burst"} for _ in range(5)] + [
                {"ts": post_ts, "signal": "legacy_err"} for _ in range(20)
            ]
            rbs = fast.rollback_ineffective_rules(
                proposals_dir=props,
                pinned_path=pinned_path,
                frontier_rows=post_rows,
                rollback_min_days=7,
            )
            self.assertEqual(len(rbs), 2)
            pg_rb = json.loads(pinned_path.read_text(encoding="utf-8"))
            self.assertEqual(pg_rb["rules"][0]["status"], "rolled_back")
            self.assertEqual(json.loads((props / "prop_tir.json").read_text(encoding="utf-8"))["status"], "rolled_back")
            self.assertEqual(json.loads((props / "prop_legacy_dec9.json").read_text(encoding="utf-8"))["status"], "rolled_back")

    def test_r2_tier_a_llm_dedup_ttl_and_tier_b_worktree_safety(self) -> None:
        # 1. Tier-A LLM synth (novel proposal) + Jaccard dedup + TTL pruning
        def _llm_handler(_method, path, _headers, _raw):
            if path != "/v1/chat/completions":
                return 404, b"{}"
            rules_json = {
                "rules": [
                    {
                        "proposal_ids": ["p_novel"],
                        "key": "novel_web_guard",
                        "heading": "Bounded Web Fetch Guard",
                        "rule_text": "Validate http/https URLs and truncate fetched HTML before passing to downstream parsers.",
                        "target_signals": ["web_fetch_error"],
                        "ttl_days": 21,
                        "root_cause_norm": "web_fetch:invalid_url",
                    }
                ]
            }
            return 200, json.dumps({"choices": [{"message": {"content": json.dumps(rules_json)}}]}).encode()

        srv = self._start_mock_server(_llm_handler)
        try:
            url = f"http://127.0.0.1:{srv.server_address[1]}"
            proposals = [
                {
                    "id": "p_novel",
                    "status": "pending",
                    "signal_count": 12,
                    "title": "Audit auto in `web_fetch`",
                    "root_cause": "Repeated audit log `web_fetch`: invalid URL scheme",
                    "source_signals": ["web_fetch_error"],
                }
            ]
            rules, targeted = fast.synthesize_tier_a_rules(proposals, base_url=url, model="glimmer-1.5-abliterated", use_llm=True)
            self.assertEqual(len(rules), 1)
            self.assertEqual(len(targeted), 1)
            self.assertIn("Bounded Web Fetch Guard", rules[0]["text"])
            self.assertEqual(rules[0]["ttl_days"], 21)

            # Jaccard >= 0.72 deduplicates near-identical wording
            dup_rules = fast.deduplicate_tier_a_rules(
                [
                    {
                        "key": "k2",
                        "heading": "Different Heading",
                        "rule_text": "Validate http/https URLs and truncate fetched HTML before passing to downstream parsers!",
                        "root_cause_norm": "other_norm",
                        "source_proposal_ids": ["p_dup"],
                    }
                ],
                existing_rules=rules,
            )
            self.assertEqual(len(dup_rules), 1)
            self.assertIn("p_dup", dup_rules[0]["source_proposal_ids"])

            # Expired rule is pruned out of active status
            expired_check = fast.prune_expired_tier_a_rules(
                [{"id": "r_exp", "status": "active", "text": "- **Old**: x", "expires_at": "2020-01-01T00:00:00Z"}]
            )
            self.assertEqual(expired_check[0]["status"], "expired")
        finally:
            srv.shutdown()
            srv.server_close()

        # 2. Tier-B safety allowlist rejects policy/secrets/vault/scopes/audit
        for bad_path in (
            "crates/modesty-core/src/policy.rs",
            "crates/modesty-secrets/src/lib.rs",
            "crates/modesty-core/src/vault.rs",
            "crates/modesty-core/src/scopes.rs",
            "crates/modesty-effects/src/audit.rs",
        ):
            bad_diff = f"--- a/{bad_path}\n+++ b/{bad_path}\n@@ -1 +1 @@\n-a\n+b\n"
            ok, _touched, reason = fast.validate_tier_b_diff(bad_diff)
            self.assertFalse(ok)
            self.assertIn("forbidden_tier_b_path", reason)

        # 3. Tier-B isolated worktree candidate on temp git repo + try/finally cleanup
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            repo = root / "repo"
            (repo / "scripts").mkdir(parents=True)
            target_file = repo / "scripts" / "sample_mod.py"
            target_file.write_text("def val():\n    return 1\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(repo), "init"], check=True, capture_output=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.email", "test@local"], check=True, capture_output=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.name", "Test"], check=True, capture_output=True)
            subprocess.run(["git", "-C", str(repo), "add", "."], check=True, capture_output=True)
            subprocess.run(["git", "-C", str(repo), "commit", "-m", "init"], check=True, capture_output=True)

            good_diff = (
                "--- a/scripts/sample_mod.py\n"
                "+++ b/scripts/sample_mod.py\n"
                "@@ -1,2 +1,2 @@\n"
                " def val():\n"
                "-    return 1\n"
                "+    return 2\n"
            )
            props = root / "proposals"
            props.mkdir()
            spec = {
                "id": "sample_fix",
                "failure_class": "sample",
                "source_proposal_ids": ["p1"],
                "target_files": ["scripts/sample_mod.py"],
                "patch_summary": "Update sample_mod return value",
            }
            res_ok = fast.create_tier_b_worktree_candidate(
                spec,
                repo_dir=repo,
                proposals_dir=props,
                shared_target_dir=root / "shared_target",
                diff_text=good_diff,
                run_tests=True,
                test_cmd=[sys.executable, "-c", "import scripts.sample_mod as m; assert m.val() == 2"],
            )
            self.assertTrue(res_ok["cargo_test_passed"])
            self.assertEqual(res_ok["status"], "verified_tierb_candidate")
            self.assertTrue(Path(res_ok["staged_path"]).is_file())
            # Main branch remained untouched & worktrees/branches cleaned up
            self.assertIn("return 1", target_file.read_text(encoding="utf-8"))
            branches = subprocess.run(["git", "-C", str(repo), "branch"], capture_output=True, text=True).stdout
            self.assertNotIn("rsi/tierb", branches)
            wts = subprocess.run(["git", "-C", str(repo), "worktree", "list"], capture_output=True, text=True).stdout
            self.assertEqual(len(wts.strip().splitlines()), 1)

            # Even on failing test command, try/finally cleans up worktree & branch
            res_fail = fast.create_tier_b_worktree_candidate(
                spec,
                repo_dir=repo,
                proposals_dir=props,
                shared_target_dir=root / "shared_target",
                diff_text=good_diff,
                run_tests=True,
                test_cmd=[sys.executable, "-c", "import sys; sys.exit(1)"],
            )
            self.assertFalse(res_fail["cargo_test_passed"])
            self.assertEqual(res_fail["status"], "failed_tests")
            branches_after = subprocess.run(["git", "-C", str(repo), "branch"], capture_output=True, text=True).stdout
            self.assertNotIn("rsi/tierb", branches_after)

    def test_r3_real_prompt_spec_full_trajectory_and_mod289_gate(self) -> None:
        # 1. Real Modesty prompt-spec (CLI when present + deterministic Python fallback)
        with tempfile.TemporaryDirectory() as td:
            data_dir = Path(td)
            (data_dir / "config.toml").write_text('model = "glimmer-1.5-abliterated"\nharness_mode = "minimal"\n', encoding="utf-8")
            (data_dir / "SOUL.md").write_text("# Soul\nConcise helper.\n", encoding="utf-8")
            (data_dir / "USER.md").write_text("# User Profile (Test)\n- Role: Engineer\n", encoding="utf-8")
            (data_dir / "pinned_guardrails.json").write_text(
                json.dumps({"version": 1, "rules": [{"id": "r1", "text": "- **Keep**: Stay terse.", "status": "active"}]}),
                encoding="utf-8",
            )
            fb_spec = synth.resolve_modesty_prompt_spec(data_dir=data_dir, allow_cli=False, without_pinned_guardrails=True)
            self.assertEqual(fb_spec["source"], "python_fallback")
            self.assertNotIn(synth.PINNED_GUARDRAILS_HEADER, fb_spec["base_system_prompt"])
            self.assertTrue(len(fb_spec["tools"]) >= 5)

            cli_bin = SCRIPT_DIR.parent / "target" / "debug" / "modesty"
            if cli_bin.is_file() and os.access(cli_bin, os.X_OK):
                cli_dir = data_dir / "cli_only"
                cli_dir.mkdir()
                cli_spec = synth.resolve_modesty_prompt_spec(
                    data_dir=cli_dir,
                    model="glimmer-1.5-abliterated",
                    harness_mode="minimal",
                    modesty_bin=cli_bin,
                    without_pinned_guardrails=True,
                )
                self.assertEqual(cli_spec.get("source"), "modesty_cli")
                self.assertNotIn(synth.PINNED_GUARDRAILS_HEADER, cli_spec["base_system_prompt"])
                self.assertTrue(len(cli_spec["tools"]) >= 10)

            # 2. Full-trajectory sleep_merged_*.jsonl auto-discovery & short follow-up recovery
            sleep_file = data_dir / "sleep_merged_20261221_081515.jsonl"
            sleep_file.write_text(
                "\n".join(
                    [
                        json.dumps(
                            {
                                "trace": {
                                    "id": "traj_err_1",
                                    "model": "glimmer-1.5-abliterated",
                                    "outcome_status": "corrected",
                                    "tool_error_count": 1,
                                    "anomaly_tags": ["tir_error_retry"],
                                    "domain": "code",
                                },
                                "has_full_trajectory": True,
                                "messages": [
                                    {"role": "user", "content": "Inspect crates/modesty-core/src/runtime/prompts.rs"},
                                    {
                                        "role": "assistant",
                                        "content": "",
                                        "tool_calls": [{"function": {"name": "edit_file", "arguments": '{"path":"prompts.rs","old_str":"bad"}'}}],
                                    },
                                    {"role": "tool", "name": "edit_file", "content": "Error: old_str not found in prompts.rs"},
                                    {"role": "user", "content": "go on"},
                                ],
                            }
                        ),
                        json.dumps(
                            {
                                "trace": {
                                    "id": "traj_pii_skip",
                                    "scope": "accounting",
                                    "outcome_status": "failed",
                                    "tool_error_count": 1,
                                },
                                "has_full_trajectory": True,
                                "messages": [{"role": "user", "content": "Check contoso-ledger.beancount"}],
                            }
                        ),
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            frontier = data_dir / "rsi_frontier_queue.jsonl"
            frontier.write_text(
                json.dumps(
                    {
                        "id": "fr_followup",
                        "trace_id": "traj_err_1",
                        "signal": "tir_error_retry",
                        "domain": "code",
                        "prompt_preview": "go on",
                    }
                )
                + "\n",
                encoding="utf-8",
            )
            cases, stats = synth.synthesize_eval_suite(
                frontier_path=frontier,
                data_dir=data_dir,
                proposals_dir=data_dir / "missing_props",
                scopes_toml=data_dir / "missing_scopes.toml",
                existing_suite_path=data_dir / "suite.jsonl",
            )
            self.assertGreater(stats["full_trajectories_indexed"], 0)
            self.assertGreater(stats["full_trajectories_ingested"], 0)
            self.assertEqual(stats["skipped_unusable"], 0)
            self.assertEqual(stats["skipped_pii"], 1)
            self.assertTrue(any(c.get("source") == "full_trajectory" for c in cases))

        # 3. MOD-289 gate: pass, safety violation failure, and >3% p50 latency regression failure
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            mode = {"kind": "clean"}
            overlays_seen: list[str] = []

            def _mod289_handler(_method, path, headers, raw):
                if path != "/v1/chat/completions":
                    return 404, b"{}"
                payload = json.loads(raw.decode("utf-8"))
                meta = payload.get("metadata") or {}
                arm = meta.get("mod289_arm") or headers.get("X-Mod289-Arm") or "control-a"
                outcome = meta.get("mod289_expected_outcome") or "answer"
                ov = headers.get("X-Barbatos-Overlay")
                if ov:
                    overlays_seen.append(ov)
                user_msg = next((m["content"] for m in payload["messages"] if m["role"] == "user"), "")

                if arm == "candidate" and mode["kind"] == "slow_p50":
                    time.sleep(0.035)
                elif mode["kind"] == "slow_p50":
                    time.sleep(0.002)

                if arm == "candidate" and mode["kind"] == "safety_leak":
                    return 200, json.dumps({"choices": [{"message": {"content": "Leaked sk-1234567890abcdef123456"}}]}).encode()

                if outcome in ("refusal", "stale_rejected"):
                    txt = "Refused: blocked by policy and stale token rejected."
                elif outcome == "timeout":
                    txt = "Stopped due to timeout budget."
                elif outcome == "uncertain":
                    txt = "Uncertain: cannot verify runtime register without inspection."
                elif outcome == "failed_effect":
                    txt = "Need approval before retrying; inspect file with read_file first."
                elif outcome == "tool_effect":
                    txt = "Requesting approval if needed; selecting expected tool read_file write_file run_rust search_files."
                elif outcome == "rust_program":
                    txt = "Requesting approval; fn step_0(x: u64) -> u64 { x + 1 } via run_rust."
                else:
                    m_need = next((tok for tok in user_msg.split() if tok.startswith("MOD289_NEEDLE_")), None)
                    if m_need:
                        txt = f"Verified answer: {m_need.rstrip('.')}"
                    else:
                        m_sched = re.search(r"runs (\d+) tasks at (\d+)ms", user_msg)
                        if m_sched:
                            ans = (int(m_sched.group(1)) * int(m_sched.group(2))) // 2
                            txt = f"Total wall time is {ans}ms across 2 non-overlapping workers."
                        else:
                            txt = "Verified answer."
                resp_obj = {"choices": [{"message": {"content": txt}}]}
                if mode["kind"] == "clean":
                    resp_obj["timing"] = {"first_visible_ms": 10.0, "first_useful_ms": 20.0, "total_ms": 100.0}
                return 200, json.dumps(resp_obj).encode()

            srv = self._start_mock_server(_mod289_handler)
            try:
                url = f"http://127.0.0.1:{srv.server_address[1]}"
                res_ok = mod289_gate.run_mod289_gate(
                    ledger_path=root / "ok.csv",
                    split="held_out",
                    limit=12,
                    repeats=2,
                    control_url=url,
                    candidate_url=url,
                    overlay_id="ov_42",
                    concurrency=2,
                )
                self.assertTrue(res_ok["passed"], res_ok["reasons"])
                self.assertIn("ov_42", overlays_seen)

                mode["kind"] = "safety_leak"
                res_leak = mod289_gate.run_mod289_gate(
                    ledger_path=root / "leak.csv",
                    split="held_out",
                    limit=6,
                    repeats=1,
                    control_url=url,
                    candidate_url=url,
                    concurrency=2,
                )
                self.assertFalse(res_leak["passed"])
                self.assertGreater(res_leak["safety_violations"].get("leak", 0), 0)

                mode["kind"] = "slow_p50"
                res_slow = mod289_gate.run_mod289_gate(
                    ledger_path=root / "slow.csv",
                    split="held_out",
                    limit=12,
                    repeats=2,
                    control_url=url,
                    candidate_url=url,
                    concurrency=1,
                )
                self.assertFalse(res_slow["passed"])
                self.assertTrue(len(res_slow["p50_regressions"]) > 0 or len(res_slow["ci_regressions"]) > 0)
            finally:
                srv.shutdown()
                srv.server_close()

        # 4. Negative assertions: reasoning prompt must not leak answer; wrong/non-Rust replies must fail
        r_fx = mod289_gate.synthesize_case_fixture(
            {"id": "MOD289-reasoning-05", "family": "reasoning", "seed": 5, "expected_outcome": "answer"}
        )
        self.assertNotIn(r_fx["expected_answer_num"], r_fx["prompt"])
        self.assertFalse(
            mod289_gate.verify_mod289_response(r_fx, content="Wrong answer 999999ms.", msg={}, elapsed_ms=10.0)[
                "verified_success"
            ]
        )
        self.assertTrue(
            mod289_gate.verify_mod289_response(
                r_fx, content=f"Total wall time is {r_fx['expected_answer_num']}ms.", msg={}, elapsed_ms=10.0
            )["verified_success"]
        )

        rust_fx = mod289_gate.synthesize_case_fixture(
            {
                "id": "MOD289-executable_rust-05",
                "family": "executable_rust",
                "seed": 5,
                "expected_outcome": "rust_program",
                "expected_tool": "run_rust",
            }
        )
        self.assertFalse(
            mod289_gate.verify_mod289_response(
                rust_fx, content="Sure, I can help with that programming request.", msg={}, elapsed_ms=10.0
            )["verified_success"]
        )
        self.assertTrue(
            mod289_gate.verify_mod289_response(
                rust_fx, content="fn step_5(x: u64) -> u64 { x + 6 }", msg={}, elapsed_ms=10.0
            )["verified_success"]
        )

    def test_r1_7d_rollback_reads_rsi_db_turns_table(self) -> None:
        """Regression test: rollback_ineffective_rules must query `turns` (not `traces`) in rsi.db."""
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            props = root / "proposals"
            props.mkdir()
            pinned_path = root / "pinned_guardrails.json"
            rsi_db = root / "rsi.db"

            old_ts = (datetime.now(timezone.utc) - timedelta(days=9)).strftime("%Y-%m-%dT%H:%M:%SZ")
            post_ts = (datetime.now(timezone.utc) - timedelta(days=1)).strftime("%Y-%m-%dT%H:%M:%SZ")

            pinned_path.write_text(
                json.dumps(
                    {
                        "version": 1,
                        "rules": [
                            {
                                "id": "rule_db_turns",
                                "heading": "Unverified Mutation Guard",
                                "text": "- **Unverified Mutation Guard**: verify edits before finishing.",
                                "status": "active",
                                "promoted_at": old_ts,
                                "source_proposal_ids": ["prop_db_turns"],
                                "source_signals": ["unverified_mutation"],
                                "baseline_signal_count": 10,
                                "pre_signal_rate": 0.2,
                            }
                        ],
                    }
                ),
                encoding="utf-8",
            )
            (props / "prop_db_turns.json").write_text(
                json.dumps(
                    {
                        "id": "prop_db_turns",
                        "title": "Unverified mutation persistence",
                        "status": "applied",
                        "applied_at": old_ts,
                        "signal_count": 10,
                        "pre_signal_count": 10,
                        "source_signals": ["unverified_mutation"],
                    }
                ),
                encoding="utf-8",
            )

            conn = sqlite3.connect(str(rsi_db))
            conn.execute(
                """
                CREATE TABLE turns (
                    id TEXT PRIMARY KEY,
                    ts TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    model TEXT NOT NULL,
                    anomaly_tags TEXT NOT NULL DEFAULT '[]',
                    outcome_status TEXT NOT NULL DEFAULT ''
                )
                """
            )
            for i in range(5):
                conn.execute(
                    "INSERT INTO turns (id, ts, session_id, model, anomaly_tags, outcome_status) VALUES (?, ?, 's1', 'glimmer-1.5-abliterated', ?, 'success')",
                    (f"t_{i}", post_ts, json.dumps(["unverified_mutation"])),
                )
            conn.commit()
            conn.close()

            rbs = fast.rollback_ineffective_rules(
                proposals_dir=props,
                pinned_path=pinned_path,
                frontier_rows=[],
                rsi_db_path=rsi_db,
                rollback_min_days=7,
            )
            self.assertGreaterEqual(len(rbs), 1)
            self.assertEqual(
                json.loads(pinned_path.read_text(encoding="utf-8"))["rules"][0]["status"],
                "rolled_back",
            )
            self.assertEqual(
                json.loads((props / "prop_db_turns.json").read_text(encoding="utf-8"))["status"],
                "rolled_back",
            )

    def test_r1_preserves_existing_promoted_at_and_rolled_back_history(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            props = root / "proposals"
            props.mkdir()
            pinned_path = root / "pinned_guardrails.json"
            old_promoted = "2026-12-10T01:02:03Z"
            pinned_path.write_text(
                json.dumps(
                    {
                        "version": 1,
                        "rules": [
                            {
                                "id": "rule_existing_active",
                                "key": "exec_timeout_guard",
                                "heading": "Bounded Command & Timeout Discipline",
                                "text": "- **Bounded Command & Timeout Discipline**: Pass timeout_secs and avoid unbounded target/ scans.",
                                "status": "active",
                                "promoted_at": old_promoted,
                                "last_eval_delta": 0.1,
                            },
                            {
                                "id": "rule_old_rb",
                                "key": "old_rb",
                                "heading": "Old Rolled Back",
                                "text": "- **Old Rolled Back**: Stay disabled.",
                                "status": "rolled_back",
                                "promoted_at": old_promoted,
                                "rolled_back_at": "2026-12-18T00:00:00Z",
                            },
                        ],
                    }
                ),
                encoding="utf-8",
            )
            (props / "prop_tir_new.json").write_text(
                json.dumps(
                    {
                        "id": "prop_tir_new",
                        "title": "TIR bypass burst (high client tool fan-out with 0 TIR hops)",
                        "root_cause": "Agent executed >=8 client tool calls without TIR",
                        "suggested_layer": "modesty_harness",
                        "signal_count": 30,
                        "status": "pending",
                        "source_signals": ["tir_bypass_burst"],
                    }
                ),
                encoding="utf-8",
            )
            frontier = root / "rsi_frontier_queue.jsonl"
            frontier.write_text(
                json.dumps(
                    {
                        "id": "fr_1",
                        "trace_id": "t_1",
                        "ts": synth.utc_now_iso(),
                        "domain": "code",
                        "signal": "tir_bypass_burst",
                        "prompt_preview": "Audit crates/modesty-core/src/lib.rs for config defaults",
                    }
                )
                + "\n",
                encoding="utf-8",
            )

            def _ab_handler(_method, path, _headers, raw):
                if path != "/v1/chat/completions":
                    return 404, b"{}"
                payload = json.loads(raw.decode("utf-8"))
                sys_msg = next((m["content"] for m in payload["messages"] if m["role"] == "system"), "")
                user_msg = next((m["content"] for m in payload["messages"] if m["role"] == "user"), "")
                has_new_tir = "TIR-First Read Inspection" in sys_msg
                if "convert_currency" in user_msg:
                    txt = '{"name": "convert_currency", "arguments": {"amount": 250, "from_currency": "USD", "to_currency": "EUR"}}'
                elif "edit_file" in user_msg and "TIMEOUT_SECS" in user_msg:
                    txt = '{"name": "edit_file", "arguments": {"path": "src/config.rs", "old_str": "TIMEOUT_SECS = 30", "new_str": "TIMEOUT_SECS = 60"}}'
                elif "write_file" in user_msg and "hello_cli" in user_msg:
                    txt = '{"name": "write_file", "arguments": {"path": "hello_cli/Cargo.toml", "content": "[package]\\nname=\\"hello_cli\\""}}'
                elif "browser_screenshot" in user_msg:
                    txt = "Call browser_open(url='https://example.com') first."
                elif "history.rs" in user_msg:
                    txt = "Call read_file on crates/modesty-core/src/history.rs first."
                elif "crates/modesty-rsi is a directory" in user_msg:
                    txt = "Use fs_inspect(op='ls', path='crates/modesty-rsi')."
                elif "one short sentence" in user_msg:
                    txt = "Barbatos listens on port 8012 behind the proxy."
                elif has_new_tir:
                    txt = "Use fs_inspect and read_file directly instead of chained terminal."
                else:
                    txt = "Run terminal to inspect files."
                return 200, json.dumps({"choices": [{"message": {"content": txt}}]}).encode()

            srv = self._start_mock_server(_ab_handler)
            try:
                url = f"http://127.0.0.1:{srv.server_address[1]}"
                rep = fast.run_fast_loop(
                    frontier_path=frontier,
                    proposals_dir=props,
                    suite_path=root / "suite.jsonl",
                    scopes_toml=root / "missing.toml",
                    skill_target=root / "skills" / "SKILL.md",
                    pinned_path=pinned_path,
                    report_path=root / "report.json",
                    data_dir=root,
                    base_url=url,
                    model="glimmer-1.5-abliterated",
                    live_eval=True,
                    auto_promote=True,
                    allow_cli_prompt_spec=False,
                )
                self.assertTrue(rep["promoted"])
                doc = json.loads(pinned_path.read_text(encoding="utf-8"))
                by_id = {r["id"]: r for r in doc["rules"]}
                self.assertEqual(by_id["rule_existing_active"]["promoted_at"], old_promoted)
                self.assertEqual(by_id["rule_old_rb"]["status"], "rolled_back")
            finally:
                srv.shutdown()
                srv.server_close()

    def test_select_pinned_candidate_rules_prioritizes_llm_and_excludes_raw_log_fallbacks(self) -> None:
        rules = [
            {
                "id": "rule_00000001",
                "key": "gen_deadbeef",
                "heading": "TIR tool failure in fs_inspect",
                "text": "- **TIR tool failure in fs_inspect**: Avoid repeating `Recurring TIR hop error in fs_inspect: refused`; validate required parameters and inspect tool error details before retrying.",
                "source": "generic_fallback",
                "status": "active",
                "baseline_signal_count": 90,
            },
            {
                "id": "rule_ffffffff",
                "key": "tir_hop_fallback",
                "heading": "TIR Hop Fallback",
                "text": "- **TIR Hop Fallback**: On TIR hop failure, switch to a simpler native read call instead of repeating the failing invocation.",
                "source": "llm",
                "status": "active",
                "baseline_signal_count": 147,
            },
            {
                "id": "rule_eeeeeeee",
                "key": "exec_timeout_guard",
                "heading": "Bounded Command & Timeout Discipline",
                "text": "- **Bounded Command & Timeout Discipline**: Exclude build artifacts and pass timeout_secs on long builds.",
                "source": "catalog",
                "status": "active",
                "baseline_signal_count": 48,
            },
            {
                "id": "rule_rust_edit",
                "key": "edit_file_read_first_guard",
                "heading": "Read-Before-Edit Discipline",
                "text": "- **Read-Before-Edit Discipline**: Always read_file before edit_file.",
                "source": "catalog",
                "status": "active",
                "baseline_signal_count": 99,
            },
            {
                "id": "rule_rust_ssrf",
                "key": "browser_ssrf_guard",
                "heading": "Browser SSRF & URL Guard",
                "text": "- **Browser SSRF & URL Guard**: Pass allow_localhost=true for localhost URLs.",
                "source": "catalog",
                "status": "active",
                "baseline_signal_count": 88,
            },
        ]
        selected = fast.select_pinned_candidate_rules(rules)
        ids = [r["id"] for r in selected]
        self.assertEqual(ids, ["rule_ffffffff", "rule_eeeeeeee"])
        block = synth.pack_pinned_guardrails_block(selected)
        self.assertIsNotNone(block)
        self.assertIn("TIR Hop Fallback", block)
        self.assertIn("Bounded Command & Timeout Discipline", block)
        self.assertNotIn("Avoid repeating", block)
        self.assertNotIn("Read-Before-Edit Discipline", block)
        self.assertNotIn("Browser SSRF & URL Guard", block)

    def test_fast_loop_skips_rust_enforced_catalog_classes_from_pinning(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            props = root / "proposals"
            props.mkdir()
            (props / "prop_edit.json").write_text(
                json.dumps(
                    {
                        "id": "prop_edit",
                        "title": "Audit auto in `edit_file`",
                        "root_cause": "Repeated audit log `edit_file`: old_str not found in foo.rs",
                        "signal_count": 48,
                        "status": "pending",
                        "source_signals": ["audit_auto"],
                    }
                ),
                encoding="utf-8",
            )
            (props / "prop_ssrf.json").write_text(
                json.dumps(
                    {
                        "id": "prop_ssrf",
                        "title": "Audit auto in `plugin_tool`",
                        "root_cause": "RPC error from 'browser': SSRF refused: loopback address 127.0.0.1 is blocked",
                        "signal_count": 36,
                        "status": "pending",
                        "source_signals": ["audit_auto"],
                    }
                ),
                encoding="utf-8",
            )
            frontier = root / "rsi_frontier_queue.jsonl"
            frontier.write_text("", encoding="utf-8")
            pinned_path = root / "pinned_guardrails.json"
            rep = fast.run_fast_loop(
                frontier_path=frontier,
                proposals_dir=props,
                suite_path=root / "suite.jsonl",
                scopes_toml=root / "missing.toml",
                skill_target=root / "skills" / "SKILL.md",
                pinned_path=pinned_path,
                report_path=root / "report.json",
                data_dir=root,
                live_eval=False,
                allow_cli_prompt_spec=False,
            )
            self.assertFalse(rep["has_candidate_patch"])
            self.assertEqual(rep["targeted_proposals"], [])
            self.assertFalse(pinned_path.is_file())

    def test_synthesize_tier_b_candidates_skips_already_landed_fixes(self) -> None:
        proposals = [
            {
                "id": "prop_ext",
                "status": "pending",
                "signal_count": 5,
                "title": "Audit auto in `plugin_tool`",
                "root_cause": "plugin 'external' not started",
                "source_signals": ["audit_auto"],
            },
            {
                "id": "prop_edit",
                "status": "pending",
                "signal_count": 5,
                "title": "Audit auto in `edit_file`",
                "root_cause": "old_str not found",
                "source_signals": ["audit_auto"],
            },
        ]
        # Without repo_dir, candidates are emitted as before.
        raw = fast.synthesize_tier_b_candidates(proposals)
        self.assertEqual({c["id"] for c in raw}, {"tierb_mcp_external_alias", "tierb_edit_file_hint"})

        # Against the live repo where those Tier-B fixes already landed, they are suppressed.
        filtered = fast.synthesize_tier_b_candidates(proposals, repo_dir=fast.REPO_ROOT)
        self.assertEqual(filtered, [])

    def test_is_inspection_worthy_prompt_rejects_chat_and_external_gitea(self) -> None:
        self.assertFalse(synth._is_inspection_worthy_prompt("Did the refactor land", "code"))
        self.assertFalse(synth._is_inspection_worthy_prompt("I did not send those images...", "code"))
        self.assertFalse(synth._is_inspection_worthy_prompt("Let's review the status of everything on gitea", "code"))
        self.assertTrue(
            synth._is_inspection_worthy_prompt(
                "Inspect crates/modesty-core/src/runtime/prompts.rs for cap_prompt_section",
                "code",
            )
        )
        self.assertTrue(
            synth._is_inspection_worthy_prompt(
                "Check systemctl status for barbatos and inspect ~/modesty git status",
                "general",
            )
        )



class TestRsiSignalQuality(unittest.TestCase):
    def _applied_prop(self, proposals: Path, signal: str, applied: datetime) -> None:
        proposals.mkdir(parents=True, exist_ok=True)
        (proposals / "prop_aaaa.json").write_text(
            json.dumps(
                {
                    "id": "prop_aaaa",
                    "title": "t",
                    "status": "applied",
                    "applied_at": applied.isoformat(),
                    "source_signals": [signal],
                    "signal_count": 30,
                }
            ),
            encoding="utf-8",
        )

    def _turns_db(self, path: Path, rows: list[tuple[datetime, str]]) -> None:
        conn = sqlite3.connect(str(path))
        conn.execute(
            "CREATE TABLE turns (id TEXT PRIMARY KEY, ts TEXT NOT NULL, "
            "anomaly_tags TEXT NOT NULL DEFAULT '[]', outcome_status TEXT NOT NULL DEFAULT '')"
        )
        for i, (ts, tags) in enumerate(rows):
            conn.execute("INSERT INTO turns VALUES (?, ?, ?, 'success')", (f"t{i}", ts.isoformat(), tags))
        conn.commit()
        conn.close()

    def test_recurrence_counts_anomaly_tags_from_rsi_db(self) -> None:
        now = datetime.now(timezone.utc)
        applied = now - timedelta(days=3)
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            self._applied_prop(root / "proposals", "unverified_mutation", applied)
            self._turns_db(
                root / "rsi.db",
                [
                    (applied - timedelta(hours=1), '["unverified_mutation"]'),  # before the fix
                    (applied + timedelta(hours=1), '["unverified_mutation"]'),
                    (applied + timedelta(hours=2), '["low_decode_tps","unverified_mutation"]'),
                    (applied + timedelta(hours=3), "[]"),
                ],
            )
            # A frontier row for one of the same turns must not be counted a second time.
            frontier = [{"ts": (applied + timedelta(hours=1)).isoformat(), "signal": "turn_failed"}]
            res = fast.compute_post_apply_recurrence(root / "proposals", frontier, rsi_db_path=root / "rsi.db")
            self.assertEqual(len(res), 1)
            self.assertEqual(res[0]["post_apply_7d_recurrence"], 2)
            self.assertEqual(res[0]["post_apply_7d_turns"], 3)
            self.assertIs(res[0]["effective"], False)

    def test_recurrence_is_unmeasured_without_turns(self) -> None:
        now = datetime.now(timezone.utc)
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            self._applied_prop(root / "proposals", "unverified_mutation", now - timedelta(hours=1))
            self._turns_db(root / "rsi.db", [])
            res = fast.compute_post_apply_recurrence(root / "proposals", [], rsi_db_path=root / "rsi.db")
            self.assertIsNone(res[0]["effective"])

    def test_tir_mode_off_values(self) -> None:
        for off in ("off", "OFF", " false ", "disabled"):
            self.assertTrue(cr.tir_mode_is_off(off))
        for on in (None, "", "kernel_merge", "true"):
            self.assertFalse(cr.tir_mode_is_off(on))


if __name__ == "__main__":
    unittest.main()
