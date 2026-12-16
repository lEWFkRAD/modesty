#!/usr/bin/env python3
"""Unit tests for scripts/modesty_sentinel.py using isolated temp SQLite databases."""
from __future__ import annotations

import os
import sqlite3
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import modesty_sentinel  # noqa: E402


SENTINEL_SCHEMA = """
CREATE TABLE sentinel_cases (
    id TEXT PRIMARY KEY,
    issue_hash TEXT NOT NULL,
    source TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    proof TEXT NOT NULL,
    repo_path TEXT,
    diff TEXT,
    severity TEXT NOT NULL DEFAULT 'warn',
    status TEXT NOT NULL DEFAULT 'open',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    resolution_note TEXT
);
"""


def seed_case(
    db_path: Path,
    *,
    case_id: str,
    source: str,
    issue_hash: str,
    summary: str,
    repo_path: str | None = None,
    status: str = "open",
) -> None:
    conn = sqlite3.connect(str(db_path))
    try:
        conn.execute(
            """
            INSERT INTO sentinel_cases (
                id, issue_hash, source, title, summary, proof, repo_path,
                diff, severity, status, created_at, updated_at, resolution_note
            ) VALUES (?, ?, ?, ?, ?, ?, ?, NULL, 'error', ?, ?, ?, NULL)
            """,
            (
                case_id,
                issue_hash,
                source,
                summary,
                summary,
                summary,
                repo_path,
                status,
                "2026-01-01T00:00:00Z",
                "2026-01-01T00:00:00Z",
            ),
        )
        conn.commit()
    finally:
        conn.close()


def read_cases(db_path: Path) -> dict[str, dict[str, object]]:
    conn = sqlite3.connect(str(db_path))
    conn.row_factory = sqlite3.Row
    try:
        rows = conn.execute(
            "SELECT id, source, issue_hash, status, resolution_note, repo_path "
            "FROM sentinel_cases"
        ).fetchall()
        return {str(row["id"]): dict(row) for row in rows}
    finally:
        conn.close()


class SystemdPerUnitDedupTests(unittest.TestCase):
    def _run_fleet_check(self, stdout: str) -> list[dict[str, object]]:
        fake = SimpleNamespace(returncode=0, stdout=stdout, stderr="")
        with mock.patch.object(modesty_sentinel.shutil, "which", return_value="/usr/bin/systemctl"), \
             mock.patch.object(modesty_sentinel.subprocess, "run", return_value=fake), \
             mock.patch.dict(os.environ, {"LOCAL_HERMES_URL": "", "MODESTY_SENTINEL_IGNORE_UNITS": ""}):
            return modesty_sentinel.check_fleet_and_services("http://127.0.0.1:8010")

    def test_multiple_failed_units_emit_separate_stable_issues(self) -> None:
        both = self._run_fleet_check(
            "barbatos.service loaded failed failed Barbatos\n"
            "modesty-autopush.service loaded failed failed Modesty Autopush\n"
        )
        self.assertEqual(len(both), 2)
        by_unit = {
            str(f["summary"]): f
            for f in both
        }
        self.assertIn("Failed systemd user unit: barbatos.service", by_unit)
        self.assertIn("Failed systemd user unit: modesty-autopush.service", by_unit)
        self.assertNotIn("Failed systemd user unit(s):", " ".join(by_unit))

        autopush_hash = str(by_unit["Failed systemd user unit: modesty-autopush.service"]["issue_hash"])
        self.assertEqual(autopush_hash, modesty_sentinel.compute_systemd_unit_issue_hash("modesty-autopush.service"))
        self.assertEqual(
            autopush_hash,
            modesty_sentinel.compute_issue_hash("fleet", "systemd-user", "modesty-autopush.service"),
        )

        # A single failing unit produces the exact same stable hash as the pair sweep.
        solo = self._run_fleet_check(
            "modesty-autopush.service loaded failed failed Modesty Autopush\n"
        )
        self.assertEqual(len(solo), 1)
        self.assertEqual(str(solo[0]["issue_hash"]), autopush_hash)
        self.assertEqual(str(solo[0]["summary"]), "Failed systemd user unit: modesty-autopush.service")

        # No combinatorial pair case exists.
        hashes = {str(f["issue_hash"]) for f in both}
        self.assertEqual(len(hashes), 2)
        self.assertNotIn(
            modesty_sentinel.compute_issue_hash(
                "fleet",
                "systemd-user",
                "Failed systemd user unit(s): barbatos.service, modesty-autopush.service",
            ),
            hashes,
        )

    def test_ignored_units_are_excluded_and_duplicate_units_collapsed(self) -> None:
        findings = self._run_fleet_check(
            "update-notifier-release.service loaded failed failed Notifier\n"
            "barbatos.service loaded failed failed Barbatos\n"
            "barbatos.service loaded failed failed Barbatos dup\n"
        )
        self.assertEqual(len(findings), 1)
        self.assertEqual(str(findings[0]["summary"]), "Failed systemd user unit: barbatos.service")


