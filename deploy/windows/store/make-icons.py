#!/usr/bin/env python3
"""Generate MSIX Assets from desktop/icon.png.

Outputs PNGs into deploy/windows/store/Assets (by default) at the sizes
AppxManifest.xml references:
  StoreLogo.png, Square44x44Logo.png, Square71x71Logo.png,
  Square150x150Logo.png, Square310x310Logo.png, Wide310x150Logo.png
"""
import argparse
import pathlib

from PIL import Image


def square(src: Image.Image, size: int) -> Image.Image:
    rgba = src.convert("RGBA")
    return rgba.resize((size, size), Image.Resampling.LANCZOS)


def wide(src: Image.Image, width: int = 310, height: int = 150) -> Image.Image:
    rgba = src.convert("RGBA")
    # Fit the square icon into the 150px height, centered on transparency.
    icon = rgba.resize((height, height), Image.Resampling.LANCZOS)
    out = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    out.paste(icon, ((width - height) // 2, 0), icon)
    return out


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate MSIX icon assets.")
    parser.add_argument(
        "--source",
        default="desktop/icon.png",
        help="Source square icon (default: desktop/icon.png)",
    )
    parser.add_argument(
        "--out-dir",
        default="deploy/windows/store/Assets",
        help="Output directory (default: deploy/windows/store/Assets)",
    )
    args = parser.parse_args()

    source = pathlib.Path(args.source)
    out_dir = pathlib.Path(args.out_dir)
    if not source.exists():
        raise SystemExit(f"error: source icon not found: {source}")
    src = Image.open(source)
    if src.width != src.height:
        raise SystemExit(
            f"error: source icon must be square, got {src.width}x{src.height}: {source}"
        )
    out_dir.mkdir(parents=True, exist_ok=True)
    jobs = [
        ("StoreLogo.png", square(src, 50)),
        ("Square44x44Logo.png", square(src, 44)),
        ("Square71x71Logo.png", square(src, 71)),
        ("Square150x150Logo.png", square(src, 150)),
        ("Square310x310Logo.png", square(src, 310)),
        ("Wide310x150Logo.png", wide(src)),
    ]
    for name, image in jobs:
        dest = out_dir / name
        image.save(dest, format="PNG")
        print(f"wrote {dest} ({image.width}x{image.height})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
