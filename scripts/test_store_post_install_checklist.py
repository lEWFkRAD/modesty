#!/usr/bin/env python3
"""MOD-814: the Store post-install checklist and verifier stay in sync.

Guards the contract between docs/store-post-install-checklist.md and
deploy/windows/store/verify-store-install.ps1 so a future edit cannot drop a
required cold-install check (engine download/verify, idle hillclimb,
regression pass) or a pre-flight assertion.
"""
from __future__ import annotations

import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHECKLIST = ROOT / "docs" / "store-post-install-checklist.md"
VERIFIER = ROOT / "deploy" / "windows" / "store" / "verify-store-install.ps1"


class StorePostInstallChecklistTests(unittest.TestCase):
    def test_checklist_covers_all_required_sections(self) -> None:
        text = CHECKLIST.read_text(encoding="utf-8")
        for needle in (
            "Cold install",
            "Engine download",
            "SHA-256",
            "Hillclimb runs idle",
            "Regression pass",
            "Released version",
            "PENDING",
            "MOD-812",
            "MOD-813",
        ):
            self.assertIn(needle, text, f"checklist missing: {needle}")

    def test_checklist_does_not_fabricate_a_release(self) -> None:
        # No Store release has certified yet; the table must stay PENDING
        # rather than claiming a version from a local build.
        text = CHECKLIST.read_text(encoding="utf-8")
        self.assertIn("no Store release recorded yet", text)

    def test_verifier_asserts_package_contract(self) -> None:
        text = VERIFIER.read_text(encoding="utf-8")
        for needle in (
            "__IDENTITY_NAME__",
            "__PUBLISHER__",
            "__VERSION__",
            "modesty-desktop.exe",
            "modesty.exe",
            "Microsoft\\.Web\\.WebView2",
            "basalt",
            "gguf",
            r'\.0"',
            "exit 1",
        ):
            self.assertIn(needle, text, f"verifier missing: {needle}")


if __name__ == "__main__":
    unittest.main()
