#!/usr/bin/env python3
"""Install selected assets from the matching macOS desktop research kit."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib


ARCHIVE_SHA = "ea25732dbf691061528be880c358dfd589fe7f25ae6a9ae5384870166bdcaad9"
DESKTOP = "desktop-assets"
PRIMARY = "desktop-primary-assets"
MARKETS = {
    **dict.fromkeys(("latex", "computer-use", "record-and-replay", "browser", "chrome"), DESKTOP),
    **dict.fromkeys(("documents", "pdf", "presentations", "spreadsheets", "template-creator"), PRIMARY),
    **dict.fromkeys(("build-macos-apps", "build-web-apps", "build-web-data-visualization", "product-design", "zotero"), "desktop-curated-local"),
}
SKILLS = {"skill:imagegen", "skill:openai-docs", "skill:plugin-creator"}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("assets", nargs="*", metavar="ASSET")
    parser.add_argument("--apply", action="store_true", help="perform the displayed installation; default is read-only")
    parser.add_argument("--home", type=Path, default=os.environ.get("CODEX_HOME", "~/.codex"))
    parser.add_argument("--seed-default-helper", action="store_true",
                        help="place only the signed native helper under ~/.codex, even with a different --home")
    parser.add_argument("--archive", type=Path, default=Path(__file__).with_name("assets.zip"))
    parser.add_argument("--codex", default="codex", help="custom CLI binary")
    args = parser.parse_args()
    names = list(dict.fromkeys(args.assets))
    unknown = set(names) - MARKETS.keys() - SKILLS
    if unknown:
        parser.error(f"not installable by this kit: {', '.join(sorted(unknown))}")
    native = bool({"computer-use", "record-and-replay"}.intersection(names))
    if args.seed_default_helper and not native:
        parser.error("--seed-default-helper requires computer-use or record-and-replay")
    if not names:
        if args.apply:
            parser.error("select at least one asset")
        print("Available selections:", " ".join(sorted(MARKETS.keys() | SKILLS)))
        print("See README.md for runtime requirements and reference-only packages.")
        return

    home = args.home.expanduser().resolve()
    store = home / "imports" / f"desktop-{ARCHIVE_SHA[:12]}"
    plugin_names = [name for name in names if name in MARKETS]
    markets = sorted({MARKETS[name] for name in plugin_names})
    default_home = (Path.home() / ".codex").resolve()
    helper_home = default_home if args.seed_default_helper else home
    canonical = helper_home / "computer-use" / "Codex Computer Use.app"
    print(f"Asset source: {store}\nTarget home: {home}\nSelections: {', '.join(names)}")
    if native:
        print(f"Signed helper (only if missing): {canonical}")
        if helper_home != default_home:
            print("Build 1.0.857 looks for its runtime under ~/.codex/computer-use. To seed it there explicitly, add --seed-default-helper.")
    if not args.apply:
        print("Preview only. No files written or programs launched.")
        return
    if sys.platform != "darwin" or os.uname().machine != "arm64":
        parser.error("this kit is for Apple Silicon macOS")
    with args.archive.open("rb") as archive:
        if hashlib.file_digest(archive, "sha256").hexdigest() != ARCHIVE_SHA:
            parser.error("assets.zip does not match this installer")
    config_path = home / "config.toml"
    config = tomllib.loads(config_path.read_text()) if config_path.exists() else {}
    configured = config.get("marketplaces", {})
    for market in markets:
        if market in configured and configured[market].get("source") != str(store / "markets" / market):
            parser.error(f"marketplace {market} already belongs to a different source")
    marker = store / ".archive-sha256"
    if store.is_symlink() or (store.exists() and not (marker.is_file() and marker.read_text().strip() == ARCHIVE_SHA)):
        parser.error(f"source directory is already in use: {store}")

    home.mkdir(parents=True, exist_ok=True)
    env = os.environ | {"CODEX_HOME": str(home)}
    installed = {}
    cli = shutil.which(args.codex)
    if plugin_names:
        if not cli:
            parser.error("custom codex CLI not found; supply --codex")
        cli = str(Path(cli).resolve())
        # Exercise the real config parser before copying assets or editing any settings.
        listing = subprocess.check_output([cli, "plugin", "list", "--json"], env=env, cwd=home)
        installed = {entry["id"]: entry for entry in json.loads(listing)}
        for name in plugin_names:
            key = f"{name}@{MARKETS[name]}"
            cache = home / "plugins/cache" / MARKETS[name] / name / "local"
            if key in installed and installed[key].get("error"):
                parser.error(f"existing installation needs attention: {key}")
            if key not in installed and (cache.exists() or cache.is_symlink()):
                parser.error(f"refusing to replace an unregistered cache: {cache}")

    if not store.exists():
        store.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=store.parent) as tmp:
            subprocess.run(["/usr/bin/ditto", "-x", "-k", args.archive, tmp], check=True)
            extracted = Path(tmp) / "assets"
            (extracted / marker.name).write_text(ARCHIVE_SHA + "\n")
            extracted.rename(store)
    if native and not canonical.exists() and not canonical.is_symlink():
        source = store / "markets" / DESKTOP / "plugins/computer-use" / canonical.name
        canonical.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=canonical.parent) as tmp:
            staged = Path(tmp) / canonical.name
            subprocess.run(["/usr/bin/ditto", source, staged], check=True)
            subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict", staged], check=True)
            staged.rename(canonical)
    for market in markets:
        if market not in configured:
            subprocess.run([cli, "plugin", "marketplace", "add", store / "markets" / market], env=env, cwd=home, check=True)
    for name in names:
        if name in MARKETS:
            key = f"{name}@{MARKETS[name]}"
            if key in installed:
                print(f"Keeping existing installation and enabled state: {key}")
            else:
                subprocess.run([cli, "plugin", "add", key], env=env, cwd=home, check=True)
        else:
            skill = name.removeprefix("skill:")
            target = home / "skills" / skill
            if target.exists() or target.is_symlink() or (target.parent / ".system" / skill).exists():
                print(f"Keeping existing skill: {skill}")
                continue
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copytree(store / "skills" / skill, target)
            print(f"Installed user skill: {skill}")


if __name__ == "__main__":
    try:
        main()
    except (OSError, subprocess.CalledProcessError, tomllib.TOMLDecodeError) as error:
        sys.exit(str(error))
