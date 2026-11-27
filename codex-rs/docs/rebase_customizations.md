# Customization maintenance

## Upstream replacements

|Customization|Rebase decision|Upstream evidence|
|---|---|---|
|Model-switch base-instruction rewrite|Retired. Keep the request instruction prefix and add target-model/personality instructions incrementally to developer context. Preserve resumed/forked instruction provenance and atomic settings publication.|`a17da5e6e4`, `df72fdb415`, `68301fa45f`|
|Fallback model parallel-tool flag and shell-command mode|Use upstream's global parallel-tool support and unified exec. Retain custom unknown-model instructions, reasoning defaults, freeform patches, and context/compaction limits.|`86b1123ff6`, `bce5f2fcfc`|
|Prompt normalization|Use upstream's indexed call/output matching, standalone named outputs, and one-pass media stripping. Keep linear missing-output insertion, restored-sequence handling for unfinished calls, and matched removal indices for the token cache.|`39b42aaacd`, `fb328fdc82`, `193a81d544`|
|World-state baseline reset after rollback|Use upstream's envelope replacement path, which clears the baseline. Retain the custom truncation regression test.|`99915080b6`, `1c1e17782a`|
|Local Cargo recipes|Drop the retired `mcp-server-run` recipe. Keep wrapper delegation for the current schema, logs, and code-mode host targets.|`531f3836a1`|
|Fallback personality templates|Retire the slug-specific Friendly/Pragmatic templates and render the custom unknown-model prompt through `codex-prompts`. Keep fallback reasoning and context limits.|`132c739171`, `a8c36ca6d2`, `d63a9b8344`|
|Guardian image-tool dispatch|Use the upstream reviewer `ToolPolicy`, including managed-sandbox and stable-environment gates. Keep `view_image` registered but hidden for text-only models.|`ebc05da3bd`, `550eb50545`, `335c7f8eca`|
|Post-send event allocation reduction|Keep terminal and realtime callbacks after canonical delivery. Preserve rejected-audio rollout metadata and match assistant text before persisting the event; capture its milestone at publication. Own only the matched item ID, not the full event.|`7a15548c6a`, `90e653014a`, `f69c660a83`, `f1b0721c88`, `77acaa207f`, `c32c14c4a7`|
|Review rollout assertions|Paginated delegates persist structured completed items instead of legacy user/reasoning events. Use `RolloutItem::event_msg()` to read events without depending on the optional metadata envelope. Verify transcript isolation for both history modes.|`12cb14f7b7`, `77acaa207f`|
|App-server schema recipe|Keep the upstream Python driver, which also generates Python SDK types. Invoke it through `just-local` so its Cargo subprocess uses the shared wrapper.|`45134c0463`|
|Status and background-terminal snapshots|Keep borderless status rendering, optional server versions, and upstream fixture additions/removals. Retain fallback-model limits and full multiline `/ps` wrapping rather than restoring old bordered snapshots or abbreviated previews.|`819cdb726d`, `e75b36efde`, `e57fc9ea5a`, `a734a13ad7`|
|Deferred execution preview|Use upstream's retained-view recovery and keep pending unified-exec launch rows visible at handoff. Only existing rows can be updated during a parked reply; queue completions for commands without rows. Record missing results before draining deferred calls, and keep deferred output bounded.|`69a470755d`, `ad07f04e47`, `6925d03c7e`, `5db46b62c7`|
|Local formatting Cargo wrapper|Use upstream's Git-indexed, batched `rustfmt` driver. Formatting no longer invokes Cargo, so the formatter-specific wrapper override is retired; build/test wrappers remain.|`95cafae96c`|
|Fallback metadata marker|Use upstream's catalog/runtime metadata origin instead of the removed `used_fallback_model_metadata` field. Retain the custom fallback prompt, reasoning defaults, patch format, and context limits.|`dc40446064`|
|Prompt-history fast path and token tail estimates|Use upstream's request history snapshot, async image resolution, and last usable server-usage boundary. Retire the separate `prompt_history` helper; retain shared envelopes, cached estimates, and normalization outside the session lock.|`7a030b9769`, `cb66dbecf2`|
|Rollout write buffering|Retired. Keep upstream's live append, explicit realtime durability barriers, and error recovery. Retain the regression that a later ordinal error does not duplicate an already-written prefix.|`5943d7acdf`|
|Git URL lookup|Select the tracking remote, then `origin`, then another remote from upstream's bounded, sanitized fetch URL collection. Keep the standalone origin accessor unchanged.|`048431dcbe`|
|App-server test startup|Use upstream's shared startup arguments. Clear inherited network settings before applying explicit fixture overrides.|`fe2f185208`, `3bf4e138fe`|
|Offline official marketplace inference test|Use upstream's source inference assertion and local marketplace import fixture. The custom inference-only test and its rename are no longer needed.|`17b00277cc`|
|V8 release profiles|Package builds use Bazel for the Code Mode host and skip V8 setup for a prebuilt host. Keep `codex_package.v8.fetch_codex_v8_artifacts` as the shared wrapper's entry point only. `local_v8` verifies the locked version's plain or sandboxed release pair against the checkout's manifest pins.|`640a5d9e24`|

