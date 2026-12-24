#!/usr/bin/env python3
"""Generate deterministic release checksums and manifests from built artifacts.

Outputs inside --out-dir (default: --dist-dir):
  1) SHA256SUMS.txt                  — sorted SHA-256 checksums for all artifacts
  2) updates-manifest.json           — modesty-peer UpdatesManifest v1 schema
                                       (optionally P-256 signed via `modesty update sign-manifest`)
  3) direct-download-manifest.json   — onyxisystems.com R2 multi-OS Free download manifest
"""
from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import pathlib
import re
import subprocess
import sys

IGNORED_NAMES = {
    "SHA256SUMS.txt",
    "updates-manifest.json",
    "direct-download-manifest.json",
    "manifest.json",
}
IGNORED_SUFFIXES = (".sha256", ".sig")
BANNED_SECRET_SUFFIXES = (".pem", ".key", ".pfx", ".p12")

RAW_PLATFORM_MAP = {
    "modesty-Linux-X64": "server-linux-x86_64",
    "modesty-Linux-ARM64": "server-linux-aarch64",
    "modesty-macOS-ARM64": "server-macos-aarch64",
    "modesty-macOS-X64": "server-macos-x86_64",
    "modesty-Windows-X64.exe": "server-windows-x86_64",
    "modesty-desktop-Linux-X64": "desktop-linux-x86_64",
    "modesty-desktop-Linux-ARM64": "desktop-linux-aarch64",
    "modesty-desktop-macOS-ARM64": "desktop-macos-aarch64",
    "modesty-desktop-macOS-X64": "desktop-macos-x86_64",
    "modesty-desktop-Windows-X64.exe": "desktop-windows-x86_64",
}

DIRECT_PLATFORM_ORDER = (
    "windows-x64",
    "windows-x64-zip",
    "macos-arm64",
    "macos-x64",
    "linux-x86_64",
    "linux-deb",
    "linux-arm64",
    "linux-arm64-deb",
)


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def normalize_version(raw: str) -> str:
    v = raw.strip()
    if v.startswith("v") and len(v) > 1 and v[1].isdigit():
        v = v[1:]
    if not re.match(r"^[0-9][0-9A-Za-z.+-]*$", v):
        raise ValueError(f"invalid version string: {raw!r}")
    return v


def classify_artifact(filename: str) -> tuple[str | None, dict | None]:
    """Return (updates_platform, direct_download_meta) for a release filename."""
    if filename in RAW_PLATFORM_MAP:
        return RAW_PLATFORM_MAP[filename], None

    lower = filename.lower()
    if lower.endswith(".msix"):
        return (
            "installer-windows-x86_64-msix",
            {
                "id": "windows-x64",
                "label": "Windows (MSIX Installer)",
                "os": "windows",
                "arch": "x64",
                "format": "msix",
                "verify_cmd": f"Get-FileHash .\\{filename} -Algorithm SHA256",
            },
        )
    if lower.endswith("-windows-x64.zip") or lower.endswith("-windows-x86_64.zip"):
        return (
            "installer-windows-x86_64-zip",
            {
                "id": "windows-x64-zip",
                "label": "Windows (Portable ZIP)",
                "os": "windows",
                "arch": "x64",
                "format": "zip",
                "verify_cmd": f"Get-FileHash .\\{filename} -Algorithm SHA256",
            },
        )
    if lower.endswith("-macos-arm64.dmg") or lower.endswith("-macos-aarch64.dmg"):
        return (
            "installer-macos-aarch64",
            {
                "id": "macos-arm64",
                "label": "macOS (Apple Silicon DMG)",
                "os": "macos",
                "arch": "arm64",
                "format": "dmg",
                "verify_cmd": f"shasum -a 256 ./{filename}",
            },
        )
    if lower.endswith("-macos-x86_64.dmg") or lower.endswith("-macos-x64.dmg"):
        return (
            "installer-macos-x86_64",
            {
                "id": "macos-x64",
                "label": "macOS (Intel DMG)",
                "os": "macos",
                "arch": "x64",
                "format": "dmg",
                "verify_cmd": f"shasum -a 256 ./{filename}",
            },
        )
    if lower.endswith("-linux-x86_64.tar.gz") or lower.endswith("-linux-amd64.tar.gz"):
        return (
            "installer-linux-x86_64",
            {
                "id": "linux-x86_64",
                "label": "Linux x86_64 (Portable tar.gz)",
                "os": "linux",
                "arch": "x86_64",
                "format": "tar.gz",
                "verify_cmd": f"sha256sum ./{filename}",
            },
        )
    if lower.endswith("-linux-x86_64.deb") or lower.endswith("-linux-amd64.deb"):
        return (
            "installer-linux-x86_64-deb",
            {
                "id": "linux-deb",
                "label": "Linux x86_64 (Debian/Ubuntu .deb)",
                "os": "linux",
                "arch": "x86_64",
                "format": "deb",
                "verify_cmd": f"sha256sum ./{filename}",
            },
        )
    if lower.endswith("-linux-arm64.tar.gz") or lower.endswith("-linux-aarch64.tar.gz"):
        return (
            "installer-linux-aarch64",
            {
                "id": "linux-arm64",
                "label": "Linux ARM64 (Portable tar.gz)",
                "os": "linux",
                "arch": "arm64",
                "format": "tar.gz",
                "verify_cmd": f"sha256sum ./{filename}",
            },
        )
    if lower.endswith("-linux-arm64.deb") or lower.endswith("-linux-aarch64.deb"):
        return (
            "installer-linux-aarch64-deb",
            {
                "id": "linux-arm64-deb",
                "label": "Linux ARM64 (Debian/Ubuntu .deb)",
                "os": "linux",
                "arch": "arm64",
                "format": "deb",
                "verify_cmd": f"sha256sum ./{filename}",
            },
        )
    return None, None


