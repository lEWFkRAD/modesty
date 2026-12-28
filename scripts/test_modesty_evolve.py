#!/usr/bin/env python3
"""Unit tests for scripts/evolve/modesty_evolve.py. The drill beside it tests real switches."""
from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest import mock

SCRIPT = Path(__file__).resolve().parent / "evolve" / "modesty_evolve.py"
OLD, NEW = "a" * 40, "b" * 40


@unittest.skipIf(sys.platform == "win32", "modesty-evolve needs systemd")
class ModestyEvolveTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(self.enterContext(tempfile.TemporaryDirectory()))
        config = self.tmp / "config.json"
        config.write_text(json.dumps({"state": str(self.tmp / "state")}))
        self.enterContext(mock.patch.dict(os.environ, {"MODESTY_EVOLVE_CONFIG": str(config)}))
        spec = importlib.util.spec_from_file_location("modesty_evolve", SCRIPT)
        self.evolve = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.evolve)
        self.evolve.STATE.mkdir()

    def change(self, **fields):
        change = self.evolve.Change({
            "id": "harness-x", "target": "harness", "why": "test", "base": OLD, "commit": NEW,
            "phase": "checked", "checks": [{"name": "tests", "detail": ""}], "files": [], **fields})
        change.save()
        return change

    def test_a_trial_config_keeps_bots_relay_and_plugins_off(self) -> None:
        live = '\n'.join([
            'model = "m"', 'telegram_allowed_chat_ids = [1]', 'telegram_token = "secret://x"',
            'eager_plugins = [', '    "fleet",', ']', 'data_dir = "~/.modesty"', 'rsi_enabled = true',
            '[policy]', 'write_file = "auto"', '[extension_controls]', 'sites_enabled = true',
            '[tunnel]', 'provider = "self_hosted_relay"', '[[plugins.extra]]', 'name = "p"'])
        config = tomllib.loads(self.evolve.trial_config(live, self.tmp / "data"))
        self.assertEqual(config["telegram_allowed_chat_ids"], [])
        self.assertEqual(config["data_dir"], str(self.tmp / "data"))
        self.assertFalse(any(config["extension_controls"].values()))
        self.assertFalse(config["rsi_enabled"])
        self.assertEqual(config["policy"]["write_file"], "auto")
        for gone in ("telegram_token", "eager_plugins", "tunnel", "plugins"):
            self.assertNotIn(gone, config)

    def test_only_a_checked_change_gets_a_card_and_safety_code_is_named(self) -> None:
        card = self.evolve.card(self.change(protected=["crates/modesty-effects/src/policy.rs"]))
        self.assertIn("aaaaaaa -> bbbbbbb", card)
        self.assertIn("CAREFUL", card)
        for phase in ("editing", "failed", "waiting", "live", "rolled_back"):
            with self.assertRaises(self.evolve.Problem):
                self.evolve.card(self.change(phase=phase))

    def test_a_yes_counts_only_for_the_card_that_was_shown(self) -> None:
        change = self.change()
        shown = {"MODESTY_EVOLVE_APPROVED": change["id"], "MODESTY_EVOLVE_CARD": self.evolve.card(change)}
        with mock.patch.object(sys, "stdin", mock.Mock(isatty=lambda: False)):
            with self.assertRaises(self.evolve.Problem):
                self.evolve.need_yes(change["id"])
            with mock.patch.dict(os.environ, shown):
                self.evolve.need_yes(change["id"])
                self.change(commit="c" * 40)
                with self.assertRaises(self.evolve.Problem):
                    self.evolve.need_yes(change["id"])

    def test_a_changed_release_is_noticed(self) -> None:
        (self.tmp / "release").mkdir()
        program = self.tmp / "release/modesty"
        program.write_text("checked")
        self.evolve.seal(self.tmp / "release")
        self.evolve.check_seal(self.tmp / "release")
        program.write_text("other")
        with self.assertRaises(self.evolve.Problem):
            self.evolve.check_seal(self.tmp / "release")

    def test_a_data_copy_holds_what_is_still_in_the_write_ahead_log(self) -> None:
        db = sqlite3.connect(self.tmp / "a.db")
        db.executescript("pragma journal_mode=wal; create table t(x); insert into t values(1)")
        self.evolve.copy_db(self.tmp / "a.db", self.tmp / "b.db")
        db.close()
        copy = sqlite3.connect(self.tmp / "b.db")
        self.assertEqual(copy.execute("select x from t").fetchall(), [(1,)])
        copy.close()

    def test_discard_removes_only_a_release_that_was_never_live(self) -> None:
        releases = self.tmp / "releases"
        self.evolve.CFG["harness"]["releases"] = str(releases)
        gone = str(self.tmp / "no-worktree")
        for phase, kept in (("checked", False), ("live", True), ("rolled_back", True)):
            (releases / "b").mkdir(parents=True, exist_ok=True)
            self.change(phase=phase, release=str(releases / "b"), worktree=gone, branch="evolve/x")
            with contextlib.redirect_stdout(io.StringIO()):
                self.evolve.cmd_discard(mock.Mock(id="harness-x"))
            self.assertEqual((releases / "b").exists(), kept, phase)

    def test_install_update_and_removal(self) -> None:
        home, stubs = self.tmp / "home", self.tmp / "stubs"
        home.mkdir()
        stubs.mkdir()
        for name in ("systemctl", "bwrap"):
            (stubs / name).write_text("#!/bin/sh\n")
            (stubs / name).chmod(0o755)
        env = {"HOME": str(home), "PATH": f"{stubs}:{os.environ['PATH']}"}

        def install(*args: str) -> set[str]:
            subprocess.run(["bash", str(SCRIPT.with_name("install.sh")), *args], env=env, check=True,
                           capture_output=True, timeout=60)
            return {str(p.relative_to(home)) for p in home.rglob("*") if not p.is_dir()}

        program = ".local/libexec/modesty-evolve/modesty_evolve.py"
        files = {program, ".local/bin/modesty-evolve", ".modesty/skills/self-evolve/SKILL.md",
                 ".config/systemd/user/modesty-evolve-recover.service"}
        self.assertEqual(install(), files)
        self.assertEqual((home / ".local/bin/modesty-evolve").read_bytes(), SCRIPT.read_bytes())
        self.assertEqual(install(), files | {program + ".before"})
        self.assertEqual(install("--remove"), set())

    def test_short_commit_ids(self) -> None:
        self.assertTrue(self.evolve.same(OLD[:7], OLD))
        self.assertFalse(self.evolve.same("", OLD))
        self.assertFalse(self.evolve.same("aaa", OLD))
        self.assertFalse(self.evolve.same(None, None))


if __name__ == "__main__":
    unittest.main()
