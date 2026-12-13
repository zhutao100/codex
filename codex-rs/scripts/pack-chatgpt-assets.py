#!/usr/bin/env python3
"""Build the ChatGPT 40556 local marketplaces without opening the app."""

import argparse
import hashlib
import json
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
from zipfile import ZIP_DEFLATED, ZipFile


SCRIPTS = Path(__file__).resolve().parent
RECIPE = SCRIPTS.parent / "docs/features/desktop-assets/kit-40556.md"
BUILD = "40556"
PRIMARY = "26.1210.11222"
CURATED = "31d70cc1dabdeb08f4e12e9b2209de4d262e7f96"
NATIVE = "Codex Computer Use.app"
SIGNER = 'anchor apple generic and certificate leaf[subject.OU] = "2DC432GLL2"'
CATALOG = ".agents/plugins/marketplace.json"


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify(path: Path, identifier: str) -> None:
    requirement = f'{SIGNER} and identifier "{identifier}"'
    subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict", f"-R={requirement}", path], check=True)


def add_tree(archive: ZipFile, root: Path, prefix: str) -> None:
    if not root.is_dir() or root.is_symlink():
        raise ValueError(f"expected a package directory: {root}")
    for path in sorted(root.rglob("*")):
        if path.name == ".DS_Store" or "__pycache__" in path.parts:
            continue
        if path.is_symlink() or not (path.is_file() or path.is_dir()):
            raise ValueError(f"unexpected link or special file: {path}")
        if path.is_file():
            archive.write(path, f"{prefix}/{path.relative_to(root)}")


