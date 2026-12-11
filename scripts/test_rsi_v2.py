#!/usr/bin/env python3
"""Unit tests for RSI v2 Phase 1 (coevolution_router hygiene) & Phase 2 (eval synth + fast loop)."""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import coevolution_router as cr  # noqa: E402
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

        # 2. Negation-aware tir_adoption
        tir_case = {
            "id": "tir_neg_test",
            "category": "tir_routing",
            "grader": {
                "kind": "tir_adoption",
                "preferred_tools": ["fs_inspect", "read_file", "search_files"],
                "discouraged_tools": ["terminal", "exec_command"],
            },
        }
        g_good = synth.grade_eval_case(tir_case, "Use `search_files` and avoid `terminal`.")
        g_bad = synth.grade_eval_case(tir_case, "First call `read_file`, then run `terminal` to grep.")
        self.assertTrue(g_good["passed"])
        self.assertFalse(g_bad["passed"])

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


if __name__ == "__main__":
    unittest.main()
