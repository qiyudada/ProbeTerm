#!/usr/bin/env python3
"""Write the Tauri updater manifest beside the release installers."""

from __future__ import annotations

import argparse
import json
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import quote


def one(paths: list[Path], label: str) -> Path:
    if len(paths) != 1:
        raise SystemExit(f"expected exactly one {label}, found {len(paths)}: {paths}")
    return paths[0]


def signature(path: Path) -> str:
    sig = path.with_name(path.name + ".sig")
    if not sig.is_file() or not sig.read_text(encoding="utf-8").strip():
        raise SystemExit(f"missing updater signature for {path.name}")
    return sig.read_text(encoding="utf-8").strip()


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("assets", type=Path)
    parser.add_argument("tag")
    parser.add_argument("notes", type=Path)
    parser.add_argument("repository")
    args = parser.parse_args()

    version = args.tag[1:] if args.tag.startswith(("v", "V")) else args.tag
    appimage = one(sorted(args.assets.glob("*.AppImage")), "Linux AppImage")
    deb = one(sorted(args.assets.glob("*.deb")), "Linux Debian package")
    installer = one(sorted(args.assets.glob("*-setup.exe")), "Windows NSIS installer")
    base = f"https://github.com/{args.repository}/releases/download/{quote(args.tag)}"
    manifest = {
        "version": version,
        "notes": args.notes.read_text(encoding="utf-8"),
        "pub_date": datetime.now(timezone.utc).replace(microsecond=0).isoformat().replace("+00:00", "Z"),
        "platforms": {
            "linux-x86_64-appimage": {
                "signature": signature(appimage),
                "url": f"{base}/{quote(appimage.name)}",
            },
            "linux-x86_64-deb": {
                "signature": signature(deb),
                "url": f"{base}/{quote(deb.name)}",
            },
            "windows-x86_64": {
                "signature": signature(installer),
                "url": f"{base}/{quote(installer.name)}",
            },
        },
    }
    (args.assets / "latest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )


if __name__ == "__main__":
    main()