class AutoResolveRecoveredCasesTests(unittest.TestCase):
    def test_recovered_unit_auto_resolves_while_failing_unit_stays_open(self) -> None:
        with tempfile.TemporaryDirectory(prefix="sentinel_test_") as tmp:
            root = Path(tmp)
            db_path = root / "sessions.db"
            conn = sqlite3.connect(str(db_path))
            conn.executescript(SENTINEL_SCHEMA)
            conn.commit()
            conn.close()

            barbatos_hash = modesty_sentinel.compute_systemd_unit_issue_hash("barbatos.service")
            autopush_hash = modesty_sentinel.compute_systemd_unit_issue_hash("modesty-autopush.service")
            seed_case(
                db_path,
                case_id="case-barbatos",
                source="fleet",
                issue_hash=barbatos_hash,
                summary="Failed systemd user unit: barbatos.service",
                repo_path="systemd-user",
            )
            seed_case(
                db_path,
                case_id="case-autopush",
                source="fleet",
                issue_hash=autopush_hash,
                summary="Failed systemd user unit: modesty-autopush.service",
                repo_path="systemd-user",
            )
            seed_case(
                db_path,
                case_id="case-other-source",
                source="code",
                issue_hash=barbatos_hash,
                summary="unrelated code case",
                repo_path="/tmp/other.py",
            )

            # Next sweep only observes modesty-autopush.service still failing.
            fake_systemctl = SimpleNamespace(
                returncode=0,
                stdout="modesty-autopush.service loaded failed failed Modesty Autopush\n",
                stderr="",
            )
            dedup = modesty_sentinel.DedupStore(":memory:")
            try:
                with mock.patch.object(modesty_sentinel, "is_basalt_active", return_value=False), \
                     mock.patch.object(modesty_sentinel.shutil, "which", return_value="/usr/bin/systemctl"), \
                     mock.patch.object(modesty_sentinel.subprocess, "run", return_value=fake_systemctl), \
                     mock.patch.dict(os.environ, {"LOCAL_HERMES_URL": "", "MODESTY_SENTINEL_IGNORE_UNITS": ""}):
                    result = modesty_sentinel.run_once_pass(
                        code_repos=[],
                        ledger_dir=root / "missing-ledger",
                        basalt_url="http://127.0.0.1:8010",
                        webhook_url="",
                        dedup=dedup,
                        log_path=None,
                        send_webhook=False,
                        sessions_db=db_path,
                    )
            finally:
                dedup.close()

            self.assertIn("case-barbatos", result["resolved_case_ids"])
            cases = read_cases(db_path)
            self.assertEqual(cases["case-barbatos"]["status"], "resolved")
            self.assertEqual(
                cases["case-barbatos"]["resolution_note"],
                "auto-resolved: check passed on latest sentinel sweep",
            )
            self.assertEqual(cases["case-autopush"]["status"], "open")
            self.assertIsNone(cases["case-autopush"]["resolution_note"])
            self.assertEqual(cases["case-other-source"]["status"], "open")

    def test_code_pass_auto_resolves_recovered_code_case(self) -> None:
        with tempfile.TemporaryDirectory(prefix="sentinel_test_code_") as tmp:
            root = Path(tmp)
            repo = root / "repo"
            scripts = repo / "scripts"
            scripts.mkdir(parents=True)
            ok_py = scripts / "ok_mod.py"
            ok_py.write_text("def healthy(x: int) -> int:\n    return x + 1\n", encoding="utf-8")

            db_path = root / "sessions.db"
            conn = sqlite3.connect(str(db_path))
            conn.executescript(SENTINEL_SCHEMA)
            conn.commit()
            conn.close()
            seed_case(
                db_path,
                case_id="case-code-ok",
                source="code",
                issue_hash="deadbeefdeadbeef",
                summary="Python syntax error in ok_mod.py",
                repo_path=str(ok_py),
            )

            dedup = modesty_sentinel.DedupStore(":memory:")
            try:
                with mock.patch.object(modesty_sentinel, "is_basalt_active", return_value=False), \
                     mock.patch.object(
                         modesty_sentinel, "check_fleet_and_services", return_value=[]
                     ):
                    result = modesty_sentinel.run_once_pass(
                        code_repos=[repo],
                        ledger_dir=root / "missing-ledger",
                        basalt_url="http://127.0.0.1:8010",
                        webhook_url="",
                        dedup=dedup,
                        log_path=None,
                        send_webhook=False,
                        sessions_db=db_path,
                    )
            finally:
                dedup.close()

            self.assertIn("case-code-ok", result["resolved_case_ids"])
            cases = read_cases(db_path)
            self.assertEqual(cases["case-code-ok"]["status"], "resolved")
            self.assertEqual(
                cases["case-code-ok"]["resolution_note"],
                "auto-resolved: check passed on latest sentinel sweep",
            )

    def test_reconcile_is_noop_when_db_or_table_missing(self) -> None:
        with tempfile.TemporaryDirectory(prefix="sentinel_test_nodb_") as tmp:
            root = Path(tmp)
            self.assertEqual(
                modesty_sentinel.reconcile_recovered_cases(
                    root / "does-not-exist.db",
                    source="fleet",
                    active_issue_hashes=set(),
                ),
                [],
            )
            empty_db = root / "empty.db"
            sqlite3.connect(str(empty_db)).close()
            self.assertEqual(
                modesty_sentinel.reconcile_recovered_cases(
                    empty_db,
                    source="fleet",
                    active_issue_hashes=set(),
                ),
                [],
            )


