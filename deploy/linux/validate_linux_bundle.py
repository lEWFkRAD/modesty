#!/usr/bin/env python3
"""Validate Linux installer scaffolding and (when built) .deb + .tar.gz lifecycle."""
from __future__ import annotations

import argparse
import hashlib
import pathlib
import subprocess
import sys
import tarfile
import tempfile


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def validate_scaffolding(linux_dir: pathlib.Path) -> list[str]:
    errs: list[str] = []
    desktop = linux_dir / "modesty.desktop"
    script = linux_dir / "build-linux.sh"
    if not desktop.is_file():
        errs.append(f"missing {desktop}")
    else:
        txt = desktop.read_text(encoding="utf-8")
        for req in ("[Desktop Entry]", "Type=Application", "Name=Modesty", "Exec=modesty-desktop", "Icon=modesty"):
            if req not in txt:
                errs.append(f"modesty.desktop missing {req!r}")
    if not script.is_file():
        errs.append(f"missing {script}")
    else:
        proc = subprocess.run(["bash", "-n", str(script)], capture_output=True, text=True)
        if proc.returncode != 0:
            errs.append(f"build-linux.sh syntax error: {proc.stderr.strip()}")
    return errs


def validate_artifacts(out_dir: pathlib.Path) -> list[str]:
    errs: list[str] = []
    tars = sorted(out_dir.glob("Modesty-*-linux-*.tar.gz"))
    if not tars:
        return [f"no Linux .tar.gz artifact found in {out_dir}"]
    tar_path = tars[-1]
    sha_path = pathlib.Path(f"{tar_path}.sha256")
    if not sha_path.is_file():
        errs.append(f"missing checksum file {sha_path}")
    else:
        expected = sha_path.read_text(encoding="utf-8").split()[0].lower()
        actual = sha256_file(tar_path)
        if expected != actual:
            errs.append(f"tar.gz sha256 mismatch: {expected} != {actual}")

    with tarfile.open(tar_path, "r:gz") as tf:
        names = tf.getnames()
    if any(n.lower().endswith((".basalt", ".gguf", ".onnx")) for n in names):
        errs.append("tar.gz contains bundled model weights")
    if any("/desktop/tests" in n or n.endswith("/desktop/check.mjs") for n in names):
        errs.append("tar.gz leaked dev/test files from desktop/")
    for suffix in ("/bin/modesty", "/bin/modesty-desktop", "/share/modesty/desktop/renderer/index.html", "/install.sh", "/uninstall.sh"):
        if not any(n.endswith(suffix) for n in names):
            errs.append(f"tar.gz missing {suffix}")

    # Full isolated install -> verify -> uninstall -> reinstall test
    with tempfile.TemporaryDirectory(prefix="modesty-linux-e2e-") as td:
        root = pathlib.Path(td)
        extract_dir = root / "extract"
        prefix_dir = root / "prefix"
        extract_dir.mkdir()
        with tarfile.open(tar_path, "r:gz") as tf:
            tf.extractall(extract_dir)
        bundle_root = next(extract_dir.iterdir())

        for cycle in (1, 2):
            p_in = subprocess.run(
                ["bash", str(bundle_root / "install.sh"), "--prefix", str(prefix_dir)],
                capture_output=True,
                text=True,
            )
            if p_in.returncode != 0:
                errs.append(f"install.sh cycle {cycle} failed: {p_in.stderr}")
                break
            for rel in (
                "bin/modesty",
                "bin/modesty-desktop",
                "share/modesty/desktop/renderer/index.html",
                "share/modesty/data/model-recommendations.v2.json",
                "share/applications/modesty.desktop",
                "share/icons/hicolor/256x256/apps/modesty.png",
            ):
                if not (prefix_dir / rel).is_file():
                    errs.append(f"cycle {cycle}: missing installed file {rel}")
            ver = subprocess.run([str(prefix_dir / "bin/modesty"), "--version"], capture_output=True, text=True)
            if ver.returncode != 0 or "modesty" not in ver.stdout.lower():
                errs.append(f"cycle {cycle}: installed modesty --version failed: {ver.stdout} {ver.stderr}")
            if cycle == 1:
                p_un = subprocess.run(
                    ["bash", str(bundle_root / "uninstall.sh"), "--prefix", str(prefix_dir)],
                    capture_output=True,
                    text=True,
                )
                if p_un.returncode != 0:
                    errs.append(f"uninstall.sh failed: {p_un.stderr}")
                    break
                if (prefix_dir / "bin/modesty-desktop").exists() or (prefix_dir / "share/modesty").exists():
                    errs.append("uninstall.sh left installed files behind")

    debs = sorted(out_dir.glob("Modesty-*-linux-*.deb"))
    for deb in debs:
        deb_sha = pathlib.Path(f"{deb}.sha256")
        if not deb_sha.is_file() or deb_sha.read_text(encoding="utf-8").split()[0].lower() != sha256_file(deb):
            errs.append(f".deb sha256 missing or mismatch for {deb}")
        contents = subprocess.run(["dpkg-deb", "--contents", str(deb)], capture_output=True, text=True)
        if contents.returncode != 0:
            errs.append(f"dpkg-deb --contents failed: {contents.stderr}")
        else:
            if any(ext in contents.stdout.lower() for ext in (".basalt", ".gguf", ".onnx")):
                errs.append(".deb contains bundled model weights")
            if "/desktop/tests" in contents.stdout:
                errs.append(".deb leaked dev/test files from desktop/")
            for req in ("./usr/bin/modesty", "./usr/bin/modesty-desktop", "./usr/share/modesty/desktop/renderer/index.html", "./usr/share/applications/modesty.desktop"):
                if req not in contents.stdout:
                    errs.append(f".deb missing {req}")
    return errs


def main() -> int:
    ap = argparse.ArgumentParser(description="Validate Linux installer scripts and built packages.")
    ap.add_argument("--linux-dir", default=str(pathlib.Path(__file__).resolve().parent))
    ap.add_argument("--out-dir", default=None, help="Optional built artifacts directory to verify end-to-end")
    args = ap.parse_args()
    errs = validate_scaffolding(pathlib.Path(args.linux_dir))
    if args.out_dir:
        errs.extend(validate_artifacts(pathlib.Path(args.out_dir)))
    if errs:
        for e in errs:
            print(f"FAIL: {e}", file=sys.stderr)
        return 1
    print("OK: Linux installer scaffolding and artifacts validated.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