def collect_artifacts(dist_dir: pathlib.Path) -> list[pathlib.Path]:
    files: list[pathlib.Path] = []
    for p in sorted(dist_dir.iterdir(), key=lambda x: x.name):
        if not p.is_file():
            continue
        if p.name in IGNORED_NAMES or p.name.startswith("."):
            continue
        if any(p.name.lower().endswith(sfx) for sfx in BANNED_SECRET_SUFFIXES):
            raise ValueError(
                f"refusing to include private key / certificate file in release dist dir: {p.name}"
            )
        if any(p.name.endswith(sfx) for sfx in IGNORED_SUFFIXES):
            continue
        files.append(p)
    return files


def build_manifests(
    dist_dir: pathlib.Path,
    out_dir: pathlib.Path,
    version: str,
    channel: str = "stable",
    download_base_url: str = "",
    published_at: str | None = None,
    published_by: str = "release-pipeline",
    release_notes: str = "",
    r2_prefix: str = "releases",
) -> dict:
    ver = normalize_version(version)
    ts = published_at or dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    base_url = download_base_url.rstrip("/")
    r2_root = r2_prefix.strip("/")

    artifacts = collect_artifacts(dist_dir)
    if not artifacts:
        raise ValueError(f"no release artifacts found in {dist_dir}")

    out_dir.mkdir(parents=True, exist_ok=True)
    checksum_lines: list[str] = []
    updates_releases: list[dict] = []
    direct_artifacts: dict[str, dict] = {}

    for path in artifacts:
        digest = sha256_file(path)
        size = path.stat().st_size
        checksum_lines.append(f"{digest}  {path.name}")

        updates_platform, direct_meta = classify_artifact(path.name)
        if updates_platform:
            entry = {
                "platform": updates_platform,
                "channel": channel,
                "version": ver,
                "filename": path.name,
                "sha256": digest,
                "bytes": size,
                "release_notes": release_notes,
                "published_at": ts,
                "published_by": published_by,
                "mandatory": False,
            }
            if base_url:
                entry["install_url"] = f"{base_url}/{path.name}"
            updates_releases.append(entry)

        if direct_meta:
            pid = direct_meta["id"]
            direct_artifacts[pid] = {
                "platform": pid,
                "label": direct_meta["label"],
                "os": direct_meta["os"],
                "arch": direct_meta["arch"],
                "format": direct_meta["format"],
                "version": ver,
                "filename": path.name,
                "r2_key": f"{r2_root}/{pid}/{path.name}" if r2_root else f"{pid}/{path.name}",
                "size_bytes": size,
                "sha256": digest,
                "verify_cmd": direct_meta["verify_cmd"],
                "published_at": ts,
            }

    sums_path = out_dir / "SHA256SUMS.txt"
    sums_path.write_text("\n".join(checksum_lines) + "\n", encoding="utf-8")

    updates_manifest = {
        "schema_version": 1,
        "updated_at": ts,
        "releases": updates_releases,
    }
    updates_path = out_dir / "updates-manifest.json"
    updates_path.write_text(
        json.dumps(updates_manifest, indent=2) + "\n", encoding="utf-8"
    )

    ordered_direct: dict[str, dict] = {}
    for pid in DIRECT_PLATFORM_ORDER:
        if pid in direct_artifacts:
            ordered_direct[pid] = direct_artifacts[pid]
    for pid in sorted(direct_artifacts):
        if pid not in ordered_direct:
            ordered_direct[pid] = direct_artifacts[pid]

    primary = next(iter(ordered_direct.values()), None)
    direct_manifest = {
        "product": "modesty-desktop",
        "tier": "free",
        "price_usd": 0,
        "pro_price_usd_monthly": 5,
        "version": ver,
        "published_at": ts,
        "platform": primary["platform"] if primary else "windows-x64",
        "filename": primary["filename"] if primary else "",
        "r2_key": primary["r2_key"] if primary else "",
        "size_bytes": primary["size_bytes"] if primary else 0,
        "sha256": primary["sha256"] if primary else "",
        "artifacts": ordered_direct,
    }
    direct_path = out_dir / "direct-download-manifest.json"
    direct_path.write_text(
        json.dumps(direct_manifest, indent=2) + "\n", encoding="utf-8"
    )

    return {
        "sums_path": str(sums_path),
        "updates_path": str(updates_path),
        "direct_path": str(direct_path),
        "artifact_count": len(artifacts),
        "updates_count": len(updates_releases),
        "direct_count": len(ordered_direct),
    }


