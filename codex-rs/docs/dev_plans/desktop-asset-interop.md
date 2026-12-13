# Desktop Asset Interoperability

Shared-home marketplace timestamps, version discovery and NodeREPL turn attribution are implemented. [ChatGPT 40556](../features/desktop-assets/chatgpt-40556.md#computer-use-qualification) returned Finder data in the original custom turn with a signed tool host. This differs from both the [30866 rejection](../features/desktop-assets/chatgpt-30866.md) and the [4753 signed agent session](../features/desktop-assets/computer-use.md). Use reference `c238be037a` for the remaining plugin slices. Source paths below are relative to `codex-rs/`.

## Qualify the Browser Backend and Lifecycle

The [RMCP client](../../rmcp-client/src/rmcp_client.rs) now carries `_meta["x-codex-turn-metadata"]` for the actual issuing session and turn to `node_repl`. The [wire test](../../core/tests/suite/rmcp_client.rs) covers session and turn changes and absence on unrelated servers. The bundled browser client also needs its host and, in build 30866, plugin lifecycle hooks.

The launcher is a separate contract. The existing matching sidecar already works for generic JS. If a single custom binary is required, adapt the host-backend selection from `c0b16cfc6b` (`cli: infer host sandbox backend`) in `cli/src/main.rs` and route `codex sandbox -- <command>` to the existing native implementation. Preserve the published explicit `sandbox macos|linux|windows` invocations and current restrictions. Do not cherry-pick a replacement of the sandbox policy or change the meaning of read-only mode.

Acceptance: run the installed Browser bootstrap through its metadata check. Test any optional launcher separately with permitted and denied filesystem operations in a disposable guest. Browser readiness requires a live `iab` host or an approved Chrome extension/native host and correct end-turn cleanup; do not declare success until a harmless page read through the supported surface succeeds.

## Route Declarative Apps to the Existing Hosted Connector

Spreadsheets and 36 curated packages in the 40556 measurement declare apps. Adapt `.app.json` discovery and parsing from `core-plugins/src/loader.rs::{load_plugin_apps_from_manifest,plugin_app_declarations_from_value}`, `AppDeclaration` from `plugin/src/lib.rs` and authenticated routing from `core-plugins/src/app_mcp_routing.rs`. Join these to the existing [connector discovery](../../core/src/connectors.rs) and [hosted apps MCP](../../core/src/mcp/mod.rs). Preserve account access, restrictions, approvals and same-name routing. A connector ID is not a local server command. A local test does not require remote marketplace sync.

Acceptance: local Sites manifest with no account, inaccessible connector, and authenticated mocked accessible connector; test a required remote-style declaration, disabled plugin and duplicate local-server name. Only the last applicable authenticated case should expose the authorized connector tools. Separate authenticated live qualification from deterministic tests.

## Not a Rust Backport Yet

- For Computer Use, test in the custom TUI with the signed tool host. After target and OS approval, read a unique marker in a disposable document and verify a reversible change by independent readback. Noninteractive `exec` cancels elicitations. Qualify Record & Replay separately. App enumeration or an approval event does not establish either workflow.
- For document workflows, the frontend implements `load_workspace_dependencies`; the newer Rust feature registry has a `workspace_dependencies` switch, not a standalone implementation of that tool. If needed, expose a read-only locator for an already-installed, manifest-validated runtime using the existing tool interface. Prove one artifact workflow first. Do not backport the Electron updater or promise that every native dependency is relocatable.
- Do not port desktop UI, Chrome extension installation, generator-specific model tools, remote marketplace sync or all plugin RPCs to fix local skill loading. The [kit](../features/desktop-assets/README.md#selective-import) works without those changes.
