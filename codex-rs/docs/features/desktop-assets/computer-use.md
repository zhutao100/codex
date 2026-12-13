# Run Desktop Computer Use From a Custom CLI Session

For ChatGPT.app's NodeREPL-based plugin, see [40556 with a signed tool host](chatgpt-40556.md#computer-use-qualification) or [30866 without it](chatgpt-30866.md#direct-qualification). The handoff below is for Codex.app build 4753 only.

**The direct custom CLI call did not return application state.** On desktop build `4753` with `computer-use` `1.0.857`, the custom process discovered ten MCP tools, but its explicit `get_app_state` request returned `-10000: Sender process is not authenticated`. The TextEdit result documented below came from a task owned by the app's signed CLI `0.142.5`, not a direct call by the custom CLI. The [shipped catalog](shipped-catalog.md) and first-launch `legacy-mcp` package contain the same native files; exporting or reinstalling them does not change this result.

## Set Up Once

Build the custom CLI with `cargo-local build --quiet -p codex-cli --bin codex` from the Rust workspace. To try that build without replacing an installed executable, put `$(cargo-local --print-target-dir)/debug` first on the terminal’s `PATH`. The version printed by an unstamped development build is `0.0.0`.

**Without launching Codex.app:** run the following from the Downloads kit. The [installer](../../../scripts/apply-desktop-assets.py) previews by default. With `--apply`, it installs the plugin in the chosen home; `--seed-default-helper` explicitly places **only** the missing signed runtime in the user’s normal `~/.codex/computer-use/`. It does not merge the default profile’s config or replace an existing helper.

```bash
python3 apply-desktop-assets.py --home ~/.codex-desktop-tools --seed-default-helper computer-use
python3 apply-desktop-assets.py --apply --home ~/.codex-desktop-tools --seed-default-helper computer-use
python3 desktop-computer-use.py --desktop-home ~/.codex-desktop-tools task -- \
  'Ask desktop_codex to use Computer Use to tell me whether TextEdit is running.'
```

The signed `1.0.857` client looked for `~/.codex/computer-use/Codex Computer Use.app` independently of the selected profile. A helper under the isolated home alone did not work, even when explicitly passing `CODEX_HOME` to the native client or opening that isolated helper first. If no writes to the normal home are acceptable and the helper is absent, this official build has no verified isolated-only setup. A separate CLI profile also needs its own model/provider or login for a live agent task.

**After desktop first launch:** the normal helper and local marketplace already exist, but Computer Use is **not** activated by default. Install it using the bundled CLI (no download when the source is already staged):

```bash
desktop_cli=/Applications/Codex.app/Contents/Resources/codex
"$desktop_cli" plugin add computer-use@openai-bundled
codex plugin list --json
```

Expect `enabled: true`, `error: null` and an installed path ending in `openai-bundled/computer-use/1.0.857` (the kit ID uses `desktop-assets/computer-use/local`). `codex` on `PATH` must be the rebuilt CLI if it reads this shared home: the signed native workflow can also consult a CLI from the environment for configuration. In the guest, replacing the old `PATH` binary with the rebuilt one changed `get_app_state` from a `last_updated` parse error to a real per-app approval. Keep the signed service and client from the same Computer Use package.

## Choose the Session

Run the [launcher](../../../scripts/desktop-computer-use.py) from the kit or repository. It does not install anything or write config. The selected CLI still performs its normal session writes. `--preview` prints the command without executing it.

```bash
# The custom CLI remains the outer agent. It gets task tools, not raw click/type calls.
python3 desktop-computer-use.py --preview task
python3 desktop-computer-use.py task -- \
  'Ask desktop_codex to use Computer Use to tell me whether TextEdit is running.'

# The signed CLI owns the terminal and can display its own per-app approval.
python3 desktop-computer-use.py terminal -- \
  'Use Computer Use to read the title of my open TextEdit window.'
```