class RustErrorExtractionTests(unittest.TestCase):
    def test_prefers_rust_error_bracket_line_over_compiling_noise(self) -> None:
        output = (
            "   Compiling thiserror v2.0.21\n"
            "   Compiling modesty-core v0.1.0\n"
            "   Checking modesty-cli v0.1.0\n"
            "error[E0308]: mismatched types\n"
            "   --> crates/modesty-cli/src/main.rs:42:9\n"
            "error: could not compile `modesty-cli` (bin \"modesty\")\n"
        )
        self.assertEqual(
            modesty_sentinel.extract_first_rust_error(output),
            "error[E0308]: mismatched types",
        )

    def test_prefers_error_colon_lockfile_message(self) -> None:
        output = (
            "    Updating crates.io index\n"
            "    Blocking waiting for file lock on package cache\n"
            "error: cannot update the lock file /home/user/modesty/Cargo.lock because --locked was passed\n"
        )
        self.assertEqual(
            modesty_sentinel.extract_first_rust_error(output),
            "error: cannot update the lock file /home/user/modesty/Cargo.lock because --locked was passed",
        )

    def test_falls_back_to_first_non_progress_line(self) -> None:
        output = (
            "   Compiling foo v0.1.0\n"
            "warning: unused import\n"
            "    Finished dev profile\n"
        )
        self.assertEqual(
            modesty_sentinel.extract_first_rust_error(output),
            "warning: unused import",
        )

    def test_all_progress_noise_returns_generic_failure(self) -> None:
        output = (
            "   Compiling thiserror v2.0.21\n"
            "    Checking modesty v0.1.0\n"
            "    Finished `dev` profile [unoptimized + debuginfo] target(s)\n"
            "   Downloading crates ...\n"
            "    Updating crates.io index\n"
        )
        self.assertEqual(
            modesty_sentinel.extract_first_rust_error(output),
            "cargo check failed",
        )
        self.assertEqual(modesty_sentinel.extract_first_rust_error(""), "cargo check failed")


if __name__ == "__main__":
    unittest.main()
