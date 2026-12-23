#!/usr/bin/env python3
"""Unit tests for the offline licenses gate in scripts/ci_local.py."""
from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import ci_local  # noqa: E402


def _make_valid_repo_fixture(root: Path, packages: list[dict] | None = None) -> str:
    (root / "deny.toml").write_text(
        '[licenses]\n'
        'version = 2\n'
        'confidence-threshold = 0.8\n'
        'unused-allowed-license = "warn"\n'
        'allow = [\n'
        '  "MIT", "Apache-2.0", "Apache-2.0 WITH LLVM-exception",\n'
        '  "BSD-2-Clause", "BSD-3-Clause", "ISC", "Zlib", "Unicode-3.0",\n'
        '  "MPL-2.0", "CDLA-Permissive-2.0", "0BSD", "CC0-1.0", "MIT-0", "Unlicense"\n'
        ']\n',
        encoding="utf-8",
    )
    doc_body = (
        "cssparser cssparser-macros dtoa-short option-ext selectors r-efi ryu\n"
        "Chakra Petch Fraunces Nunito Lora Karla Atkinson Hyperlegible\n"
    )
    (root / "THIRD_PARTY_LICENSES.md").write_text(doc_body, encoding="utf-8")
    (root / "NOTICE").write_text(doc_body, encoding="utf-8")
    (root / "SECURITY.md").write_text(
        "Native tao and wry WebView, modesty-relay, security@onyxisystems.com\n",
        encoding="utf-8",
    )
    if packages is None:
        packages = [
            {"id": "ws#1", "name": "modesty-core", "version": "0.1.0", "license": None},
            {"id": "ext#1", "name": "cssparser", "version": "0.38.0", "license": "MPL-2.0"},
            {"id": "ext#2", "name": "r-efi", "version": "6.0.0", "license": "MIT OR Apache-2.0 OR LGPL-2.1-or-later"},
            {"id": "ext#3", "name": "ryu", "version": "1.0.23", "license": "Apache-2.0 OR BSL-1.0"},
            {"id": "ext#4", "name": "unicode-ident", "version": "1.0.0", "license": "(MIT OR Apache-2.0) AND Unicode-3.0"},
            {"id": "ext#5", "name": "target-lexicon", "version": "0.12.16", "license": "Apache-2.0 WITH LLVM-exception"},
            {"id": "ext#6", "name": "webpki-roots", "version": "1.0.12", "license": "CDLA-Permissive-2.0"},
        ]
    return json.dumps({"workspace_members": ["ws#1"], "packages": packages})


class SpdxEvaluatorTests(unittest.TestCase):
    ALLOWED = {
        "MIT",
        "Apache-2.0",
        "Apache-2.0 WITH LLVM-exception",
        "Unicode-3.0",
        "MPL-2.0",
        "CDLA-Permissive-2.0",
        "Zlib",
    }

    def test_accepts_permissive_and_or_with_expressions(self) -> None:
        cases = [
            "MIT",
            "MIT OR Apache-2.0",
            "MIT/Apache-2.0",
            "MIT OR Apache-2.0 OR LGPL-2.1-or-later",
            "Apache-2.0 OR BSL-1.0",
            "(MIT OR Apache-2.0) AND Unicode-3.0",
            "Apache-2.0 WITH LLVM-exception",
            "MPL-2.0",
            "CDLA-Permissive-2.0",
        ]
        for expr in cases:
            with self.subTest(expr=expr):
                self.assertTrue(ci_local.evaluate_spdx_expression(expr, self.ALLOWED))

    def test_rejects_disallowed_copyleft_and_empty(self) -> None:
        cases = [
            "",
            "   ",
            "GPL-3.0-only",
            "LGPL-2.1-or-later",
            "BSL-1.0",
            "MIT AND GPL-3.0-only",
            "(MIT OR Apache-2.0) AND BSL-1.0",
            "Apache-2.0 WITH Unknown-exception",
        ]
        for expr in cases:
            with self.subTest(expr=expr):
                self.assertFalse(ci_local.evaluate_spdx_expression(expr, self.ALLOWED))


