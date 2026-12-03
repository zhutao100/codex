# Desktop Asset Interoperability

Status: shared-home marketplace timestamps, version discovery and NodeREPL turn attribution are implemented. [ChatGPT 30866](../features/desktop-assets/chatgpt-30866.md) uses a different package and native transport than the [4753 signed session](../features/desktop-assets/computer-use.md). Neither remaining browser nor connector work changes the native caller. Reference points are Git object `4a594df0b1` and release tag `rust-v0.142.5`; source paths below are relative to `codex-rs/`.

## Qualify the Browser Backend and Lifecycle

The [RMCP client](../../rmcp-client/src/rmcp_client.rs) now carries `_meta["x-codex-turn-metadata"]` for the actual issuing session and turn to `node_repl`. The [wire test](../../core/tests/suite/rmcp_client.rs) covers session and turn changes and absence on unrelated servers. The bundled browser client also needs its host and, in build 30866, plugin lifecycle hooks.

The launcher is a separate contract. The existing matching sidecar already works for generic JS. If a single custom binary is required, adapt the host-backend selection from `c0b16cfc6b` (`cli: infer host sandbox backend`) in `cli/src/main.rs` and route `codex sandbox -- <command>` to the existing native implementation. Preserve the published explicit `sandbox macos|linux|windows` invocations and current restrictions. Do not cherry-pick a replacement of the sandbox policy or change the meaning of read-only mode.

Acceptance: run the installed Browser bootstrap through its metadata check. Test any optional launcher separately with permitted and denied filesystem operations in a disposable guest. Browser readiness requires a live `iab` host or an approved Chrome extension/native host and correct end-turn cleanup; do not declare success until a harmless page read through the supported surface succeeds.

## Route Declarative Apps to the Existing Hosted Connector

Sites and all six downloaded remote defaults declare connector IDs. Removing `.app.json` would misrepresent them. Adapt only `.app.json` path/inline handling from `core-plugins/src/loader.rs::{load_plugin_apps_from_manifest,plugin_app_declarations_from_value}`, the `AppDeclaration` value in `plugin/src/lib.rs`, and active/authenticated routing from `core-plugins/src/app_mcp_routing.rs`. Join these to the existing [connector discovery](../../core/src/connectors.rs) and [hosted apps MCP](../../core/src/mcp/mod.rs). Preserve required/optional semantics, account access, configured restrictions and approvals; do not spawn a local server for a connector ID. A remote marketplace client is not needed to test a locally imported package.

Acceptance: local Sites manifest with no account, inaccessible connector, and authenticated mocked accessible connector; test a required remote-style declaration, disabled plugin and duplicate local-server name. Only the last applicable authenticated case should expose the authorized connector tools. Separate authenticated live qualification from deterministic tests.

## Not a Rust Backport Yet

- Native follow-up is qualification, not another Rust transport port: after an operator grants Accessibility and Screen Recording, read a disposable app through the signed interactive client and verify a reversible change. Qualify Record & Replay separately with consent to record. Do not count app enumeration or an approval event as proof of either workflow.
- For document workflows, the frontend implements `load_workspace_dependencies`; the newer Rust feature registry has a `workspace_dependencies` switch, not a standalone implementation of that tool. If needed, expose a read-only locator for an already-installed, manifest-validated runtime using the existing tool interface. Prove one artifact workflow first. Do not backport the Electron updater or promise that every native dependency is relocatable.
- Do not port desktop UI, Chrome extension installation, generator-specific model tools, remote marketplace sync or all plugin RPCs to fix local skill loading. The [kit](../features/desktop-assets/README.md#selective-import) works without those changes.
