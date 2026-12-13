# Working in Codex

## Start here

Read [project principles](docs/principles.md) before changing the agent loop, context construction, persistence or transport. Use the [documentation index](docs/README.md) to load only the feature contracts relevant to the task. Check for more specific `AGENTS.md` instructions in the area being edited.

## Project invariants

- The harness owns scheduling, tools, approvals, context and recovery. Keep model requests, UI events and durable metadata distinct: a terminal event does not release a runnable successor.
- Preserve ordered history, tool pairing and opaque replay data. Compare [both helpers to outgoing work](docs/features/session-work-notes.md#fit-and-prefix-reuse) across budget edges, endpoint changes, [consecutive reviews](docs/features/post_turn_completion_review/request_prefix.md#accounting), steering and [restart](docs/features/steering-and-queue.md#request-ordering). Verify [checkpoint stops and retries](docs/features/remote_compaction_v2/validation.md#high-value-interaction-cases) through the next ordinary tool round. Check [admission](docs/features/post_turn_completion_review/budget_accounting.md#recovering-from-overflow), ordered tools/settings, [transport continuation](docs/features/responses-websocket.md#activation-and-wire-contract) and [reported cache usage](docs/features/responses-output-replay.md#diagnosing-a-drop) separately.
- Verify [advisory placement](docs/features/post_turn_completion_review/budget_accounting.md#recovering-from-overflow) at the history write. Vary the admitted task, last sampler, work receipt, refusal and helper bill independently. Capture [ordinary transitions](docs/features/remote_compaction_v2/validation.md#high-value-interaction-cases) on both sides of admission, across providers and restart.
- Only accepted ordinary work releases a cross-turn [WebSocket chain](docs/features/responses-websocket.md#state-ownership). Verify [fallback recovery](docs/features/responses-websocket.md#lifecycle-and-fallback) across HTTP retry, full replay and the next suffix. A response ID is not a checkpoint.
- Check [catalog metadata](docs/features/model-catalog.md) against actual requests and [feature controls](docs/features/feature-controls.md) before enabling a mode. For [desktop assets](docs/features/desktop-assets/README.md), pin the build and distinguish shipped, staged and installed skills from [the issuing turn, native caller and returned data](docs/features/desktop-assets/chatgpt-40556.md#computer-use-qualification). Refresh or rebase upstream only when requested.
- Decode [review checkpoint deltas](docs/features/post_turn_completion_review/design.md#cancellation-and-io) before inspecting or editing rollout state. Delegate links and [exec catalogs](docs/features/context-harness.md#retain-command-output) are host records, not model input.

## Development

Use `cargo-local` for local Cargo build/check/test/run commands and `just-local` for recipes that invoke Cargo. Use the repository's `scripts/cargo-local` for first-use installation; see [build and test guidance](docs/development.md) for setup, profiles and scoped checks.

Set `CODEX_SANDBOX_NETWORK_DISABLED=1` for tests. Use the existing localhost-aware guard for mock transport tests and let the wrapper declare that capability. Do not count a skipped network test as transport coverage. Capture noisy output outside the repository and report the relevant result and limitations.

Match the check to the contract: replay both sides of a [compaction decision](docs/features/remote_compaction_v2/README.md#lifecycle-constraints), capture requests/events for transport, use disposable child processes for sandbox policy (including [ordinary and packaged Linux launchers](linux-sandbox/README.md)), and use live evaluation for model behavior. Documentation-only edits need link, format and source-consistency checks, not a workspace rebuild.

## Documentation maintenance

- Keep this file a short gateway. Put feature rules, decisions and test entry points in the relevant doc and link them from an index; replace superseded guidance instead of appending another rule.
- Store durable, shareable knowledge: contracts, reasons for non-obvious choices, limitations and actionable unfinished work. Omit directory inventories, branch/worktree comparisons, machine paths, run logs and facts easily read from code. A targeted source link is useful when it explains where to verify a contract.
- Update affected docs with behavior changes. Separate implemented behavior from proposals; use source/schema links instead of manually duplicating complete field or default lists.
- Keep active plans current with status, decisions and remaining work. When finished, retain the useful contract in `docs/features/` and remove the plan; delete abandoned material. Update incoming links when moving or deleting a document.
- Never auto-wrap Markdown prose or pad tables. Keep each paragraph/list item on one source line, use compact GFM tables, and leave blank lines around headings and lists.
