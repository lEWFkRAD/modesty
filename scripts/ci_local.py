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

Gates: fmt, scripts, desktop, rust-test, clippy, rust-build, licenses
The Windows-only jobs from ci.yml (rust-windows) are reported as skipped on
Linux hosts; run those on a Windows desk or via the cross toolchain.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover - Python < 3.11 fallback
    tomllib = None

ROOT = Path(__file__).resolve().parent.parent
SCRIPTS_DIR = ROOT / "scripts"

# Gate order matters: cheap/fast gates run first so you get signal early.
GATE_ORDER = ["fmt", "hygiene", "scripts", "desktop", "rust-test", "clippy", "rust-build", "licenses"]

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
    "test_licenses_gate",
    "test_triage_loop",
    "test_rsi_cadence",
    "test_modesty_sentinel",
    "test_modesty_evolve",
    "test_sight_suite",
    "test_dexter_pointer_mcp",
    "test_ghosthand_multimodal",
    "test_ghosthand_latency",
    "test_ghosthand_routines",
    "test_ghosthand_followup",
    "test_ghosthand_desktop",
    "test_ghosthand_stop",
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
        p.relative_to(ROOT).as_posix() for p in (ROOT / "desktop" / "tests").glob("*.test.mjs")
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


_REQUIRED_MPL_CRATES = (
    "cssparser",
    "cssparser-macros",
    "dtoa-short",
    "option-ext",
    "selectors",
)
_REQUIRED_ELECTION_CRATES = ("r-efi", "ryu")
_REQUIRED_OFL_FONTS = (
    ("Chakra Petch", "ChakraPetch"),
    ("Fraunces",),
    ("Nunito",),
    ("Lora",),
    ("Karla",),
    ("Atkinson Hyperlegible", "AtkinsonHyperlegible"),
)


def _parse_deny_licenses(deny_path: Path) -> tuple[bool, set[str], str]:
    if not deny_path.exists():
        return False, set(), f"FAIL: missing {deny_path.name}"
    raw_text = deny_path.read_text(encoding="utf-8")
    if tomllib is not None:
        try:
            data = tomllib.loads(raw_text)
        except Exception as exc:
            return False, set(), f"FAIL: invalid TOML in {deny_path.name}: {exc}"
        licenses = data.get("licenses")
    else:
        licenses = _fallback_parse_licenses_toml(raw_text)
    if not isinstance(licenses, dict):
        return False, set(), f"FAIL: [licenses] section missing in {deny_path.name}"
    for bad_key in ("unlicensed", "deny", "copyleft", "default"):
        if bad_key in licenses:
            return (
                False,
                set(),
                f"FAIL: invalid cargo-deny v1 key [licenses].{bad_key} in {deny_path.name}",
            )
    if licenses.get("version") != 2:
        return False, set(), f"FAIL: [licenses].version must be 2 in {deny_path.name}"
    allow = licenses.get("allow")
    if not isinstance(allow, list) or not allow or not all(isinstance(x, str) and x.strip() for x in allow):
        return False, set(), f"FAIL: [licenses].allow must be a non-empty list in {deny_path.name}"
    return True, {x.strip() for x in allow}, ""


def _fallback_parse_licenses_toml(raw_text: str) -> dict | None:
    in_licenses = False
    section: dict[str, object] = {}
    lines = raw_text.splitlines()
    i = 0
    while i < len(lines):
        line = lines[i].split("#", 1)[0].strip()
        i += 1
        if not line:
            continue
        if line.startswith("["):
            in_licenses = line == "[licenses]"
            continue
        if not in_licenses or "=" not in line:
            continue
        key, val = [part.strip() for part in line.split("=", 1)]
        if val.startswith("["):
            buf = val
            while "]" not in buf and i < len(lines):
                buf += " " + lines[i].split("#", 1)[0].strip()
                i += 1
            section[key] = [m.group(1) for m in re.finditer(r'"([^"]+)"', buf)]
        elif val.isdigit():
            section[key] = int(val)
        elif val.startswith('"') and val.endswith('"'):
            section[key] = val[1:-1]
        else:
            section[key] = val
    return section if section else None


def _tokenize_spdx(expr: str) -> list[str]:
    tokens: list[str] = []
    i = 0
    n = len(expr)
    while i < n:
        ch = expr[i]
        if ch.isspace():
            i += 1
        elif ch in ("(", ")"):
            tokens.append(ch)
            i += 1
        elif ch == "/":
            tokens.append("OR")
            i += 1
        else:
            j = i
            while j < n and not expr[j].isspace() and expr[j] not in ("(", ")", "/"):
                j += 1
            tokens.append(expr[i:j])
            i = j
    return tokens


