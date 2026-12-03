# Using macOS Desktop Assets With the Custom CLI

**Select the installed build first.** For **ChatGPT.app 30866** (`codex-cli 0.171.0-alpha.13.2`), use the [first-launch and direct-call results](chatgpt-30866.md) and [matching kit](chatgpt-kit.md). Computer Use is a NodeREPL skill in this build. The remainder of this page describes **Codex.app 4753**, not ChatGPT.app.

**Use the existing desktop home in place, or selectively import packages into a separate home.** The rebuilt CLI accepts build `4753`’s marketplace timestamps and reads configured, versioned packages without owning them. This fixes discovery, not native service authorization. For the official Computer Use plugin, start with the [tested task handoff and interactive terminal](computer-use.md).

|Question|Evidence|
|---|---|
|What does first launch create, change or remove?|[First-launch inventory](first-launch.md), including the two measured profiles and ownership of each file group.|
|How do I export or install assets without launching the app?|[Export the exact shipped catalog](shipped-catalog.md) with the [packer](../../../scripts/pack-desktop-marketplace.py), or [selectively import first-launch assets](#selective-import) with the [installer](../../../scripts/apply-desktop-assets.py).|
|Which interoperability gaps are still open?|[Browser and connector backport plan](../../dev_plans/desktop-asset-interop.md).|

## Which Process Does What?

- The inspected Apple Silicon package is `com.openai.codex`, desktop `26.623.141536` (`4753`), bundled `codex-cli 0.142.5`. Its Electron entry is `app.asar` → `.vite/build/bootstrap.js`; the webview renders the UI. The native app executable is not the agent loop.
- The Electron main process starts `Contents/Resources/codex app-server --analytics-default-enabled` as its child. Both VM process trees showed this relationship. The local transport spawns pipes, writes newline-delimited JSON and dispatches responses and notifications. The app initializes the connection, uses thread/turn RPCs, and handles client-owned requests. A configured CLI command or `CODEX_CLI_PATH` can change binary selection; `$PATH`'s `codex` was **not** selected in these launches. Switching the app to the custom binary is not equivalent: this branch lacks the desktop plugin-management RPCs, among other differences.
- The app ships a **source** catalog in `Contents/Resources/plugins/openai-bundled/.agents/plugins/marketplace.json`. The main process selects entries by platform, feature availability, variant and installation preferences; it stages a filtered marketplace, then uses `plugin/list`, `marketplace/add` and `plugin/install` to reconcile it. All six source entries say `AVAILABLE`; that is not an instruction to install all six. Chrome reconciliation can also depend on extension state.
- The app writes selected NodeREPL settings with `config/batchWrite`. It resolves Node, the REPL executable and module directories separately from the CLI. The app also owns the in-app browser surface, local host-service pipe and Chrome native-host setup. Installing a skill does not create these services. `load_workspace_dependencies` is a desktop tool for locating a **different** runtime for documents, PDFs, spreadsheets and slides.

**Where to verify this build:** In the ASAR, `.vite/build/src-CoIhwwHr.js` contains the process resolver, stdio transport, `mcp_servers.node_repl` builder and primary-runtime installer; `.vite/build/main-8XtuV7fZ.js` contains `bundled_plugins_marketplace_added`, `bundled_plugins_reconcile_completed`, the skill variant copier and canonical helper refresh. The `app-initial~app-main~new-thread-panel-page` webview chunk defines `load_workspace_dependencies`. These are searchable asset and string locators, not claims about a newer desktop release. Compare the Rust [app-server contract](../../../app-server/README.md) and the public tag `rust-v0.142.5` (`26de83050b`); the tag explains wire behavior but is not the Electron source.

## Computer Use Is Two Installations, Not One

1. `computer-use/.codex-plugin/plugin.json` selects `./skills/` and `./.mcp.json`. For the `legacy-mcp` variant observed, the MCP server is the nested `SkyComputerUseClient.app/Contents/MacOS/SkyComputerUseClient`, invoked with `mcp` and cwd `.`. Record & Replay uses its own packaged client with `event-stream mcp`. These are not NodeREPL tools. The app's variant code also knows a different Computer Use skill; its existence is not evidence that it was selected.
2. Independently of plugin enablement, Electron copies the signed `Codex Computer Use.app` from **Computer Use** to `$CODEX_HOME/computer-use/`. This gives the managed native service a stable path. The service is `com.openai.sky.CUAService`, executable `SkyComputerUseService`; the nested client is `com.openai.sky.CUAService.cli`. The package also contains a lock-screen guardian and installer. The service links AppKit, ApplicationServices and ScreenCaptureKit. The two plugins' service executables have different hashes despite sharing version `1.0.857`; do not substitute the Record & Replay copy for the canonical one.
3. Discovery, sender authorization, macOS permissions and target-app approval are separate. The [native qualification](computer-use.md#what-was-verified) distinguishes the original 60-second timeout from a concrete service rejection, a real result from the signed agent, and a user decision returned by the signed client.

## Compatibility by Payload

The original probes used `0.98.21-dev.1.1d72390b`; the timestamp failure also reproduced at `b3b2caab43`. The rebuilt CLI was then tested on the unedited first-launch configuration and an actual desktop-installed Computer Use release. The tool results quoted here use local scripted Responses and real program binaries, not a hosted model evaluation.

|Asset|What works on the custom CLI|Remaining requirement or measured failure|
|---|---|---|
|LaTeX `0.2.4`|Local install, three skills, bundled Tectonic `0.16.9`; the doctor compiled its sample PDF.|No TeX Live or MacTeX was present. This does not establish offline font fetching or support for every TeX project.|
|Computer Use / Record & Replay `1.0.857`|The official Computer Use agent returned a running app to the custom CLI via task handoff. Record & Replay installed from the staged catalog; MCP listed `event-stream`.|Neither activated by default. The native service rejected a direct custom sender. Use the signed terminal for target approval. A recording or screenshot was not verified.|
|Browser / Chrome `26.623.141536`|Both skills install. With the bundled sidecar as NodeREPL's sandbox helper, arithmetic returned `42` through the old CLI.|With the old CLI as helper, the kernel exited at `codex sandbox <node>`. With the matching helper, browser bootstrap instead reported missing `session_id, turn_id`. An in-app browser additionally needs a live Electron host; Chrome needs its extension and native-messaging host. No browser session was demonstrated.|
|Sites `0.1.21`|Available in the raw app bundle, not in either effective catalog.|The local manifest loader rejects `.app.json`. Hosting uses a connector, not a bundled stdio executable. Removing the declaration would not supply that connector.|
|Primary runtime `26.630.12135`: `documents`, `pdf`, `presentations`, `spreadsheets`, `template-creator`|The rebuilt CLI recognized all five versioned installations and Browser in place, without reinstallation. The separate runtime supplies Python, Node, `@oai/artifact-tool` and Poppler.|The custom CLI still does not provide `load_workspace_dependencies`. See [portable runtime checks and the LibreOffice limitation](first-launch.md#what-is-portable).|
|Remote defaults: GitHub, OpenAI Templates, Pages, Plugin Creator, Plugin Management, Work Pets|Files can be inspected offline; each installed remote bundle declares a required connector in `.app.json`.|Not compatible as installed plugins. A cache receipt is not connector access or an enabled `[plugins]` entry. The similarly named `plugin-creator` **system skill** is separate.|
|Downloaded `openai-curated` source catalog|At revision `981b02c0c440`, registration succeeded. **25/65** entries installed: 23 skills-only, two skills + MCP (`cloudflare`, `build-ios-apps`).|36 contain app declarations, one contains hooks, and three specify unsupported remote sources. No tool or skill code was run in this 65-entry check. External services and toolchains still have their own prerequisites.|
|New system skills: `imagegen`, `openai-docs`, `plugin-creator`|Can be placed in user skill scope without replacing `.system`. Plugin Creator includes local authoring helpers.|Imagegen expects a built-in image tool or its documented API-key CLI mode; a skill cannot add a model tool. OpenAI Docs can use its docs MCP. Authoring a bundle does not add support for all the capabilities it can declare.|

## Selective Import

The first-launch kit contains `assets.zip`, `apply-desktop-assets.py`, optional runtimes, path-level first-launch inventories, per-entry catalog results and a standalone recipe. It includes the five observed bundled variants plus the original Sites entry, all five primary plugin packages, the six remote packages as references, five skills-only selections from the downloaded public catalog and the three additional system skills. Its marketplace aliases are local to the kit; the exporter preserves the selected package bytes.

The [source-only kit](shipped-catalog.md) preserves the original `openai-bundled` marketplace. Comparing all regular files inside its six plugin trees with the corresponding first-launch kit trees found exactly five content differences and no added or missing files: Browser and Chrome each gained `bundledContentVariant: unified` in their manifests and got a different `SKILL.md`; Computer Use gained `bundledContentVariant: legacy-mcp` in its manifest only. No native executable changed between these two exports. The source-only kit cannot recreate assets downloaded at first launch.

For build `4753`, extraction reproduced all 1,445 entries beneath the shipped catalog root, including the bytes and modes of 1,140 regular files. In a fresh profile on macOS 26.7.2, custom CLI `0.98.21-dev.1.1d72390b` installed LaTeX from this export and its executable returned `Tectonic 0.16.9`. It also installed Computer Use `1.0.857`; the cached app passed deep signature verification. Registering a different directory with the same marketplace name failed without changing the config bytes. This install test did not invoke the native service.

From the kit directory, these commands **preview** and then **apply** an explicit selection:

```bash
python3 apply-desktop-assets.py latex computer-use build-macos-apps skill:openai-docs
python3 apply-desktop-assets.py --apply --codex /usr/local/bin/codex latex computer-use build-macos-apps skill:openai-docs
```

Use `--home /absolute/path` or `CODEX_HOME` to keep a separate profile. The installer checks the archive digest, registers stable local sources under that home's `imports/`, and uses `codex plugin add` to create the custom CLI's `local` installations. It keeps existing enabled/disabled states and user skills; it never replaces `.system`, merges the desktop config, registers Chrome, changes OS permissions or starts Codex.app. By default all files stay in the selected home. For an isolated profile with no pre-existing native runtime, [explicitly seed the normal user's helper](computer-use.md#set-up-once) with `--seed-default-helper`. Restart the CLI for new skills/servers. See [local plugin lifecycle](../local_plugins.md) for disable/remove behavior.

In a macOS 27 guest, preview left a nonexistent target untouched. Applying to a home containing spaces installed five selected plugins and one user skill. After disabling one plugin, repeating the same apply left the TOML byte-identical, preserved the disabled state, and the canonical helper passed deep signature verification.
