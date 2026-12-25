#!/usr/bin/env python3
"""Unit tests for scripts/modesty_sentinel.py using isolated temp SQLite databases."""
from __future__ import annotations

import json
import os
import shutil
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


# Stands in for bwrap: applies the environment and the working directory, then runs the command.
FAKE_BWRAP = """#!{python}
import os, sys
args = sys.argv[1:]
env = {{}}
for i, arg in enumerate(args):
    if arg == "--setenv":
        env[args[i + 1]] = args[i + 2]
    elif arg == "--chdir":
        os.chdir(args[i + 1])
    elif arg == "--":
        os.execve(args[i + 1], args[i + 1:], env)
"""


@unittest.skipIf(os.name == "nt", "the Rust check needs bwrap, which is Linux only")
class RustCheckCacheTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="sentinel_test_cargo_")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.repo = self.make_repo("repo")
        bwrap = self.root / "bwrap"
        bwrap.write_text(FAKE_BWRAP.format(python=sys.executable), encoding="utf-8")
        bwrap.chmod(0o755)
        self.cargo = self.root / "cargo"
        self.set_cargo("true")
        for patcher in (
            mock.patch.object(modesty_sentinel, "CARGO_CACHE_DIR", self.root / "cache"),
            mock.patch.object(modesty_sentinel, "_bwrap_available", return_value=str(bwrap)),
            mock.patch.object(modesty_sentinel.shutil, "which", return_value=str(self.cargo)),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)

    def make_repo(self, name: str) -> Path:
        repo = self.root / name
        repo.mkdir()
        (repo / "Cargo.toml").write_text("", encoding="utf-8")
        return repo

    def set_cargo(self, body: str) -> None:
        self.cargo.write_text(f"#!/bin/sh\n{body}\n", encoding="utf-8")
        self.cargo.chmod(0o755)

    def check(self, repo: Path | None = None) -> dict[str, object]:
        return modesty_sentinel.check_rust_repo_readonly(repo or self.repo)

    def target(self, repo: Path | None = None) -> Path:
        return modesty_sentinel._cargo_cache_for_repo(repo or self.repo) / "target"

    def assert_no_verdict(self, result: dict[str, object]) -> None:
        self.assertTrue(result.get("skipped"), result)
        self.assertTrue(result.get("retry"), result)
        self.assertNotIn("summary", result)

    def assert_kept(self, kept: bool) -> None:
        self.assertEqual((self.target() / "built").exists(), kept)

    def fill(self) -> None:
        self.set_cargo('echo x > "$CARGO_TARGET_DIR/built"')
        self.assertEqual(self.check().get("ok"), True)
        self.assert_kept(True)

    def test_each_repo_keeps_its_own_target_dir_and_gets_a_fresh_temp_dir(self) -> None:
        self.fill()
        seen = self.target() / "tmpdir"
        self.set_cargo('test -e "$CARGO_TARGET_DIR/built" && touch "$TMPDIR/left" && echo "$TMPDIR" > "$CARGO_TARGET_DIR/tmpdir"')
        result = self.check()
        self.assertTrue(result["ok"] and not result.get("skipped"), result)
        self.assertFalse(Path(seen.read_text(encoding="utf-8").strip()).exists())
        self.assertEqual(list(self.repo.iterdir()), [self.repo / "Cargo.toml"])
        # A repo of the same name elsewhere does not see these files.
        other_parent = self.root / "elsewhere"
        other_parent.mkdir()
        other = self.make_repo("elsewhere/repo")
        self.assertFalse(self.check(other)["ok"])
        self.assertNotEqual(self.target(other), self.target())

    def test_cut_off_run_keeps_progress_and_is_not_a_code_error(self) -> None:
        self.set_cargo('echo x > "$CARGO_TARGET_DIR/built"; echo "  Compiling a v1" >&2; echo "  Checking b v1" >&2; exec sleep 30')
        with mock.patch.object(modesty_sentinel, "RUST_CHECK_TIMEOUT_SECONDS", 1):
            for _ in range(modesty_sentinel.RUST_CHECK_MAX_STALLED_RUNS + 1):
                self.assert_no_verdict(self.check())
        self.set_cargo('test -e "$CARGO_TARGET_DIR/built"')
        result = self.check()
        self.assertTrue(result["ok"] and not result.get("skipped"), result)

    def test_check_that_never_progresses_is_reported_as_timed_out(self) -> None:
        self.set_cargo('echo "  Checking big v1" >&2; exec sleep 30')
        with mock.patch.object(modesty_sentinel, "RUST_CHECK_TIMEOUT_SECONDS", 0.5):
            for _ in range(modesty_sentinel.RUST_CHECK_MAX_STALLED_RUNS - 1):
                self.assert_no_verdict(self.check())
            result = self.check()
        self.assertFalse(result["ok"])
        self.assertIn("timed out", str(result["summary"]))
        self.assertFalse(result.get("retry"))

    def test_killed_compiler_is_not_a_code_error(self) -> None:
        self.fill()
        self.set_cargo(
            'echo "  Checking a v1" >&2; echo "  Checking b v1" >&2; echo "error: could not compile \\`b\\` (lib)" >&2;'
            ' echo "  process did not exit successfully: rustc (signal: 9, SIGKILL: kill)" >&2; exit 101'
        )
        self.assert_no_verdict(self.check())
        self.set_cargo("kill -TERM $$")
        self.assert_no_verdict(self.check())
        self.assert_kept(True)

    def test_compile_error_is_reported_every_time_and_keeps_the_cache(self) -> None:
        self.fill()
        self.set_cargo(
            'echo "src/lib.rs:3:5: error[E0308]: mismatched types" >&2;'
            ' echo "error: could not compile \\`a\\` (lib) due to 1 previous error" >&2; exit 101'
        )
        for _ in range(2):
            result = self.check()
            self.assertFalse(result["ok"])
            self.assertIn("could not compile `a`", str(result["summary"]))
            self.assertIn("src/lib.rs:3:5", str(result["details"]))
        self.assert_kept(True)

    def test_manifest_error_is_reported_and_keeps_the_cache(self) -> None:
        self.fill()
        self.set_cargo('echo "error: cannot update the lock file because --locked was passed" >&2; exit 101')
        self.assertIn("cannot update the lock file", str(self.check()["summary"]))
        self.assert_kept(True)

    def test_damaged_cache_is_cleared_once_before_the_error_is_believed(self) -> None:
        for line in (
            "src/lib.rs:1:5: error[E0786]: found invalid metadata files for crate serde",
            "src/lib.rs:1:5: error: internal compiler error: bad metadata",
            "error: the compiler unexpectedly panicked. this is a bug.",
        ):
            with self.subTest(line=line):
                self.fill()
                self.set_cargo(f"echo '{line}' >&2; echo 'error: could not compile a (lib)' >&2; exit 101")
                self.assert_no_verdict(self.check())
                self.assert_kept(False)
                self.assertFalse(self.check()["ok"])

    def test_size_cap_clears_the_cache_and_keeps_the_verdict(self) -> None:
        self.set_cargo('head -c 200000 /dev/zero > "$CARGO_TARGET_DIR/built"')
        with mock.patch.object(modesty_sentinel, "CARGO_CACHE_MAX_BYTES", 100_000):
            result = self.check()
        self.assertTrue(result["ok"] and not result.get("skipped"), result)
        self.assert_kept(False)

    def test_hidden_files_do_not_escape_the_size_cap(self) -> None:
        if os.geteuid() == 0:
            self.skipTest("root can read everything")
        self.set_cargo('mkdir "$CARGO_TARGET_DIR/built" && chmod 000 "$CARGO_TARGET_DIR/built"')
        self.assertTrue(self.check()["ok"])
        self.assert_kept(False)

    def test_old_or_unreadable_state_starts_clean_without_following_links(self) -> None:
        outside = self.root / "outside"
        outside.mkdir()
        (outside / "precious").write_text("x", encoding="utf-8")
        outside.chmod(0o500)
        self.addCleanup(outside.chmod, 0o700)
        state_file = self.target().parent / "state.json"
        for state in ({"created": 1.0, "stalled_runs": 0, "rebuilt_after_failure": False}, None):
            with self.subTest(state=state):
                self.fill()
                (self.target() / "link").symlink_to(outside)
                locked = self.target() / "locked"
                locked.mkdir()
                (locked / "file").write_text("x", encoding="utf-8")
                locked.chmod(0o500)
                state_file.write_text(json.dumps(state) if state else "{", encoding="utf-8")
                self.set_cargo('test -z "$(ls -A "$CARGO_TARGET_DIR")"')
                result = self.check()
                self.assertTrue(result["ok"] and not result.get("skipped"), result)
                self.assertTrue((outside / "precious").exists())
                self.assertEqual(outside.stat().st_mode & 0o777, 0o500)

    def test_overlapping_check_waits_its_turn(self) -> None:
        import fcntl

        self.fill()
        self.set_cargo('rm "$CARGO_TARGET_DIR/built"')
        with open(self.target().parent / "lock", "w", encoding="utf-8") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.assert_no_verdict(self.check())
        self.assert_kept(True)

    def test_unusable_cache_dir_is_reported(self) -> None:
        (self.root / "cache").write_text("a file, not a directory", encoding="utf-8")
        result = self.check()
        self.assertFalse(result["ok"])
        self.assertIn("build cache unusable", str(result["summary"]))