- **`task`** adds `desktop_codex` for this outer process only. Its command is the bundled `codex mcp-server`; its `codex` and `codex-reply` tools start and continue a **separate agent session**. The inner agent selects and calls its own native tools. The outer agent receives its result, not the inner accessibility tree or screenshot automatically. The two sessions use their own configured model/provider and context; a task can incur model usage in both. Do not persist this same server in the inner home. The launcher hides the two known direct Computer Use plugin IDs in the outer session only.
- **`terminal`** replaces the launcher process with the installed signed CLI in the current terminal. Use this mode when an app must be approved: `rust-v0.142.5:codex-rs/mcp-server/src/codex_tool_runner.rs` does not forward generic `ElicitationRequest` events to the parent. No timeout setting repairs a missing approval channel. The signed interactive session is not the custom agent loop.
- `--desktop-home PATH` sets only the signed session’s home. The outer session keeps its existing `CODEX_HOME`. This allows different profiles without copying credentials or registering a recursive MCP server. To remove the task tool, close the session; there is no stored entry to remove. If a later desktop CLI no longer has `mcp-server`, the launcher reports that and leaves `terminal` mode available.
- macOS may ask to open the signed helper or allow Terminal to control **Codex Computer Use**. Accessibility and Screen Recording are separate OS grants, and approval for a particular target app is a separate Codex decision. Complete prompts in the normal UI. Use `list_apps` to check discovery, then `get_app_state` on an app you actually allow to check screen/AX access.

## What Was Verified

All calls below ran in a disposable macOS `26.7.2` guest. The CLI and native binaries were real. Model-driven paths used scripted Responses requests so the tool and returned result could be checked independently of a model’s wording.

|Path|Observed result|
|---|---|
|Custom CLI → versioned Computer Use → signed service|Ten native tool schemas. Direct model calls at the default deadline timed out at 60 s. A separate call with the **same executable, cwd and arguments** and a longer deadline returned native `-10000: Sender process is not authenticated`; extending the deadline is not a fix.|
|Bundled app-server and interactive terminal, same plugin and guest|`list_apps` returned the running TextEdit application. After fixing the `PATH` config dependency, `get_app_state` delivered a TextEdit approval; declining it returned the native denial. In a separate real signed TUI run, the launcher displayed the TextEdit approval and Escape returned the native cancellation to the model. No app state was disclosed.|
|Custom CLI → `desktop_codex` agent → official Computer Use|Two outer and three inner Responses requests. The inner agent used tool search, called native `list_apps`, and received TextEdit in the result. The fixture emitted its success marker **only** after that result; the outer agent received the marker. Repeated with the distributed launcher in both shared-home and separate-home modes.|
|Fresh guest, Downloads kit only, Electron never opened|The kit’s `desktop-assets/computer-use/local` install in a home containing a space returned TextEdit through the signed task. The default-helper preview created nothing; apply preserved the default config digest; repeating apply kept the same signed bundle. No desktop catalog or Electron profile was needed.|
|Independent `open-computer-use` MCP, release `1.1.6`|Under its **own** server name and signing identity, the custom CLI listed TextEdit; `get_app_state` reported missing Accessibility. The guest settings pane required administrator authentication. No screen read, click, typing, recording or successful GUI edit is claimed for either implementation.|

The `open-computer-use` reference checkout at `97e2f4b` independently records the separation of Apple Events permission and native sender authorization on official plugin `1.0.755`. Its standalone `OpenComputerUse mcp` is a different implementation, not source for rebuilding the proprietary helper. To use it as an alternative after installing that app and completing its onboarding, register `codex mcp add open-computer-use -- "/Applications/Open Computer Use.app/Contents/MacOS/OpenComputerUse" mcp`. It is not needed for either official route. Do not confuse its approvals or skill with those of the desktop plugin.

**Backport boundary:** [shared-home loading](../local_plugins.md#state-and-configuration-decisions) adapts `config/src/types.rs::MarketplaceConfig` and `core-plugin-common/src/installed.rs::active_plugin_version` at `4a594df0b1`. Unlike the upstream general store, this one imports only semantic-version directories for reads and never writes a desktop release. The genuine signed agent interface is sufficient for a delegated native call. No Rust MCP metadata, changes to signed binaries, new broker or sandbox changes were needed. See the [asset matrix](README.md#compatibility-by-payload) for what this does **not** enable.
