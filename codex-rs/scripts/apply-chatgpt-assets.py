#!/usr/bin/env python3
"""Selectively install a measured ChatGPT kit. Preview unless --apply is given."""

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


SOURCE_SHA256 = "fce7d71480e81fac1e3012b5889db454e2d6571f583d5c19a141e1df22862792"
LEGACY_PLUGINS = {"computer-use", "latex", "plan", "visualize", "documents", "pdf", "presentations", "template-creator"}
NATIVE_APP = "Codex Computer Use.app"
TEAM = "2DC432GLL2"


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify_signature(app: Path, identifier: str) -> None:
    requirement = f'anchor apple generic and identifier "{identifier}" and certificate leaf[subject.OU] = "{TEAM}"'
    subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict", f"-R={requirement}", app], check=True)


def unpack(kit: Path, store: Path, name: str, sha: str) -> Path:
    root = store / name
    marker = root / ".archive-sha256"
    if root.exists() or root.is_symlink():
        if root.is_symlink() or not marker.is_file() or marker.read_text().strip() != sha:
            raise ValueError(f"not replacing existing source: {root}")
        return root
    archive = kit / f"{name}.zip"
    if digest(archive) != sha:
        raise ValueError(f"archive digest mismatch: {archive.name}")
    store.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=store) as tmp:
        subprocess.run(["/usr/bin/ditto", "-x", "-k", archive, tmp], check=True)
        extracted = Path(tmp) / name
        (extracted / marker.name).write_text(sha + "\n")
        extracted.rename(root)
    return root


