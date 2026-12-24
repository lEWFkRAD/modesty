#!/usr/bin/env python3
"""Local CI gate: mirrors .github/workflows/ci.yml without GitHub Actions.

GitHub-hosted runners are blocked while the account billing/spending limit is
unresolved. This script runs the same deterministic checks against the current
checkout so branches can be verified and merged locally.

Usage:
  python3 scripts/ci_local.py                     # run every gate (fast first)
  python3 scripts/ci_local.py --gates fmt,scripts # run a subset
  python3 scripts/ci_local.py --list              # list gate names
  python3 scripts/ci_local.py --offline           # pass --offline to cargo

Gates: fmt, scripts, desktop, rust-test, clippy, rust-build
The Windows-only jobs from ci.yml (rust-windows) are reported as skipped on
Linux hosts; run those on a Windows desk or via the cross toolchain.
"""
from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPTS_DIR = ROOT / "scripts"

# Gate order matters: cheap/fast gates run first so you get signal early.
GATE_ORDER = ["fmt", "hygiene", "scripts", "desktop", "rust-test", "clippy", "rust-build"]

# Internal/firm path identifiers that must never ship in production Rust crates.
FORBIDDEN_COMMERCIAL_IDENTIFIERS = (
    "contoso-ledger",
    "contoso-portal",
    "basalt-inkling-20261121",
)

SCRIPT_TEST_MODULES = [
    "test_browser_mcp",
    "test_scripts_hardening",
    "test_web_extract",
    "test_rsi_v2",
    "test_team_wiki_http_mcp",
    "test_ci_local",
    "test_triage_loop",
    "test_modesty_sentinel",
    "test_sight_suite",
    "test_dexter_pointer_mcp",
    "test_ghosthand_multimodal",
    "test_ghosthand_latency",
    "test_ghosthand_routines",
    "test_ghosthand_followup",
    "test_ghosthand_desktop",
    "test_w3_cua",
    "connectors.test_connectors",
]

SCRIPT_DEPENDENCY_MODULES = ["bs4", "html2text", "pymupdf", "numpy", "msgpack", "PIL", "websockets"]


def _run(cmd: list[str], cwd: Path, log: list[str]) -> bool:
    """Run a command, tee its output into `log`, return success."""
    log.append(f"$ {' '.join(cmd)}  (cwd={cwd})")
    try:
        proc = subprocess.run(
            cmd, cwd=str(cwd), capture_output=True, text=True, timeout=3600
        )
    except FileNotFoundError as exc:
        log.append(f"FAIL: command not found ({exc})")
        return False
    except subprocess.TimeoutExpired:
        log.append("FAIL: timed out after 3600s")
        return False
    out = (proc.stdout or "") + (proc.stderr or "")
    # Keep the tail so the summary shows the useful part without flooding.
    tail = out.strip().splitlines()[-40:]
    log.extend(tail)
    log.append(f"exit={proc.returncode}")
    return proc.returncode == 0


def _missing_tool(name: str, log: list[str]) -> bool:
    """Record a fail-closed message when a required tool is absent."""
    log.append(f"FAIL: {name} not installed")
    return False


def _cargo_args(offline: bool) -> list[str]:
    return ["--offline"] if offline else []


def gate_fmt(log: list[str], offline: bool = False) -> bool:
    if shutil.which("cargo") is None:
        return _missing_tool("cargo", log)
    return _run(["cargo", "fmt", "--all", "--", "--check"], ROOT, log)


def _is_test_only_rust_file(rel: Path) -> bool:
    name = rel.name
    return (
        "tests" in rel.parts
        or name == "tests.rs"
        or name.endswith("_tests.rs")
    )


def gate_hygiene(log: list[str], offline: bool = False) -> bool:
    crates_dir = ROOT / "crates"
    if not crates_dir.is_dir():
        log.append(f"FAIL: crates directory missing ({crates_dir})")
        return False
    hits: list[str] = []
    for rs_path in sorted(crates_dir.rglob("*.rs")):
        rel = rs_path.relative_to(ROOT)
        if _is_test_only_rust_file(rel):
            continue
        text = rs_path.read_text(encoding="utf-8", errors="replace")
        for lineno, line in enumerate(text.splitlines(), start=1):
            lower = line.lower()
            for marker in FORBIDDEN_COMMERCIAL_IDENTIFIERS:
                if marker in lower:
                    hits.append(f"{rel}:{lineno}: forbidden internal identifier '{marker}'")
    if hits:
        log.extend(hits)
        log.append(f"FAIL: {len(hits)} forbidden internal identifier match(es) in production crates")
        return False
    log.append("OK: zero forbidden internal identifiers in production Rust crates")
    return True


def _python_has_deps(py: str) -> bool:
    try:
        proc = subprocess.run(
            [py, "-c", "import " + ", ".join(SCRIPT_DEPENDENCY_MODULES)],
            cwd=str(SCRIPTS_DIR),
            capture_output=True,
            text=True,
            timeout=60,
        )
    except (FileNotFoundError, subprocess.TimeoutExpired):
        return False
    return proc.returncode == 0