@unittest.skipUnless(
    modesty_sentinel._bwrap_available() and (shutil.which("cargo") or (Path.home() / ".cargo/bin/cargo").exists()),
    "needs a working bwrap and cargo",
)
class RustCheckSandboxTests(unittest.TestCase):
    def test_build_script_can_write_only_its_target_and_temp_dir(self) -> None:
        # Not under /tmp: the sandbox puts an empty /tmp there.
        with tempfile.TemporaryDirectory(prefix=".sentinel_test_", dir=Path.home()) as tmp:
            root = Path(tmp)
            repo = root / "repo"
            (repo / "src").mkdir(parents=True)
            (repo / "src" / "lib.rs").write_text("pub fn a() {}\n", encoding="utf-8")
            (repo / "Cargo.toml").write_text('[package]\nname = "probe"\nversion = "0.1.0"\nedition = "2021"\n', encoding="utf-8")
            (repo / "Cargo.lock").write_text('version = 3\n\n[[package]]\nname = "probe"\nversion = "0.1.0"\n', encoding="utf-8")
            with mock.patch.object(modesty_sentinel, "CARGO_CACHE_DIR", root / "cache"):
                cache = modesty_sentinel._cargo_cache_for_repo(repo)
                other = root / "cache" / "other"
                other.mkdir(parents=True)
                forbidden = [str(d / "planted") for d in (repo, cache, other, root)] + [str(cache / "state.json"), str(cache / "lock")]
                (repo / "build.rs").write_text(
                    "fn main() {\n"
                    f"    for p in {json.dumps(forbidden)} {{\n"
                    '        assert!(std::fs::OpenOptions::new().append(true).create(true).open(p).is_err(), "could write {p}");\n'
                    "    }\n"
                    '    for d in ["CARGO_TARGET_DIR", "TMPDIR"] {\n'
                    '        std::fs::write(format!("{}/planted", std::env::var(d).unwrap()), "x").unwrap();\n'
                    "    }\n"
                    "}\n",
                    encoding="utf-8",
                )
                result = modesty_sentinel.check_rust_repo_readonly(repo)
                self.assertTrue(result["ok"] and not result.get("skipped"), result)
                self.assertTrue((cache / "target" / "planted").exists())

                (repo / "src" / "lib.rs").write_text('pub fn a() -> u32 { "x" }\n', encoding="utf-8")
                result = modesty_sentinel.check_rust_repo_readonly(repo)
                self.assertFalse(result["ok"])
                self.assertIn("E0308", str(result["details"]))


