#!/usr/bin/env python3
"""Check a Finder read in the original custom CLI turn in a disposable macOS guest."""

import argparse
from http.server import BaseHTTPRequestHandler
import json
import os
from pathlib import Path
import shutil
from socketserver import ThreadingTCPServer
import subprocess
import sys
import tempfile
import threading


TOOL = "mcp__node_repl__js"
BOOTSTRAP = 'globalThis.sky = (await import("@oai/sky")).sky; nodeRepl.write(String(6*7))'
READ = ('nodeRepl.write(JSON.stringify((await sky.list_apps()).filter(a => a.id === "com.apple.finder")'
        '.map(a => ({id:a.id, running:a.isRunning}))));')


def text_output(body: dict, call: str) -> str | None:
    for item in body["input"]:
        if item.get("type") == "function_call_output" and item.get("call_id") == call:
            content = item["output"]
            if isinstance(content, str):
                try:
                    content = json.loads(content)
                except json.JSONDecodeError:
                    return content
            if isinstance(content, list):
                return next((c["text"] for c in content if c.get("type") == "text"), None)
    return None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--home", type=Path, required=True, help="guest profile set up with the kit")
    parser.add_argument("--codex", default="codex", help="custom CLI executable")
    args = parser.parse_args()
    if sys.platform != "darwin" or not subprocess.check_output(
        ["/usr/sbin/sysctl", "-n", "hw.model"], text=True
    ).strip().startswith("VirtualMac"):
        parser.error("run the native fixture in a disposable macOS guest")
    cli = shutil.which(args.codex)
    home = args.home.expanduser().resolve()
    if not cli or not (home / "config.toml").is_file():
        parser.error("a custom CLI and an existing configured guest home are required")
    env = os.environ | {"CODEX_HOME": str(home)}
    receipt = {"cli": subprocess.check_output([cli, "--version"], env=env, text=True).strip(),
               "requests": 0, "skill_injected": False, "tool_discovered": False,
               "arithmetic": False, "running_finder": False}

    class Responses(BaseHTTPRequestHandler):
        def log_message(self, *_args: object) -> None:
            pass

        def do_POST(self) -> None:
            if self.path != "/v1/responses":
                self.send_error(404)
                return
            req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            receipt["requests"] += 1
            i = receipt["requests"]
            if i == 1:
                receipt["skill_injected"] = "<name>computer-use:computer-use</name>" in json.dumps(req["input"])
                receipt["tool_discovered"] = any(t.get("name") == TOOL for t in req["tools"])
            if i == 2:
                receipt["arithmetic"] = text_output(req, "calc") == "42"
            if i == 3:
                reply = text_output(req, "native")
                try:
                    receipt["running_finder"] = json.loads(reply or "null") == [{"id":"com.apple.finder","running":True}]
                except ValueError:
                    receipt["native_error"] = (reply or "")[:240]
            if (i == 1 and receipt["tool_discovered"]) or (i == 2 and receipt["arithmetic"]):
                # Bootstrapping before the read also checks kernel persistence across host RPCs.
                call, code = ("calc", BOOTSTRAP) if i == 1 else ("native", READ)
                item = {"type": "function_call", "id": f"fc_{call}", "call_id": call, "name": TOOL,
                        "arguments": json.dumps({"code": code, "title": "Check guest Computer Use"})}
            else:
                item = {"type": "message", "id": "msg", "role": "assistant",
                        "content": [{"type": "output_text", "text": "Fixture complete."}]}
            events = [{"type": "response.created", "response": {"id": f"resp_{i}"}},
                      {"type": "response.output_item.done", "item": item},
                      {"type": "response.completed", "response": {"id": f"resp_{i}", "output": [],
                       "usage": {"input_tokens": 50, "output_tokens": 10, "total_tokens": 60}}}]
            data = "".join(f"data: {json.dumps(e)}\n\n" for e in events).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    # HTTPServer resolves its own hostname on bind, which can park a macOS guest
    # in mDNS before a single loopback request. Only the numeric port is needed.
    with ThreadingTCPServer(("127.0.0.1", 0), Responses) as server, tempfile.TemporaryDirectory() as cwd:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            proc = subprocess.run([
                cli, "-c", 'model_provider="cua_fixture"', "-c", 'model_providers.cua_fixture.name="Fixture"',
                "-c", f'model_providers.cua_fixture.base_url="http://127.0.0.1:{server.server_address[1]}/v1"',
                "-c", 'model_providers.cua_fixture.wire_api="responses"', "-c", "model_providers.cua_fixture.requires_openai_auth=false",
                "-c", "features.auto_post_turn_completion_review=false", "exec", "--skip-git-repo-check", "--json",
                "Use $computer-use:computer-use to check for Finder in this guest.",
            ], cwd=cwd, env=env, capture_output=True, text=True, timeout=120)
            receipt["exit"] = proc.returncode
            receipt["threads"] = sum(json.loads(line).get("type") == "thread.started" for line in proc.stdout.splitlines() if line)
        except subprocess.TimeoutExpired:
            receipt["timeout"] = True
        finally:
            server.shutdown()
    print(json.dumps(receipt, indent=2))
    return 0 if (
        receipt["skill_injected"] and receipt["running_finder"] and receipt["requests"] == 3
        and receipt.get("exit") == 0 and receipt.get("threads") == 1
    ) else 1


if __name__ == "__main__":
    sys.exit(main())