def _select_python(log: list[str]) -> str | None:
    """Pick a Python interpreter that has the script test dependencies."""
    py = shutil.which("python3") or shutil.which("python")
    if py is None:
        _missing_tool("python", log)
        return None
    candidates = [py]
    system_py = Path("/usr/bin/python3")
    if system_py.exists() and str(system_py) != py:
        candidates.append(str(system_py))
    for candidate in candidates:
        if _python_has_deps(candidate):
            if candidate != py:
                log.append(f"NOTE: using {candidate} (first Python lacked test dependencies)")
            return candidate
    log.append(
        "FAIL: python dependencies missing (beautifulsoup4, html2text, pymupdf, numpy, msgpack, pillow, websockets); "
        "install them or run with a Python that has them"
    )
    return None


def gate_scripts(log: list[str], offline: bool = False) -> bool:
    py = _select_python(log)
    if py is None:
        return False
    ok = True
    for module in SCRIPT_TEST_MODULES:
        if not _run([py, "-m", "unittest", module, "-v"], SCRIPTS_DIR, log):
            ok = False
    return ok


def gate_desktop(log: list[str], offline: bool = False) -> bool:
    node = shutil.which("node")
    if node is None:
        return _missing_tool("node", log)
    if not _run([node, "desktop/check.mjs"], ROOT, log):
        return False
    test_files = sorted(
        str(p.relative_to(ROOT)) for p in (ROOT / "desktop" / "tests").glob("*.test.mjs")
    )
    if not test_files:
        log.append("FAIL: no desktop test files found")
        return False
    return _run([node, "--test", *test_files], ROOT, log)


def gate_rust_test(log: list[str], offline: bool = False) -> bool:
    if shutil.which("cargo") is None:
        return _missing_tool("cargo", log)
    return _run(["cargo", "test", "--workspace", *_cargo_args(offline)], ROOT, log)


def gate_clippy(log: list[str], offline: bool = False) -> bool:
    if shutil.which("cargo") is None:
        return _missing_tool("cargo", log)
    return _run(
        ["cargo", "clippy", "--workspace", "--all-targets", *_cargo_args(offline), "--", "-D", "warnings"],
        ROOT,
        log,
    )


def _target_dir() -> Path:
    env_target = os.environ.get("CARGO_TARGET_DIR")
    if env_target:
        return Path(env_target)
    return ROOT / "target"


def gate_rust_build(log: list[str], offline: bool = False) -> bool:
    if shutil.which("cargo") is None:
        return _missing_tool("cargo", log)
    if not _run(["cargo", "build", "--release", *_cargo_args(offline)], ROOT, log):
        return False
    binary = _target_dir() / "release" / "modesty"
    if not binary.exists():
        log.append(f"FAIL: release binary missing after build ({binary})")
        return False
    return _run([str(binary), "--version"], ROOT, log) and _run([str(binary), "personas"], ROOT, log)


GATES = {
    "fmt": gate_fmt,
    "hygiene": gate_hygiene,
    "scripts": gate_scripts,
    "desktop": gate_desktop,
    "rust-test": gate_rust_test,
    "clippy": gate_clippy,
    "rust-build": gate_rust_build,
}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gates", help="comma-separated subset of: " + ",".join(GATE_ORDER))
    parser.add_argument("--list", action="store_true", help="list gate names and exit")
    parser.add_argument(
        "--offline",
        action="store_true",
        help="pass --offline to cargo commands (no network access)",
    )
    args = parser.parse_args()

    if args.list:
        print(",".join(GATE_ORDER))
        return 0

    selected = GATE_ORDER if not args.gates else [g.strip() for g in args.gates.split(",") if g.strip()]
    unknown = [g for g in selected if g not in GATES]
    if unknown:
        print(f"unknown gate(s): {', '.join(unknown)}", file=sys.stderr)
        return 2
    # Preserve canonical fast-first ordering even if the user lists them differently.
    selected = [g for g in GATE_ORDER if g in selected]

    results: list[tuple[str, bool]] = []
    all_logs: dict[str, list[str]] = {}
    for name in selected:
        print(f"\n=== {name} ===", flush=True)
        log: list[str] = []
        ok = GATES[name](log, args.offline)
        all_logs[name] = log
        results.append((name, ok))
        for line in log[-12:]:
            print(line)
        print(f"--- {name}: {'PASS' if ok else 'FAIL'} ---", flush=True)

    print("\n" + "=" * 48)
    print("LOCAL CI SUMMARY")
    print("=" * 48)
    failed = 0
    for name, ok in results:
        print(f"  {'PASS' if ok else 'FAIL'}  {name}")
        if not ok:
            failed += 1
    print("-" * 48)
    if failed:
        print(f"{failed} gate(s) failed. Full logs:")
        for name, log in all_logs.items():
            if any(not ok for n, ok in results if n == name):
                print(f"\n----- {name} -----")
                for line in log:
                    print(line)
        return 1
    print("all gates passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