class DaemonRetryTests(unittest.TestCase):
    def test_check_without_a_verdict_runs_again_and_resolves_nothing(self) -> None:
        with tempfile.TemporaryDirectory(prefix="sentinel_test_daemon_") as tmp:
            repo = Path(tmp).resolve() / "repo"
            repo.mkdir()
            source = repo / "lib.rs"
            source.write_text("", encoding="utf-8")
            handlers: dict[int, object] = {}
            resolved_after: list[int] = []
            results = [
                {"ok": True, "skipped": True, "retry": True},
                {"ok": True, "skipped": True, "retry": True},
                {"ok": True},
            ]
            calls: list[Path] = []

            def fake_check(path: Path) -> dict[str, object]:
                calls.append(path)
                return results[len(calls) - 1]

            def fake_resolve(*_args: object, source: str, **_kwargs: object) -> list[str]:
                if source == "code":
                    resolved_after.append(len(calls))
                    handlers[modesty_sentinel.signal.SIGTERM](0, None)
                return []

            polls = 0

            def fake_poll(timeout: float) -> list[tuple[Path, int]]:
                nonlocal polls
                polls += 1
                if polls > 50:
                    handlers[modesty_sentinel.signal.SIGTERM](0, None)
                return [(source, modesty_sentinel.IN_CLOSE_WRITE)] if polls == 1 else []

            watcher = mock.Mock()
            watcher.add_tree.return_value = 1
            watcher.poll_events.side_effect = fake_poll
            with mock.patch.object(modesty_sentinel, "InotifyWatcher", return_value=watcher), \
                 mock.patch.object(modesty_sentinel.signal, "signal", side_effect=handlers.__setitem__), \
                 mock.patch.object(modesty_sentinel, "is_ignored_path", return_value=False), \
                 mock.patch.object(modesty_sentinel, "is_basalt_active", return_value=False), \
                 mock.patch.object(modesty_sentinel, "check_fleet_and_services", return_value=[]), \
                 mock.patch.object(modesty_sentinel, "check_rust_repo_readonly", side_effect=fake_check), \
                 mock.patch.object(modesty_sentinel, "reconcile_recovered_cases", side_effect=fake_resolve), \
                 mock.patch.object(modesty_sentinel, "emit_alert") as emit:
                modesty_sentinel.run_daemon(
                    code_repos=[repo],
                    ledger_dir=repo / "missing-ledger",
                    basalt_url="",
                    webhook_url="",
                    dedup=mock.Mock(window_seconds=1),
                    debounce_s=0.0,
                    repo_cooldown_s=0.0,
                )
            self.assertEqual(calls, [repo] * 3)
            self.assertEqual(resolved_after, [3])
            emit.assert_not_called()


if __name__ == "__main__":
    unittest.main()
