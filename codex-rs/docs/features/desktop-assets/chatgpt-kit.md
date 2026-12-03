# ChatGPT 30866 First-Launch Kit

Run these commands **from this kit directory**, on Apple Silicon macOS with Python 3.11+ and the custom Codex CLI on `PATH`. Use the matching **ChatGPT 26.1120.50957 (30866)** for Computer Use. The installer reads but never opens the app. It does not sign in, copy account settings, replace a desktop-owned package, change macOS permissions or silently install into a different home.

```bash
shasum -a 256 -c SHA256SUMS
python3 apply-chatgpt-assets.py
python3 apply-chatgpt-assets.py --home "$HOME/.codex-chatgpt-tools" computer-use plan skill:openai-docs
python3 apply-chatgpt-assets.py --apply --home "$HOME/.codex-chatgpt-tools" computer-use plan skill:openai-docs
CODEX_HOME="$HOME/.codex-chatgpt-tools" codex plugin list --json
```

Without `--home`, the destination is `$CODEX_HOME`, or `~/.codex` if unset. Only `--apply` writes. Use `--codex /absolute/path/to/codex` to select a rebuilt executable and `--app /absolute/path/to/ChatGPT.app` for a nonstandard installation. The installer checks the kit identity and selected archive digests. Local marketplace registrations need their stable `imports/chatgpt-30866/` directories, so keep them after installation. Restart the CLI to discover changes. A new CLI home needs its own provider/login for a real model session.

|Contents|What to use|
|---|---|
|`chatgpt-assets.zip`, `chatgpt-primary.zip`|The guest's staged bundled and primary-runtime marketplaces under distinct local aliases. `source.json` records original names and versions. The installer only offers packages that need neither unsupported declarations nor a desktop-only MCP connection. An enabled existing desktop or kit installation is kept, as is a disabled one. If the desktop cache suppressed a skill, use the separate profile above to install its full staged copy.|
|`system-skills.zip`|Select `skill:create-statusline`, `skill:imagegen`, `skill:openai-docs` or `skill:review-agent`. Existing user/system versions win. No `.system` marker or existing skill is replaced.|
|`native.zip`|The canonical signed `Codex Computer Use.app` from the first launch. When the selected Computer Use plugin needs a missing `node_repl` registration, the installer verifies the installed ChatGPT build, installs the missing helper in the selected home and registers the app's actual NodeREPL, Node modules, Sky service and CLI sandbox helper. It does not replace a different native runtime or an existing `node_repl` registration. No live pipe or browser registration is copied.|
|`remote-reference.zip`|Eight connector-dependent package directories, for inspection only. No account receipts, caches or connector access. The separate shipped-catalog export also includes the unstaged Deep Research source.|
|`evidence/`, `source.json`, `SHA256SUMS`, notices|Guest measurements, build identity, returned tool results and integrity checks. No authentication, private baseline, session content, permissions database, raw native logs or screenshots.|

**What works:** the custom CLI installs the full Computer Use skill and invokes the real `mcp__node_repl__js`. To check the REPL without touching any app, ask it to execute `nodeRepl.write(String(6 * 7))`; expect `42`. That checks JavaScript, not Computer Use. To check the native boundary in a disposable guest, the skill's actual read is:

```javascript
globalThis.sky = (await import("@oai/sky")).sky;
nodeRepl.write(JSON.stringify((await sky.list_apps()).filter(app => app.id === "com.apple.finder").map(app => ({ id: app.id, running: app.isRunning }))));
```

For a deterministic check in a disposable guest, run `python3 verify-chatgpt-computer-use.py --home "$HOME/.codex-chatgpt-tools" --codex /absolute/path/to/custom/codex`. It uses a loopback Responses fixture, checks the returned tool data and exits nonzero unless the original custom session received the running Finder entry.

**What did not work:** the custom process did not receive a running Finder entry. The service rejected the sender even with the matching sandbox sidecar and real turn metadata. A tool list, arithmetic, the model's last sentence or an exit-zero `codex exec` is not a native receipt. Do not use the earlier build 4753 signed-agent launcher as a compatibility test for this build. For document plugins the external primary dependency runtime is not in this kit. For LaTeX, point `CODEX_TECTONIC_PATH` at a working Tectonic executable or use an installed TeX distribution; the app's compiler scripts are not the executable.