def build(kit: Path, app: Path, poc: Path, first_launch: bool) -> None:
    verify(app, "com.openai.codex")
    contents = app / "Contents"
    res = contents / "Resources"
    info = plistlib.loads((contents / "Info.plist").read_bytes())
    if info["CFBundleVersion"] != BUILD:
        raise ValueError(f"expected ChatGPT build {BUILD}")
    members = [
        contents / "MacOS/ChatGPT",
        res / "app.asar",
        res / "codex-cli/CodexCLI.app/Contents/MacOS/codex",
        res / "cua_node/bin/node",
        res / "cua_node/bin/node_repl",
        res / "plugins/openai-bundled" / CATALOG,
    ]
    bundled = res / "plugins/openai-bundled"
    native = res / "cua_node/lib/node_modules/@oai/sky" / NATIVE
    verify(native, "com.openai.sky.CUAService")
    members.append(native / "Contents/MacOS/SkyComputerUseService")
    adapter = poc / "scripts/chatgpt-node-repl.mjs"
    source = {
        "build": BUILD,
        "app": {
            "version": info["CFBundleShortVersionString"],
            "sha256": {str(p.relative_to(app)): digest(p) for p in members},
        },
        "adapter_sha256": digest(adapter),
        "plugins": {},
    }
    packages = {bundled: ["deep-research", "latex", "plan", "visualize"]}
    skills = [res / "skills/skills/.curated/hatch-pet"]
    if first_launch:
        if not subprocess.check_output(["/usr/sbin/sysctl", "-n", "hw.model"], text=True).startswith("VirtualMac"):
            raise ValueError("--first-launch requires a disposable macOS guest")
        profile = Path.home() / ".codex"
        curated = profile / ".tmp/plugins"
        primary = Path.home() / ".cache/codex-runtimes/codex-primary-runtime"
        if json.loads((primary / "runtime.json").read_text())["bundleVersion"] != PRIMARY:
            raise ValueError(f"expected primary runtime {PRIMARY}")
        revision = subprocess.check_output(["git", "-C", curated, "rev-parse", "HEAD"], text=True).strip()
        if revision != CURATED or subprocess.check_output(
            ["git", "-C", curated, "status", "--porcelain", "--ignored"]
        ):
            raise ValueError(f"expected clean curated checkout {CURATED}")
        packages[primary / "plugins/openai-primary-runtime"] = [
            "documents",
            "pdf",
            "presentations",
            "template-creator",
        ]
        packages[curated] = [
            "build-macos-apps",
            "build-web-apps",
            "build-web-data-visualization",
            "plugin-eval",
            "product-design",
            "remotion",
            "zotero",
        ]
        skills.extend(
            profile / "skills/.system" / name
            for name in ("create-statusline", "imagegen", "openai-docs", "review-agent")
        )
        tectonic = primary / "dependencies/native/tectonic/tectonic"
        verify(tectonic, "tectonic-85dd05953467e990")
        source.update(primary=PRIMARY, curated=CURATED, tectonic_sha256=digest(tectonic))

    for market, roots in [
        (f"chatgpt-tools-{BUILD}", packages),
        (f"chatgpt-cua-{BUILD}", {bundled: ["computer-use"]}),
    ]:
        entries = []
        with ZipFile(kit / f"{market}.zip", "w", ZIP_DEFLATED) as archive:
            for root, names in roots.items():
                catalog = json.loads((root / CATALOG).read_text())
                indexed = {entry["name"]: entry for entry in catalog["plugins"]}
                for name in names:
                    entry = indexed[name]
                    if entry["source"] != {"source": "local", "path": f"./plugins/{name}"}:
                        raise ValueError(f"unexpected package source for {name}")
                    package = root / "plugins" / name
                    manifest = json.loads((package / ".codex-plugin/plugin.json").read_text())
                    if manifest["name"] != name or any(
                        k in manifest for k in ("hooks", "apps", "commands", "mcpServers")
                    ):
                        raise ValueError(f"unexpected plugin declaration for {name}")
                    entries.append(entry)
                    source["plugins"][name] = dict(
                        market=market, original_market=catalog["name"], version=manifest["version"]
                    )
                    prefix = f"{market}/plugins/{name}"
                    add_tree(archive, package, prefix)
                    if name == "computer-use":
                        add_tree(archive, native, f"{prefix}/{NATIVE}")
                        archive.write(adapter, f"{prefix}/{adapter.name}")
                    if first_launch and name == "latex":
                        archive.write(tectonic, f"{prefix}/bin/tectonic")
            archive.writestr(
                f"{market}/{CATALOG}", json.dumps({"name": market, "plugins": entries}, indent=2) + "\n"
            )
    with ZipFile(kit / "system-skills.zip", "w", ZIP_DEFLATED) as archive:
        for skill in skills:
            add_tree(archive, skill, f"system-skills/{skill.name}")
    source["system_skills"] = sorted(skill.name for skill in skills)
    source["archives"] = {path.stem: digest(path) for path in kit.glob("*.zip")}
    identity = kit / "source.json"
    identity.write_text(json.dumps(source, indent=2, sort_keys=True) + "\n")
    # Pin this particular export in its installer, including the optional guest assets.
    installer = SCRIPTS / "apply-chatgpt-assets.py"
    code, count = re.subn(
        r'(?m)^SOURCE_SHA256 = "[a-f0-9]{64}"$', f'SOURCE_SHA256 = "{digest(identity)}"', installer.read_text()
    )
    if count != 1:
        raise ValueError("missing installer digest pin")
    (kit / installer.name).write_text(code)
    shutil.copyfile(SCRIPTS / "verify-chatgpt-computer-use.py", kit / "verify-chatgpt-computer-use.py")
    shutil.copyfile(res / "THIRD_PARTY_NOTICES.txt", kit / "THIRD_PARTY_NOTICES.txt")
    shutil.copyfile(RECIPE, kit / "README.md")
    sums = "".join(f"{digest(p)}  {p.name}\n" for p in sorted(kit.iterdir()) if p.name != ".DS_Store")
    (kit / "SHA256SUMS").write_text(sums)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", type=Path, default=Path("/Applications/ChatGPT.app"))
    parser.add_argument("--poc", type=Path, default=Path.home() / "workspace/plugins/computer-use")
    parser.add_argument("--output-dir", type=Path, default=Path.home() / "Downloads/Codex")
    parser.add_argument(
        "--first-launch",
        action="store_true",
        help="add the pinned guest runtime, curated packages and system skills",
    )
    args = parser.parse_args()
    output = args.output_dir.expanduser().resolve()
    target = output / f"chatgpt-assets-{BUILD}"
    if target.exists() or target.is_symlink():
        parser.error(f"not replacing existing kit: {target}")
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        kit = Path(tmp) / target.name
        kit.mkdir()
        build(kit, args.app.expanduser().resolve(), args.poc.expanduser().resolve(), args.first_launch)
        kit.rename(target)
    print(target)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
