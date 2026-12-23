#!/usr/bin/env python3
"""Non-destructively merge Hermes MEMORY.md and USER.md into Modesty's data dir.

Never overwrites existing Modesty entries, skips blank/header-only lines,
deduplicates case-insensitively on normalized text, and creates a timestamped
`.bak` copy before modifying any destination file. Defaults to --dry-run.

Examples:
  python3 merge_hermes_memories.py --dry-run
  python3 merge_hermes_memories.py --apply
  python3 merge_hermes_memories.py --hermes-dir "%LOCALAPPDATA%\\hermes\\memories" --modesty-dir "%LOCALAPPDATA%\\Modesty" --apply
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
from datetime import datetime
from pathlib import Path

MANAGED_FILES = ("MEMORY.md", "USER.md")


def default_hermes_memories_dir() -> Path:
    if os.environ.get("HERMES_HOME"):
        return Path(os.environ["HERMES_HOME"]).expanduser() / "memories"
    if os.name == "nt" and os.environ.get("LOCALAPPDATA"):
        cand = Path(os.environ["LOCALAPPDATA"]) / "hermes" / "memories"
        if cand.exists():
            return cand
    return Path.home() / ".hermes" / "memories"


def default_modesty_dir() -> Path:
    if os.environ.get("MODESTY_DATA_DIR"):
        return Path(os.environ["MODESTY_DATA_DIR"]).expanduser()
    if os.name == "nt" and os.environ.get("LOCALAPPDATA"):
        return Path(os.environ["LOCALAPPDATA"]) / "Modesty"
    return Path.home() / ".modesty"


def normalize_entry(line: str) -> str:
    stripped = line.strip()
    stripped = re.sub(r"^[-*•]\s+", "", stripped)
    stripped = re.sub(r"\s+", " ", stripped)
    return stripped.lower()


def extract_content_lines(text: str) -> list[str]:
    out: list[str] = []
    for raw in text.splitlines():
        s = raw.strip()
        if not s:
            continue
        # Skip pure markdown headings or horizontal rules as standalone entries
        if re.match(r"^#{1,6}\s+", s) or re.match(r"^[-*_]{3,}$", s):
            continue
        out.append(raw.rstrip())
    return out


def merge_markdown_memory(src_text: str, dst_text: str, section_title: str) -> tuple[str, int, int]:
    existing_norm = {normalize_entry(line) for line in extract_content_lines(dst_text)}
    src_lines = extract_content_lines(src_text)
    added: list[str] = []
    skipped = 0
    for line in src_lines:
        norm = normalize_entry(line)
        if not norm or norm in existing_norm:
            skipped += 1
            continue
        existing_norm.add(norm)
        added.append(line if re.match(r"^\s*[-*]\s+", line) else f"- {line.strip()}")

    if not added:
        return dst_text, 0, skipped

    base = dst_text.rstrip()
    block = f"\n\n## {section_title}\n\n" + "\n".join(added) + "\n"
    merged = (base + block) if base else (f"# {section_title}\n\n" + "\n".join(added) + "\n")
    return merged, len(added), skipped


def run_merge(hermes_dir: Path, modesty_dir: Path, apply: bool = False) -> dict[str, object]:
    stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
    report: dict[str, object] = {
        "mode": "apply" if apply else "dry-run",
        "hermes_dir": str(hermes_dir),
        "modesty_dir": str(modesty_dir),
        "files": {},
    }
    files_report: dict[str, dict[str, object]] = {}

    for fname in MANAGED_FILES:
        src = hermes_dir / fname
        dst = modesty_dir / fname
        if not src.is_file():
            files_report[fname] = {"status": "source-missing", "added": 0, "skipped_dupes": 0}
            continue
        src_text = src.read_text(encoding="utf-8", errors="replace")
        dst_text = dst.read_text(encoding="utf-8", errors="replace") if dst.is_file() else ""
        merged, added, skipped = merge_markdown_memory(
            src_text, dst_text, section_title=f"Imported from Hermes ({fname})"
        )
        entry: dict[str, object] = {
            "status": "updated" if (apply and added > 0) else ("would-update" if added > 0 else "no-new-entries"),
            "added": added,
            "skipped_dupes": skipped,
        }
        if apply and added > 0:
            modesty_dir.mkdir(parents=True, exist_ok=True)
            if dst.is_file():
                bak = dst.with_name(f"{fname}.bak-merge-{stamp}")
                shutil.copy2(dst, bak)
                entry["backup"] = str(bak)
            dst.write_text(merged, encoding="utf-8")
        files_report[fname] = entry

    report["files"] = files_report
    return report


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Merge Hermes MEMORY.md and USER.md into Modesty.")
    ap.add_argument("--hermes-dir", type=Path, default=default_hermes_memories_dir())
    ap.add_argument("--modesty-dir", type=Path, default=default_modesty_dir())
    ap.add_argument("--apply", action="store_true", help="Write merged files (creates .bak backup first)")
    ap.add_argument("--dry-run", action="store_true", help="Report counts without writing (default)")
    args = ap.parse_args(argv)
    print(json.dumps(run_merge(args.hermes_dir, args.modesty_dir, apply=args.apply), indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