def configure_tool_host(catalog: Path, store: Path, app: Path) -> None:
    root = catalog / "plugins/computer-use"
    verify_signature(root / NATIVE_APP, "com.openai.sky.CUAService")
    node = app / "Contents/Resources/cua_node/bin/node"
    server = {
        "command": str(node),
        "args": ["${CODEX_PLUGIN_ROOT}/chatgpt-node-repl.mjs", str(store / "tool-host")],
        "startup_timeout_sec": 45,
    }
    path = root / ".mcp.json"
    value = {"mcpServers": {"node_repl": server}}
    if path.exists():
        if json.loads(path.read_text()) != value:
            raise ValueError(f"not replacing another tool host: {path}")
    else:
        path.write_text(json.dumps(value, indent=2) + "\n")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("assets", nargs="*", metavar="ASSET")
    parser.add_argument("--kit", type=Path, default=Path(__file__).resolve().parent)
    parser.add_argument("--home", type=Path, default=os.environ.get("CODEX_HOME", "~/.codex"))
    parser.add_argument("--codex", default="codex", help="custom CLI executable")
    parser.add_argument("--app", type=Path, default=Path("/Applications/ChatGPT.app"))
    parser.add_argument("--apply", action="store_true")
    args = parser.parse_args()
    kit = args.kit.expanduser().resolve()
    if digest(kit / "source.json") != SOURCE_SHA256:
        parser.error("source.json does not identify the matching first-launch kit")
    source = json.loads((kit / "source.json").read_text())
    legacy = source["build"] == "30866"
    plugins = LEGACY_PLUGINS if legacy else set(source["plugins"])
    skills = {f"skill:{name}" for name in source["system_skills"]}
    selected = list(dict.fromkeys(args.assets))
    if unknown := set(selected) - (plugins | skills):
        parser.error(f"not an installable selection: {', '.join(sorted(unknown))}")
    if not selected:
        if args.apply:
            parser.error("select at least one asset")
        print("Selections:", " ".join(sorted(plugins | skills)))
        return
    home = args.home.expanduser().resolve()
    store = home / "imports" / f"chatgpt-{source['build']}"
    print(f"{'Apply' if args.apply else 'Preview'}: {', '.join(selected)} -> {home}", flush=True)
    if not args.apply:
        return
    if sys.platform != "darwin" or os.uname().machine != "arm64":
        parser.error("this kit is for Apple Silicon macOS")
    toml = home / "config.toml"
    cfg = tomllib.loads(toml.read_text()) if toml.exists() else {}
    env = os.environ | {"CODEX_HOME": str(home)}
    cli = shutil.which(args.codex)
    packages = [n for n in selected if n in plugins]
    if packages and not cli:
        parser.error("custom codex executable not found")

    configured = cfg.get("plugins", {})
    needed = []
    markets = cfg.get("marketplaces", {})
    for name in packages:
        package = source["plugins"][name]
        market = package["market"]
        if any(f"{name}@{m}" in configured for m in (market, package["original_market"])):
            print(f"Keeping existing {name} installation and enabled state.")
            continue
        if market in markets and markets[market].get("source") != str(store / market):
            parser.error(f"{market} is already registered to a different source")
        needed.append(name)

    hosted = not legacy and "computer-use" in needed
    other_cua = any(
        key.startswith("computer-use@") and value.get("enabled", True)
        for key, value in configured.items()
    )
    if hosted and ("node_repl" in cfg.get("mcp_servers", {}) or other_cua):
        parser.error("existing Computer Use or node_repl registration, use a separate --home")

    # An existing legacy skill-only installation can still need its REPL. Respect
    # disabled plugins and never replace a server, including a disabled one.
    computer_use = source["plugins"]["computer-use"]
    new_repl = (
        legacy and "computer-use" in selected
        and "node_repl" not in cfg.get("mcp_servers", {})
        and all(configured.get(f"computer-use@{computer_use[k]}", {}).get("enabled", True)
                for k in ("market", "original_market"))
    )
    app = args.app.expanduser().resolve()
    helper = home / "computer-use" / NATIVE_APP
    if new_repl or hosted:
        verify_signature(app, "com.openai.codex")
        for member, sha in source["app"]["sha256"].items():
            if digest(app / member) != sha:
                parser.error("ChatGPT.app does not match the runtime that produced this kit")
        if new_repl and (helper.exists() or helper.is_symlink()):
            verify_signature(helper, "com.openai.sky.CUAService")
            relative = Path("Contents/MacOS/SkyComputerUseService")
            shipped = app / "Contents/Resources/cua_node/lib/node_modules/@oai/sky" / NATIVE_APP
            if helper.is_symlink() or digest(helper / relative) != digest(shipped / relative):
                parser.error(f"not replacing another native runtime: {helper}")
    home.mkdir(parents=True, exist_ok=True)

    def codex(*argv: str | Path) -> None:
        subprocess.run([cli, *argv], cwd=home, env=env, check=True)

    if needed:
        subprocess.run([cli, "plugin", "list", "--json"], cwd=home, env=env, stdout=subprocess.DEVNULL, check=True)
    for market in sorted({source["plugins"][n]["market"] for n in needed}):
        catalog = unpack(kit, store, market, source["archives"][market])
        if hosted and market == computer_use["market"]:
            configure_tool_host(catalog, store, app)
        if market not in markets:
            codex("plugin", "marketplace", "add", catalog)
    if new_repl:
        if not helper.exists():
            native = unpack(kit, store, "native", source["archives"]["native"])
            helper.parent.mkdir(parents=True, exist_ok=True)
            with tempfile.TemporaryDirectory(dir=helper.parent) as tmp:
                staged = Path(tmp) / NATIVE_APP
                subprocess.run(["/usr/bin/ditto", native / NATIVE_APP, staged], check=True)
                verify_signature(staged, "com.openai.sky.CUAService")
                staged.rename(helper)
        resources = app / "Contents/Resources"
        runtime = resources / "cua_node"
        modules = runtime / "lib/node_modules"
        # Use only the shipped Sky service. Browser has a separate host and policy.
        repl_env = {
            "CODEX_HOME": home,
            "CODEX_CLI_PATH": resources / "codex-cli/CodexCLI.app/Contents/MacOS/codex",
            "NODE_REPL_NODE_PATH": runtime / "bin/node",
            "NODE_REPL_NODE_MODULE_DIRS": modules,
            "NODE_REPL_TRUSTED_CODE_PATHS": modules,
            "NODE_REPL_TRUSTED_SERVICES": '{"sky":"@oai/sky/service"}',
            "SKY_CUA_SERVICE_PATH": helper,
        }
        flags = [arg for k, v in repl_env.items() for arg in ("--env", f"{k}={v}")]
        codex("mcp", "add", "node_repl", *flags, "--", runtime / "bin/node_repl")
    for name in needed:
        codex("plugin", "add", f"{name}@{source['plugins'][name]['market']}")
    for selection in selected:
        if selection in skills:
            name = selection.removeprefix("skill:")
            target = home / "skills" / name
            if target.exists() or target.is_symlink() or (target.parent / ".system" / name).exists():
                print(f"Keeping existing skill: {name}")
                continue
            root = unpack(kit, store, "system-skills", source["archives"]["system-skills"])
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copytree(root / name, target)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        sys.exit(str(exc))