def evaluate_spdx_expression(expr: str, allowed: set[str]) -> bool:
    """Evaluate an SPDX license expression against an allowlist (handles AND/OR/WITH/parens and '/')."""
    if not expr or not expr.strip():
        return False
    tokens = _tokenize_spdx(expr)
    if not tokens:
        return False
    pos = 0

    def peek() -> str | None:
        return tokens[pos] if pos < len(tokens) else None

    def consume() -> str:
        nonlocal pos
        tok = tokens[pos]
        pos += 1
        return tok

    def parse_or() -> bool:
        val = parse_and()
        while peek() == "OR":
            consume()
            rhs = parse_and()
            val = val or rhs
        return val

    def parse_and() -> bool:
        val = parse_atom()
        while peek() == "AND":
            consume()
            rhs = parse_atom()
            val = val and rhs
        return val

    def parse_atom() -> bool:
        tok = peek()
        if tok is None:
            raise ValueError(f"unexpected end of SPDX expression: {expr!r}")
        if tok == "(":
            consume()
            val = parse_or()
            if peek() != ")":
                raise ValueError(f"missing closing ')' in SPDX expression: {expr!r}")
            consume()
            return val
        if tok in (")", "AND", "OR", "WITH"):
            raise ValueError(f"unexpected token {tok!r} in SPDX expression: {expr!r}")
        ident = consume()
        if peek() == "WITH":
            consume()
            exc = peek()
            if exc is None or exc in ("(", ")", "AND", "OR", "WITH"):
                raise ValueError(f"missing exception after WITH in SPDX expression: {expr!r}")
            ident = f"{ident} WITH {consume()}"
        return ident in allowed

    result = parse_or()
    if pos != len(tokens):
        raise ValueError(f"trailing tokens in SPDX expression: {expr!r}")
    return result


def gate_licenses(log: list[str], offline: bool = False) -> bool:
    ok_toml, allowed, err_msg = _parse_deny_licenses(ROOT / "deny.toml")
    if not ok_toml:
        log.append(err_msg)
        return False

    if shutil.which("cargo") is None:
        return _missing_tool("cargo", log)

    cmd = ["cargo", "metadata", "--format-version", "1", *_cargo_args(offline)]
    log.append(f"$ {' '.join(cmd)}  (cwd={ROOT})")
    try:
        proc = subprocess.run(
            cmd, cwd=str(ROOT), capture_output=True, text=True, timeout=300
        )
    except FileNotFoundError as exc:
        log.append(f"FAIL: command not found ({exc})")
        return False
    except subprocess.TimeoutExpired:
        log.append("FAIL: cargo metadata timed out after 300s")
        return False
    if proc.returncode != 0:
        tail = ((proc.stdout or "") + (proc.stderr or "")).strip().splitlines()[-20:]
        log.extend(tail)
        log.append(f"exit={proc.returncode}")
        return False

    try:
        meta = json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        log.append(f"FAIL: invalid cargo metadata JSON: {exc}")
        return False

    ws_ids = set(meta.get("workspace_members") or [])
    packages = meta.get("packages") or []
    external = [p for p in packages if p.get("id") not in ws_ids]
    if not external:
        log.append("FAIL: cargo metadata returned zero external crates")
        return False

    violations: list[str] = []
    for pkg in external:
        name = pkg.get("name", "<unknown>")
        version = pkg.get("version", "?")
        spdx = (pkg.get("license") or "").strip()
        try:
            passed = evaluate_spdx_expression(spdx, allowed)
        except ValueError as exc:
            violations.append(f"{name} {version}: invalid SPDX ({exc})")
            continue
        if not passed:
            violations.append(f"{name} {version}: disallowed or missing license ({spdx or '<NONE>'})")

    if violations:
        log.append(f"FAIL: {len(violations)} crate license violation(s):")
        log.extend(f"  - {v}" for v in violations[:30])
        return False

    for doc_name in ("THIRD_PARTY_LICENSES.md", "NOTICE"):
        doc_path = ROOT / doc_name
        if not doc_path.exists():
            log.append(f"FAIL: missing {doc_name}")
            return False
        text = doc_path.read_text(encoding="utf-8")
        if "\u2014" in text:
            log.append(f"FAIL: em dash found in {doc_name}")
            return False
        for crate_name in (*_REQUIRED_MPL_CRATES, *_REQUIRED_ELECTION_CRATES):
            if crate_name not in text:
                log.append(f"FAIL: {doc_name} missing required crate attribution: {crate_name}")
                return False
        for aliases in _REQUIRED_OFL_FONTS:
            if not any(alias in text for alias in aliases):
                log.append(f"FAIL: {doc_name} missing required OFL font attribution: {aliases[0]}")
                return False

    sec_path = ROOT / "SECURITY.md"
    if not sec_path.exists():
        log.append("FAIL: missing SECURITY.md")
        return False
    sec_text = sec_path.read_text(encoding="utf-8")
    if "\u2014" in sec_text:
        log.append("FAIL: em dash found in SECURITY.md")
        return False
    sec_lower = sec_text.lower()
    for stale in ("electron", "contextisolation", "nodeintegration"):
        if stale in sec_lower:
            log.append(f"FAIL: SECURITY.md contains stale reference {stale!r}")
            return False
    for required in ("tao", "wry", "modesty-relay", "security@onyxisystems.com"):
        if required not in sec_lower:
            log.append(f"FAIL: SECURITY.md missing required detail {required!r}")
            return False

    log.append(
        f"licenses ok: {len(external)} external crates, 5 MPL-2.0 crates, 6 SIL OFL 1.1 fonts, SECURITY.md verified"
    )
    return True


GATES = {
    "fmt": gate_fmt,
    "hygiene": gate_hygiene,
    "scripts": gate_scripts,
    "desktop": gate_desktop,
    "rust-test": gate_rust_test,
    "clippy": gate_clippy,
    "rust-build": gate_rust_build,
    "licenses": gate_licenses,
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
