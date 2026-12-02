#!/usr/bin/env python3
"""Export the signed macOS app's bundled plugin catalog without starting it."""

import argparse
import hashlib
import json
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile


APP_REQUIREMENT = 'anchor apple generic and identifier "com.openai.codex" and certificate leaf[subject.OU] = "2DC432GLL2"'
RECIPE = Path(__file__).resolve().parents[1] / "docs/features/desktop-assets/shipped-catalog.md"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", type=Path, default=Path("/Applications/Codex.app"))
    parser.add_argument("--output-dir", type=Path, default=Path.home() / "Downloads/Codex")
    args = parser.parse_args()

    app = args.app.expanduser().resolve()
    subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict", f"-R={APP_REQUIREMENT}", app], check=True)
    contents = app / "Contents"
    with (contents / "Info.plist").open("rb") as file:
        info = plistlib.load(file)
    catalog = contents / "Resources/plugins/openai-bundled"
    if not (catalog / ".agents/plugins/marketplace.json").is_file():
        parser.error("no shipped openai-bundled marketplace in this app")
    build = info["CFBundleVersion"]
    if not all(part.isascii() and part.isdigit() for part in build.split(".")):
        parser.error(f"unexpected app build: {build!r}")
    output = args.output_dir.expanduser().resolve()
    destination = output / f"desktop-shipped-{build}"
    if destination.exists() or destination.is_symlink():
        parser.error(f"not replacing existing export: {destination}")

    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        kit = Path(tmp) / destination.name
        kit.mkdir()
        subprocess.run(["/usr/bin/ditto", "-c", "-k", "--sequesterRsrc", "--keepParent", catalog, kit / "openai-bundled.zip"], check=True)
        shutil.copyfile(contents / "Resources/THIRD_PARTY_NOTICES.txt", kit / "THIRD_PARTY_NOTICES.txt")
        shutil.copyfile(RECIPE, kit / "README.md")
        source = {key: info[key] for key in ("CFBundleIdentifier", "CFBundleShortVersionString", "CFBundleVersion")}
        (kit / "source.json").write_text(json.dumps(source, indent=2) + "\n")
        files = sorted(kit.iterdir())
        with (kit / "SHA256SUMS").open("w") as sums:
            for path in files:
                with path.open("rb") as file:
                    print(f"{hashlib.file_digest(file, 'sha256').hexdigest()}  {path.name}", file=sums)
        kit.rename(destination)
    print(destination)


if __name__ == "__main__":
    try:
        main()
    except (OSError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