def sign_updates_manifest(
    modesty_bin: pathlib.Path,
    key_path: pathlib.Path,
    manifest_path: pathlib.Path,
    key_id: str | None = None,
) -> None:
    cmd = [
        str(modesty_bin),
        "update",
        "sign-manifest",
        "--key",
        str(key_path),
        "--manifest",
        str(manifest_path),
    ]
    if key_id:
        cmd.extend(["--key-id", key_id])
    proc = subprocess.run(cmd, capture_output=True, text=True)
    if proc.returncode != 0:
        raise RuntimeError(
            f"modesty update sign-manifest failed (exit {proc.returncode}): "
            f"{proc.stderr.strip() or proc.stdout.strip()}"
        )


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--dist-dir", type=pathlib.Path, required=True)
    ap.add_argument("--out-dir", type=pathlib.Path, default=None)
    ap.add_argument("--version", required=True)
    ap.add_argument("--channel", default="stable")
    ap.add_argument("--download-base-url", default="")
    ap.add_argument("--published-at", default=None)
    ap.add_argument("--published-by", default="release-pipeline")
    ap.add_argument("--release-notes", default="")
    ap.add_argument("--r2-prefix", default="releases")
    ap.add_argument("--sign-key", type=pathlib.Path, default=None)
    ap.add_argument("--key-id", default=None)
    ap.add_argument("--modesty-bin", type=pathlib.Path, default=None)
    args = ap.parse_args(argv)

    out_dir = args.out_dir or args.dist_dir
    res = build_manifests(
        dist_dir=args.dist_dir,
        out_dir=out_dir,
        version=args.version,
        channel=args.channel,
        download_base_url=args.download_base_url,
        published_at=args.published_at,
        published_by=args.published_by,
        release_notes=args.release_notes,
        r2_prefix=args.r2_prefix,
    )

    if args.sign_key is not None:
        if args.modesty_bin is None:
            ap.error("--modesty-bin is required when --sign-key is specified")
        sign_updates_manifest(
            modesty_bin=args.modesty_bin,
            key_path=args.sign_key,
            manifest_path=pathlib.Path(res["updates_path"]),
            key_id=args.key_id,
        )
        res["signed"] = True
    else:
        res["signed"] = False

    print(json.dumps(res, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
