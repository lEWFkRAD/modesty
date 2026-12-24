#!/usr/bin/env python3
"""Unit tests for deploy/build-release-manifest.py."""
from __future__ import annotations

import hashlib
import importlib.util
import json
import pathlib
import tempfile
import unittest

MOD_PATH = pathlib.Path(__file__).resolve().parent / "build-release-manifest.py"
SPEC = importlib.util.spec_from_file_location("build_release_manifest", MOD_PATH)
assert SPEC and SPEC.loader
MOD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MOD)


class BuildReleaseManifestTests(unittest.TestCase):
    def test_generates_checksums_updates_and_direct_manifests(self) -> None:
        with tempfile.TemporaryDirectory(prefix="modesty-manifest-test-") as td:
            dist = pathlib.Path(td)
            samples = {
                "modesty-Linux-X64": b"linux-cli-bin",
                "modesty-desktop-Linux-X64": b"linux-desktop-bin",
                "Modesty-1.2.3-linux-x86_64.tar.gz": b"linux-tarball",
                "Modesty-1.2.3-linux-x86_64.deb": b"linux-deb",
                "Modesty-1.2.3-macos-arm64.dmg": b"macos-dmg",
                "Modesty-1.2.3.0.msix": b"windows-msix",
                "Modesty-1.2.3-linux-x86_64.tar.gz.sha256": b"ignored-sidecar",
            }
            for name, payload in samples.items():
                (dist / name).write_bytes(payload)

            res = MOD.build_manifests(
                dist_dir=dist,
                out_dir=dist,
                version="v1.2.3",
                channel="stable",
                download_base_url="https://github.com/lEWFkRAD/modesty/releases/download/v1.2.3",
                published_at="2026-12-23T18:00:00Z",
                published_by="test-ci",
            )
            self.assertEqual(res["artifact_count"], 6)
            self.assertEqual(res["updates_count"], 6)
            self.assertEqual(res["direct_count"], 4)

            sums = (dist / "SHA256SUMS.txt").read_text(encoding="utf-8").splitlines()
            self.assertEqual(len(sums), 6)
            expected_msix_sha = hashlib.sha256(b"windows-msix").hexdigest()
            self.assertIn(f"{expected_msix_sha}  Modesty-1.2.3.0.msix", sums)

            updates = json.loads((dist / "updates-manifest.json").read_text(encoding="utf-8"))
            self.assertEqual(updates["schema_version"], 1)
            by_plat = {r["platform"]: r for r in updates["releases"]}
            self.assertEqual(by_plat["server-linux-x86_64"]["version"], "1.2.3")
            self.assertEqual(by_plat["installer-windows-x86_64-msix"]["sha256"], expected_msix_sha)
            self.assertTrue(
                by_plat["installer-macos-aarch64"]["install_url"].endswith(
                    "/v1.2.3/Modesty-1.2.3-macos-arm64.dmg"
                )
            )

            direct = json.loads((dist / "direct-download-manifest.json").read_text(encoding="utf-8"))
            self.assertEqual(direct["tier"], "free")
            self.assertEqual(direct["price_usd"], 0)
            self.assertEqual(direct["pro_price_usd_monthly"], 5)
            self.assertEqual(direct["platform"], "windows-x64")
            self.assertEqual(direct["sha256"], expected_msix_sha)
            self.assertEqual(
                list(direct["artifacts"].keys()),
                ["windows-x64", "macos-arm64", "linux-x86_64", "linux-deb"],
            )
            self.assertEqual(
                direct["artifacts"]["linux-x86_64"]["r2_key"],
                "releases/linux-x86_64/Modesty-1.2.3-linux-x86_64.tar.gz",
            )

    def test_rejects_empty_dir_and_bad_version(self) -> None:
        with tempfile.TemporaryDirectory(prefix="modesty-manifest-empty-") as td:
            empty = pathlib.Path(td)
            with self.assertRaises(ValueError):
                MOD.build_manifests(empty, empty, version="1.0.0")
            (empty / "modesty-Linux-X64").write_bytes(b"bin")
            with self.assertRaises(ValueError):
                MOD.build_manifests(empty, empty, version="../bad")

    def test_refuses_private_key_files_in_dist_dir(self) -> None:
        with tempfile.TemporaryDirectory(prefix="modesty-manifest-secret-") as td:
            dist = pathlib.Path(td)
            (dist / "modesty-Linux-X64").write_bytes(b"bin")
            (dist / "release-signing.pem").write_text("PRIVATE KEY", encoding="utf-8")
            with self.assertRaises(ValueError):
                MOD.build_manifests(dist, dist, version="1.0.0")


if __name__ == "__main__":
    unittest.main()