class LicensesGateTests(unittest.TestCase):
    def test_missing_cargo_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _make_valid_repo_fixture(root)
            log: list[str] = []
            with mock.patch.object(ci_local, "ROOT", root), \
                 mock.patch.object(ci_local.shutil, "which", return_value=None):
                ok = ci_local.gate_licenses(log, offline=True)
            self.assertFalse(ok)
            self.assertTrue(any("FAIL: cargo not installed" in line for line in log))

    def test_invalid_v1_deny_toml_keys_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _make_valid_repo_fixture(root)
            (root / "deny.toml").write_text(
                '[licenses]\nversion = 2\nunlicensed = "deny"\nallow = ["MIT"]\n',
                encoding="utf-8",
            )
            log: list[str] = []
            with mock.patch.object(ci_local, "ROOT", root):
                ok = ci_local.gate_licenses(log, offline=True)
            self.assertFalse(ok)
            self.assertTrue(any("invalid cargo-deny v1 key" in line for line in log))

    def test_offline_flag_propagates_to_cargo_metadata(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            meta_json = _make_valid_repo_fixture(root)
            seen_cmds: list[list[str]] = []

            def fake_run(cmd: list[str], **kwargs) -> subprocess.CompletedProcess:
                seen_cmds.append(cmd)
                return subprocess.CompletedProcess(cmd, 0, stdout=meta_json, stderr="")

            for offline in (True, False):
                log: list[str] = []
                with mock.patch.object(ci_local, "ROOT", root), \
                     mock.patch.object(ci_local.shutil, "which", return_value="/usr/bin/cargo"), \
                     mock.patch.object(ci_local.subprocess, "run", side_effect=fake_run):
                    ok = ci_local.gate_licenses(log, offline=offline)
                self.assertTrue(ok, f"expected pass for offline={offline}, log={log}")

            self.assertEqual(
                seen_cmds[0],
                ["cargo", "metadata", "--format-version", "1", "--offline"],
            )
            self.assertEqual(
                seen_cmds[1],
                ["cargo", "metadata", "--format-version", "1"],
            )

    def test_disallowed_crate_license_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            meta_json = _make_valid_repo_fixture(
                root,
                packages=[
                    {"id": "ws#1", "name": "modesty-core", "version": "0.1.0", "license": None},
                    {"id": "ext#1", "name": "bad-crate", "version": "0.1.0", "license": "GPL-3.0-only"},
                ],
            )
            log: list[str] = []

            def fake_run(cmd: list[str], **kwargs) -> subprocess.CompletedProcess:
                return subprocess.CompletedProcess(cmd, 0, stdout=meta_json, stderr="")

            with mock.patch.object(ci_local, "ROOT", root), \
                 mock.patch.object(ci_local.shutil, "which", return_value="/usr/bin/cargo"), \
                 mock.patch.object(ci_local.subprocess, "run", side_effect=fake_run):
                ok = ci_local.gate_licenses(log, offline=True)
            self.assertFalse(ok)
            self.assertTrue(any("bad-crate" in line for line in log))

    def test_em_dash_or_electron_in_docs_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            meta_json = _make_valid_repo_fixture(root)
            (root / "NOTICE").write_text(
                (root / "NOTICE").read_text(encoding="utf-8") + "\u2014",
                encoding="utf-8",
            )
            log: list[str] = []

            def fake_run(cmd: list[str], **kwargs) -> subprocess.CompletedProcess:
                return subprocess.CompletedProcess(cmd, 0, stdout=meta_json, stderr="")

            with mock.patch.object(ci_local, "ROOT", root), \
                 mock.patch.object(ci_local.shutil, "which", return_value="/usr/bin/cargo"), \
                 mock.patch.object(ci_local.subprocess, "run", side_effect=fake_run):
                ok = ci_local.gate_licenses(log, offline=True)
            self.assertFalse(ok)
            self.assertTrue(any("em dash found in NOTICE" in line for line in log))


if __name__ == "__main__":
    unittest.main()
