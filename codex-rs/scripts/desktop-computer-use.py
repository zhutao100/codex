#!/usr/bin/env python3
"""Use the installed desktop CLI as an interactive session or a task-level MCP agent."""

import argparse
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tomllib


SIGNED_CLI = "/Applications/Codex.app/Contents/Resources/codex"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--preview", action="store_true", help="print the command without starting either CLI")
    parser.add_argument("--codex", default="codex", help="custom CLI executable for task mode")
    parser.add_argument("--desktop-home", type=Path, default=Path(os.environ.get("CODEX_HOME", "~/.codex")),
                        help="configured home for the signed session; defaults to the current Codex home")
    parser.add_argument("mode", choices=("task", "terminal"),
                        help="task: custom CLI with a signed agent tool; terminal: signed CLI with its own approval UI")
    parser.add_argument("args", nargs=argparse.REMAINDER, help="arguments for the selected CLI, after --")
    args = parser.parse_args()
    home = args.desktop_home.expanduser().resolve()
    tail = args.args[1:] if args.args[:1] == ["--"] else args.args
    env = os.environ.copy()
    if args.mode == "terminal":
        env["CODEX_HOME"] = str(home)
        command = [SIGNED_CLI, *tail]
    else:
        # These overrides belong only to the outer process. The signed agent opens its own session.
        overrides = [
            f"mcp_servers.desktop_codex.command={json.dumps(SIGNED_CLI)}",
            'mcp_servers.desktop_codex.args=["mcp-server"]',
            f"mcp_servers.desktop_codex.env={{CODEX_HOME={json.dumps(str(home), ensure_ascii=False)}}}",
            "mcp_servers.desktop_codex.tool_timeout_sec=300",
            "plugins.computer-use@openai-bundled.enabled=false",
            "plugins.computer-use@desktop-assets.enabled=false",
        ]
        command = [args.codex, *(arg for setting in overrides for arg in ("-c", setting)), *tail]
    if args.preview:
        prefix = f"CODEX_HOME={shlex.quote(str(home))} " if args.mode == "terminal" else ""
        print(prefix + shlex.join(command))
        return
    if sys.platform != "darwin" or not os.access(SIGNED_CLI, os.X_OK):
        parser.error(f"installed macOS desktop CLI not found: {SIGNED_CLI}")
    if not home.is_dir():
        parser.error(f"desktop home does not exist: {home}")
    if args.mode == "task":
        config = home / "config.toml"
        if config.exists():
            with config.open("rb") as file:
                if "desktop_codex" in tomllib.load(file).get("mcp_servers", {}):
                    parser.error("desktop_codex is already registered in the signed agent's home; choose a separate --desktop-home")
        check = subprocess.run([SIGNED_CLI, "mcp-server", "--help"], env=env | {"CODEX_HOME": str(home)},
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if check.returncode:
            parser.error("this desktop CLI does not provide mcp-server; use terminal mode")
    try:
        os.execvpe(command[0], command, env)
    except OSError as exc:
        parser.exit(1, f"{exc}\n")


if __name__ == "__main__":
    main()
