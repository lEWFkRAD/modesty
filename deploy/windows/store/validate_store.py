#!/usr/bin/env python3
"""Validate MOD-813 Store-submission inputs (cross-platform, no Windows needed).

Checks the checked-in manifest template, required logo assets, the
.msixupload packaging path in build-msix.ps1, and the Partner Center listing.
With --msixupload PATH, also validates a built .msixupload zip: it must be a
zip whose root contains exactly one .msix file.

Exit 0 = ready for a Windows build; 1 = problems (printed, one per line).
"""
import argparse
import sys
import zipfile
from pathlib import Path

REQUIRED_ASSETS = [
    "Square44x44Logo.png",
    "Square71x71Logo.png",
    "Square150x150Logo.png",
    "Square310x310Logo.png",
    "Wide310x150Logo.png",
    "StoreLogo.png",
]
MANIFEST_TOKENS = ("__IDENTITY_NAME__", "__PUBLISHER__", "__VERSION__")
LISTING_SECTIONS = (
    "## App title and description",
    "## Screenshots",
    "## Submission checklist",
)


def find_listing_todos(store_dir: Path) -> list[str]:
    listing = store_dir / "store-listing.md"
    if not listing.is_file():
        return []
    text = listing.read_text(encoding="utf-8", errors="replace")
    return [line.strip() for line in text.splitlines() if "TODO(" in line]


def validate(store_dir: Path, msixupload: Path | None = None, strict: bool = False) -> list[str]:
    errors: list[str] = []

    manifest = store_dir / "AppxManifest.xml"
    if not manifest.is_file():
        errors.append(f"missing {manifest}")
    else:
        text = manifest.read_text(encoding="utf-8", errors="replace")
        for token in MANIFEST_TOKENS:
            if token not in text:
                errors.append(f"AppxManifest.xml missing substitution token {token}")
        if "ProcessorArchitecture=\"x64\"" not in text:
            errors.append("AppxManifest.xml must declare ProcessorArchitecture x64")

    for name in REQUIRED_ASSETS:
        asset = store_dir / "Assets" / name
        if not asset.is_file() or asset.stat().st_size == 0:
            errors.append(f"missing or empty Store asset: Assets/{name}")

    build = store_dir / "build-msix.ps1"
    if not build.is_file():
        errors.append(f"missing {build}")
    else:
        text = build.read_text(encoding="utf-8", errors="replace")
        if ".msixupload" not in text or "[switch]$Store" not in text:
            errors.append("build-msix.ps1 must support -Store producing a .msixupload")
        if "Compress-Archive" not in text:
            errors.append("build-msix.ps1 -Store must zip the .msix into the .msixupload")

    listing = store_dir / "store-listing.md"
    if not listing.is_file():
        errors.append(f"missing {listing}")
    else:
        text = listing.read_text(encoding="utf-8", errors="replace")
        for section in LISTING_SECTIONS:
            if section not in text:
                errors.append(f"store-listing.md missing section: {section}")
        if strict:
            todos = find_listing_todos(store_dir)
            if todos:
                errors.append(
                    f"store-listing.md still contains unresolved TODO placeholder(s): {todos[0]}"
                )

    if msixupload is not None:
        if not msixupload.is_file():
            errors.append(f"missing --msixupload file: {msixupload}")
        elif not zipfile.is_zipfile(msixupload):
            errors.append(f"{msixupload} is not a zip (.msixupload container)")
        else:
            with zipfile.ZipFile(msixupload) as zf:
                names = [n for n in zf.namelist() if n.lower().endswith(".msix")]
                roots = [n for n in names if "/" not in n and "\\" not in n]
            if len(roots) != 1:
                errors.append(
                    f".msixupload must contain exactly one root-level .msix, found {len(roots)}: {names}"
                )
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--store-dir", type=Path, default=Path(__file__).resolve().parent)
    parser.add_argument("--msixupload", type=Path, default=None)
    parser.add_argument(
        "--strict",
        action="store_true",
        help="Fail if store-listing.md still contains unresolved TODO(...) placeholders.",
    )
    args = parser.parse_args(argv)
    errors = validate(args.store_dir, args.msixupload, strict=args.strict)
    if errors:
        print("STORE VALIDATION FAILED:")
        for error in errors:
            print(f"  - {error}")
        return 1
    todos = find_listing_todos(args.store_dir)
    if todos:
        print(
            f"STORE VALIDATION WARNING: {len(todos)} unresolved TODO placeholder(s) in store-listing.md (pass --strict to enforce before submission)"
        )
    print("STORE VALIDATION OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
