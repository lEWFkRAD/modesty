#!/usr/bin/env python3
"""Unit tests for scripts/ci_local.py local CI gate runner."""
from __future__ import annotations

import contextlib
import io
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import ci_local  # noqa: E402


class MissingBinaryFailClosedTests(unittest.TestCase):
    def test_all_gates_fail_closed_when_tools_missing(self) -> None:
        gate_offline_cases = [
            ("fmt", ci_local.gate_fmt, "cargo"),
            ("scripts", ci_local.gate_scripts, "python"),
            ("desktop", ci_local.gate_desktop, "node"),
            ("rust-test", ci_local.gate_rust_test, "cargo"),
            ("clippy", ci_local.gate_clippy, "cargo"),
            ("rust-build", ci_local.gate_rust_build, "cargo"),
        ]
        for name, gate, tool in gate_offline_cases:
            with self.subTest(gate=name):
                log: list[str] = []
                with mock.patch.object(ci_local.shutil, "which", return_value=None):
                    ok = gate(log)
                self.assertFalse(ok, f"{name} must fail closed when {tool} is missing")
                self.assertTrue(
                    any(f"FAIL: {tool} not installed" in line for line in log),
                    f"expected clear FAIL message for {name}, got {log!r}",
                )


class DesktopGateTests(unittest.TestCase):
    def test_desktop_gate_runs_node_check_and_tests_never_npm(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tests_dir = root / "desktop" / "tests"
            tests_dir.mkdir(parents=True)
            (tests_dir / "b.test.mjs").write_text("", encoding="utf-8")
            (tests_dir / "a.test.mjs").write_text("", encoding="utf-8")
            calls: list[tuple[list[str], Path]] = []

            def fake_run(cmd: list[str], cwd: Path, log: list[str]) -> bool:
                calls.append((cmd, cwd))
                log.append(f"$ {' '.join(cmd)}")
                return True

            log: list[str] = []
            with mock.patch.object(ci_local, "ROOT", root), \
                 mock.patch.object(ci_local.shutil, "which", return_value="/usr/bin/node"), \
                 mock.patch.object(ci_local, "_run", side_effect=fake_run):
                ok = ci_local.gate_desktop(log)

            self.assertTrue(ok)
            self.assertEqual(len(calls), 2)
            self.assertEqual(calls[0][0], ["/usr/bin/node", "desktop/check.mjs"])
            self.assertEqual(
                calls[1][0],
                [
                    "/usr/bin/node",
                    "--test",
                    "desktop/tests/a.test.mjs",
                    "desktop/tests/b.test.mjs",
                ],
            )
            self.assertFalse(any("npm" in arg for cmd, _ in calls for arg in cmd))
            self.assertNotIn("SKIP", "\n".join(log))


class ScriptsGateTests(unittest.TestCase):
    def test_scripts_gate_runs_all_eight_modules(self) -> None:
        seen: list[list[str]] = []

        def fake_run(cmd: list[str], cwd: Path, log: list[str]) -> bool:
            seen.append(cmd)
            log.append(f"$ {' '.join(cmd)}")
            return True

        log: list[str] = []
        with mock.patch.object(ci_local, "_select_python", return_value="/usr/bin/python3"), \
             mock.patch.object(ci_local, "_run", side_effect=fake_run):
            ok = ci_local.gate_scripts(log)

        self.assertTrue(ok)
        modules = [cmd[3] for cmd in seen]
        self.assertEqual(modules, ci_local.SCRIPT_TEST_MODULES)
        self.assertIn("test_ci_local", modules)
        self.assertIn("test_triage_loop", modules)
        self.assertIn("test_modesty_sentinel", modules)
        self.assertIn("connectors.test_connectors", modules)


class OfflineFlagTests(unittest.TestCase):
    def test_offline_flag_propagates_to_cargo_commands(self) -> None:
        commands: list[list[str]] = []

        def fake_run(cmd: list[str], cwd: Path, log: list[str]) -> bool:
            commands.append(cmd)
            log.append(f"$ {' '.join(cmd)}")
            return True

        argv = ["ci_local.py", "--gates", "fmt,rust-test,clippy", "--offline"]
        with mock.patch.object(sys, "argv", argv), \
             mock.patch.object(ci_local.shutil, "which", return_value="/usr/bin/cargo"), \
             mock.patch.object(ci_local, "_run", side_effect=fake_run), \
             contextlib.redirect_stdout(io.StringIO()):
            rc = ci_local.main()

        self.assertEqual(rc, 0)
        self.assertEqual(len(commands), 3)
        self.assertEqual(commands[0], ["cargo", "fmt", "--all", "--", "--check"])
        for cmd in commands[1:]:
            self.assertIn("--offline", cmd, f"missing --offline in {cmd}")

    def test_default_omits_offline_flag(self) -> None:
        commands: list[list[str]] = []

        def fake_run(cmd: list[str], cwd: Path, log: list[str]) -> bool:
            commands.append(cmd)
            log.append(f"$ {' '.join(cmd)}")
            return True

        argv = ["ci_local.py", "--gates", "rust-test"]
        with mock.patch.object(sys, "argv", argv), \
             mock.patch.object(ci_local.shutil, "which", return_value="/usr/bin/cargo"), \
             mock.patch.object(ci_local, "_run", side_effect=fake_run), \
             contextlib.redirect_stdout(io.StringIO()):
            rc = ci_local.main()

        self.assertEqual(rc, 0)
        self.assertEqual(commands, [["cargo", "test", "--workspace"]])


class HygieneGateTests(unittest.TestCase):
    def test_hygiene_gate_rejects_forbidden_internal_identifier_in_prod_crate(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            src = root / "crates" / "modesty-core" / "src"
            src.mkdir(parents=True)
            (src / "scopes.rs").write_text('let p = "~/contoso-ledger";\n', encoding="utf-8")
            (src / "tests.rs").write_text('let p = "~/contoso-ledger";\n', encoding="utf-8")
            log: list[str] = []
            with mock.patch.object(ci_local, "ROOT", root):
                ok = ci_local.gate_hygiene(log)
            self.assertFalse(ok)
            self.assertTrue(any("scopes.rs:1:" in line for line in log))
            self.assertFalse(any("tests.rs" in line for line in log))

    def test_hygiene_gate_passes_on_clean_crates(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            src = root / "crates" / "modesty-core" / "src"
            src.mkdir(parents=True)
            (src / "scopes.rs").write_text('let p = "~/Documents";\n', encoding="utf-8")
            log: list[str] = []
            with mock.patch.object(ci_local, "ROOT", root):
                ok = ci_local.gate_hygiene(log)
            self.assertTrue(ok)


class UnknownGateTests(unittest.TestCase):
    def test_unknown_gate_exits_2(self) -> None:
        argv = ["ci_local.py", "--gates", "does-not-exist"]
        stderr = io.StringIO()
        with mock.patch.object(sys, "argv", argv), contextlib.redirect_stderr(stderr):
            rc = ci_local.main()
        self.assertEqual(rc, 2)
        self.assertIn("unknown gate", stderr.getvalue())


if __name__ == "__main__":
    unittest.main()
