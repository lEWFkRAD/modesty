#!/usr/bin/env python3
"""Structural checks for the Windows MSIX packaging (MOD-806).

Runs anywhere with python3 (no PowerShell / Windows needed). Verifies the
manifest exposes both binaries, build-msix.ps1 stages both and rejects a
bundled model pack, and test-msix.ps1 exercises install/uninstall/reinstall.
"""
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

STORE = Path(__file__).resolve().parent
NS = {
    "appx": "http://schemas.microsoft.com/appx/manifest/foundation/windows10",
    "uap": "http://schemas.microsoft.com/appx/manifest/uap/windows10",
}

def check(cond, msg):
    print(("PASS " if cond else "FAIL ") + msg)
    return bool(cond)

def main():
    ok = True
    manifest = ET.parse(STORE / "AppxManifest.xml").getroot()
    apps = {a.get("Id"): a.get("Executable") for a in manifest.findall(".//appx:Application", NS)}
    ok &= check(apps.get("Modesty") == "modesty-desktop.exe", "manifest launches modesty-desktop.exe")
    ok &= check(apps.get("ModestyCLI") == "modesty.exe", "manifest launches modesty.exe (both binaries packaged)")
    ok &= check(all(a.get("EntryPoint") == "Windows.FullTrustApplication" for a in manifest.findall(".//appx:Application", NS)),
                "all applications are FullTrust")

    build = (STORE / "build-msix.ps1").read_text(encoding="utf-8")
    ok &= check('Join-Path $ReleaseDir "modesty.exe"' in build, "build-msix.ps1 stages modesty.exe")
    ok &= check('Join-Path $ReleaseDir "modesty-desktop.exe"' in build, "build-msix.ps1 stages modesty-desktop.exe")
    ok &= check(".gguf" in build and "Model pack must not be bundled" in build,
                "build-msix.ps1 rejects a bundled model pack (first-run download)")

    # The release builders sign with a password-protected certificate.
    ok &= check("[string]$CertPassword" in build, "build-msix.ps1 accepts -CertPassword")

    test = (STORE / "test-msix.ps1").read_text(encoding="utf-8")
    for needle in ("Add-AppxPackage", "Remove-AppxPackage", "Assert-PackageAbsent", "--version", "FreshProfile"):
        ok &= check(needle in test, f"test-msix.ps1 covers {needle}")

    print("ALL PASS" if ok else "FAILURES PRESENT")
    return 0 if ok else 1

if __name__ == "__main__":
    sys.exit(main())
