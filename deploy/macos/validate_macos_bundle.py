#!/usr/bin/env python3
"""Validate macOS installer scaffolding (cross-platform) and built .app/.dmg on macOS."""
from __future__ import annotations

import argparse
import hashlib
import pathlib
import plistlib
import subprocess
import sys


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def validate_scaffolding(macos_dir: pathlib.Path) -> list[str]:
    errs: list[str] = []
    plist_path = macos_dir / "Info.plist"
    script_path = macos_dir / "build-dmg.sh"
    if not plist_path.is_file():
        errs.append(f"missing {plist_path}")
    else:
        try:
            data = plistlib.loads(plist_path.read_bytes())
        except Exception as exc:  # noqa: BLE001
            errs.append(f"invalid Info.plist: {exc}")
            data = {}
        expected = {
            "CFBundleName": "Modesty",
            "CFBundleIdentifier": "com.onyxisystems.modesty",
            "CFBundleExecutable": "modesty-desktop",
            "CFBundleIconFile": "Modesty",
            "CFBundlePackageType": "APPL",
        }
        for k, v in expected.items():
            if data.get(k) != v:
                errs.append(f"Info.plist {k}: expected {v!r}, got {data.get(k)!r}")
    if not script_path.is_file():
        errs.append(f"missing {script_path}")
    else:
        proc = subprocess.run(["bash", "-n", str(script_path)], capture_output=True, text=True)
        if proc.returncode != 0:
            errs.append(f"build-dmg.sh syntax error: {proc.stderr.strip()}")
    return errs


def validate_out_dir(out_dir: pathlib.Path) -> list[str]:
    errs: list[str] = []
    app = out_dir / "dmg-stage" / "Modesty.app"
    if not app.is_dir():
        errs.append(f"missing built bundle {app}")
    else:
        for rel in (
            "Contents/Info.plist",
            "Contents/MacOS/modesty-desktop",
            "Contents/MacOS/modesty",
            "Contents/Resources/Modesty.icns",
            "Contents/Resources/desktop/renderer/index.html",
            "Contents/Resources/data/model-recommendations.v1.json",
        ):
            if not (app / rel).is_file():
                errs.append(f"Modesty.app missing {rel}")
        if list(app.rglob("*.basalt")):
            errs.append("Modesty.app contains bundled .basalt weights")
        cs = subprocess.run(["codesign", "--verify", "--deep", "--strict", str(app)], capture_output=True, text=True)
        if cs.returncode != 0:
            errs.append(f"codesign verify failed: {cs.stderr.strip()}")
        ver = subprocess.run([str(app / "Contents/MacOS/modesty"), "--version"], capture_output=True, text=True)
        if ver.returncode != 0 or "modesty" not in ver.stdout.lower():
            errs.append(f"bundled modesty --version failed: {ver.stdout} {ver.stderr}")

    dmgs = sorted(out_dir.glob("Modesty-*-macos-*.dmg"))
    if not dmgs:
        errs.append(f"no .dmg found in {out_dir}")
    else:
        dmg = dmgs[-1]
        sha_file = pathlib.Path(f"{dmg}.sha256")
        if not sha_file.is_file():
            errs.append(f"missing {sha_file}")
        elif sha_file.read_text(encoding="utf-8").split()[0].lower() != sha256_file(dmg):
            errs.append(f"dmg sha256 mismatch for {dmg}")
        hv = subprocess.run(["hdiutil", "verify", str(dmg)], capture_output=True, text=True)
        if hv.returncode != 0:
            errs.append(f"hdiutil verify failed: {hv.stderr.strip()}")
    return errs


def main() -> int:
    ap = argparse.ArgumentParser(description="Validate macOS Modesty installer scaffolding and artifacts.")
    ap.add_argument("--macos-dir", default=str(pathlib.Path(__file__).resolve().parent))
    ap.add_argument("--out-dir", default=None)
    args = ap.parse_args()
    errs = validate_scaffolding(pathlib.Path(args.macos_dir))
    if args.out_dir:
        errs.extend(validate_out_dir(pathlib.Path(args.out_dir)))
    if errs:
        for e in errs:
            print(f"FAIL: {e}", file=sys.stderr)
        return 1
    print("OK: macOS installer scaffolding and artifacts validated.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