## Preservation rules

- Skill isolation remains intentional: only add `$HOME/.agents/skills` when the user config directory is inside the resolved home. Port this check when skill ownership moves; do not restore the deleted legacy loader.
- Prefer the branch's tracking remote while retaining `SanitizedGitUrl` credential removal.
- Share history envelopes and token estimates across snapshots; clone prompt payloads after releasing session state. Preserve envelope metadata, stable synthetic output IDs, retained review context, and rollback behavior.
- Count cached tail tokens from the last usable server-usage boundary, including failed responses. Invalidate cached estimates when measured audio durations change; preserve request input-item counts and async attachment resolution. Consumed prompt snapshots must not rebuild unused token caches.
- Review delegates retain their own transcripts. Forward client events transiently and keep parent review summary records.
- Accept historical review-event payload shapes without dropping current turn/item IDs. Deserialize history payloads in `codex-history`; read JSONL records through `codex_rollout::parse_rollout_line` so nested decimal values retain their precision.
- Keep upstream feature gates and per-step model selection when hiding `view_image` from text-only models.
- Preserve deferred parallel commands through interruption and keep their streamed output bounded.
- Keep the standalone origin-URL accessor's semantics separate from tracking-remote-aware repository metadata.

## Local verification

- `scripts/cargo-local` installs the private `zhutao100/codex-rust-wrappers` repository into `$HOME/.local/share/codex-rust-wrappers` only when the directory is absent. First use requires GitHub HTTPS credentials or `gh auth login`. Normal runs and `CARGO_LOCAL_BIN` overrides do not check the remote; update with `git -C "$HOME/.local/share/codex-rust-wrappers" pull --ff-only`.
- Default `scripts/cargo-local test` runs retry recognized build-time misses after quietly preparing locked Cargo sources, the pinned V8 archive and bindings, or the GStreamer SDK via Homebrew for native macOS voice-host builds. Warm runs do not prepare dependencies. `CARGO_LOCAL_PREPARE_DEPS=0` or `--offline` disables recovery. Use `scripts/cargo-local --prepare-deps` to prewarm Cargo and sandboxed V8 explicitly; `nextest` does not use automatic recovery.
- Keep the release and sandbox release manifest pins current when updating V8. Cargo selects the exact archive and bindings from the verified local mirror; do not reuse native artifacts from another worktree. The local Homebrew SDK does not replace the packaged runtime required by the installed voice-client test.
- `scripts/cargo-local --prune-artifacts` previews stale target intermediates; add `--apply` to remove them between builds. Install `cargo-reclaim` once with `cargo-local install --locked cargo-reclaim --version 0.6.0`.
- Use `CODEX_SANDBOX_NETWORK_DISABLED=1` and the shared Cargo wrappers for tests.
- Keep package-scoped `just-local test -p <crate>` runs separate from workspace benchmark smoke tests.
- Use Cargo/nextest quiet flags and capture logs; `just --quiet` suppresses failure diagnostics as well as successful output.
- Nextest uses `--cargo-quiet --status-level fail --final-status-level fail`, not `--quiet`. Select insta snapshot operations with `--manifest-path tui/Cargo.toml`.
- Before scoped core/app-server integration runs, build the `codex`, `codex-code-mode-host`, and `test_stdio_server` binaries from their owning packages. Scoped nextest builds do not automatically produce these cross-package fixtures.
- For deterministic TUI checks, unset `NO_COLOR`, `TERM_PROGRAM`, `TERM_PROGRAM_VERSION`, and `TERM_SESSION_ID`. Use a temporary Git config without global ignore rules so worktree fixtures include their `.codex/config.toml`.
- Limit build jobs and test workers on the developer host. Run tests that can interfere with the host in a disposable VM.
- Core suites using `skip_if_no_network!` return early under the required network-disabled flag. Distinguish those guards from executed localhost regressions and public app-server RPC tests when reporting coverage.
