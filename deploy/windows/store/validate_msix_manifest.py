#!/usr/bin/env python3
"""Validate deploy/windows/store/AppxManifest.xml and Store logo assets (MOD-805).

Runs cross-platform (Linux CI + Windows) without requiring MakeAppx.exe so
manifest regressions, missing icons, or wrong Store PNG dimensions fail fast.
"""
from __future__ import annotations

import argparse
import pathlib
import struct
import sys
import xml.etree.ElementTree as ET

NS = {
    "appx": "http://schemas.microsoft.com/appx/manifest/foundation/windows10",
    "uap": "http://schemas.microsoft.com/appx/manifest/uap/windows10",
    "rescap": "http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities",
}

EXPECTED_ASSETS = {
    "Assets\\StoreLogo.png": (50, 50),
    "Assets\\Square44x44Logo.png": (44, 44),
    "Assets\\Square71x71Logo.png": (71, 71),
    "Assets\\Square150x150Logo.png": (150, 150),
    "Assets\\Square310x310Logo.png": (310, 310),
    "Assets\\Wide310x150Logo.png": (310, 150),
}


def png_dimensions(path: pathlib.Path) -> tuple[int, int]:
    data = path.read_bytes()
    if len(data) < 24 or data[:8] != b"\x89PNG\r\n\x1a\n" or data[12:16] != b"IHDR":
        raise ValueError(f"{path} is not a valid PNG")
    w, h = struct.unpack(">II", data[16:24])
    return w, h


def validate(store_dir: pathlib.Path) -> list[str]:
    errors: list[str] = []
    manifest_path = store_dir / "AppxManifest.xml"
    if not manifest_path.is_file():
        return [f"missing manifest: {manifest_path}"]

    try:
        root = ET.parse(manifest_path).getroot()
    except ET.ParseError as exc:
        return [f"invalid XML in {manifest_path}: {exc}"]

    ident = root.find("appx:Identity", NS)
    if ident is None:
        errors.append("missing <Identity> element")
    else:
        for attr in ("Name", "Publisher", "Version", "ProcessorArchitecture"):
            if not (ident.attrib.get(attr) or "").strip():
                errors.append(f"<Identity> missing {attr}")
        if ident.attrib.get("ProcessorArchitecture") != "x64":
            errors.append(f"unexpected ProcessorArchitecture: {ident.attrib.get('ProcessorArchitecture')!r}")

    props = root.find("appx:Properties", NS)
    if props is None:
        errors.append("missing <Properties> element")
    else:
        pub_disp = (props.findtext("appx:PublisherDisplayName", default="", namespaces=NS) or "").strip()
        if pub_disp != "Onyx Intelligence Systems LLC":
            errors.append(f"PublisherDisplayName must be 'Onyx Intelligence Systems LLC', got {pub_disp!r}")
        logo_ref = (props.findtext("appx:Logo", default="", namespaces=NS) or "").strip()
        if logo_ref != "Assets\\StoreLogo.png":
            errors.append(f"Properties/Logo must be 'Assets\\\\StoreLogo.png', got {logo_ref!r}")

    deps = root.find("appx:Dependencies", NS)
    if deps is None:
        errors.append("missing <Dependencies> element")
    else:
        tdf = deps.find("appx:TargetDeviceFamily", NS)
        if tdf is None or tdf.attrib.get("Name") != "Windows.Desktop":
            errors.append("missing TargetDeviceFamily Name='Windows.Desktop'")
        pkg_deps = [d.attrib.get("Name", "") for d in deps.findall("appx:PackageDependency", NS)]
        if "Microsoft.Web.WebView2" in pkg_deps:
            errors.append("Microsoft.Web.WebView2 is a Win32 Evergreen runtime, not an MSIX PackageDependency")

    app = root.find("appx:Applications/appx:Application", NS)
    if app is None:
        errors.append("missing <Application> element")
    else:
        if app.attrib.get("Executable") != "modesty-desktop.exe":
            errors.append(f"unexpected Executable: {app.attrib.get('Executable')!r}")
        ve = app.find("uap:VisualElements", NS)
        if ve is None:
            errors.append("missing <uap:VisualElements>")
        else:
            dt = ve.find("uap:DefaultTile", NS)
            if dt is None:
                errors.append("missing <uap:DefaultTile> for Store tile logos")
            else:
                for attr, expected_ref in (
                    ("Wide310x150Logo", "Assets\\Wide310x150Logo.png"),
                    ("Square310x310Logo", "Assets\\Square310x310Logo.png"),
                    ("Square71x71Logo", "Assets\\Square71x71Logo.png"),
                ):
                    if dt.attrib.get(attr) != expected_ref:
                        errors.append(f"DefaultTile@{attr} expected {expected_ref!r}, got {dt.attrib.get(attr)!r}")

    # Tile logos belong on <uap:DefaultTile>. MakeAppx rejects the whole package
    # when one sits on <uap:VisualElements> itself.
    for each_app in root.findall("appx:Applications/appx:Application", NS):
        each_ve = each_app.find("uap:VisualElements", NS)
        if each_ve is None:
            continue
        for attr in ("Wide310x150Logo", "Square310x310Logo", "Square71x71Logo"):
            if attr in each_ve.attrib:
                errors.append(
                    f"Application {each_app.attrib.get('Id')!r}: {attr} must be on <uap:DefaultTile>, "
                    "not on <uap:VisualElements>"
                )

    caps = root.find("appx:Capabilities", NS)
    if caps is None:
        errors.append("missing <Capabilities>")
    else:
        rescaps = {c.attrib.get("Name", "") for c in caps.findall("rescap:Capability", NS)}
        stdcaps = {c.attrib.get("Name", "") for c in caps.findall("appx:Capability", NS)}
        if "runFullTrust" not in rescaps:
            errors.append("missing rescap:Capability runFullTrust")
        if "internetClient" not in stdcaps:
            errors.append("missing Capability internetClient")

    for rel_win, expected_size in EXPECTED_ASSETS.items():
        asset_path = store_dir / rel_win.replace("\\", "/")
        if not asset_path.is_file():
            errors.append(f"missing Store asset: {asset_path}")
            continue
        try:
            dims = png_dimensions(asset_path)
            if dims != expected_size:
                errors.append(f"{rel_win} dimensions {dims} != expected {expected_size}")
        except ValueError as exc:
            errors.append(str(exc))

    return errors


def main() -> int:
    ap = argparse.ArgumentParser(description="Validate Modesty MSIX manifest and assets.")
    ap.add_argument(
        "--store-dir",
        default=str(pathlib.Path(__file__).resolve().parent),
        help="Path to deploy/windows/store directory",
    )
    args = ap.parse_args()
    store_dir = pathlib.Path(args.store_dir)
    errs = validate(store_dir)
    if errs:
        for e in errs:
            print(f"FAIL: {e}", file=sys.stderr)
        return 1
    print(f"OK: {store_dir / 'AppxManifest.xml'} and all {len(EXPECTED_ASSETS)} Store PNG assets validated.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
