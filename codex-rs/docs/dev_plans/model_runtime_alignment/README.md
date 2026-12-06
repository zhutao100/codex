# Model catalog and runtime alignment

Status: research complete; the changes below are proposals, not implemented behavior. This plan preserves the current direct-tool architecture while selecting small catalog changes and a bounded WebSocket continuation backport. Read the owning [model-catalog contract](../../features/model-catalog.md), [WebSocket contract](../../features/responses-websocket.md), and [completion-review contract](../../features/post_turn_completion_review/README.md) before implementation.

## Target and evidence boundary

The target is the customized macOS terminal TUI, frequently launched as `codex --yolo --enable auto_post_turn_completion_review`. Priorities are a slim, maintainable implementation; quality and total task efficiency; and append-only model context wherever the task's semantics permit it. New subsystems must earn their implementation and deployment cost through observed benefit on this workload.

Research was refreshed on 2026-12-06 in America/Los_Angeles against full Git histories at these revisions. `rebase-main` is a customized reference branch, not pristine OpenAI main. Upstream PRs are cited separately when they establish an author's motivation or a landed change.

|Role|Repository revision|
|---|---|
|Current implementation|[`zhutao100/codex@9fa77893f60ec3af430fda20847d38faa55bef2a`](https://github.com/zhutao100/codex/tree/9fa77893f60ec3af430fda20847d38faa55bef2a)|
|Upstream reference|[`zhutao100/codex@4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a`](https://github.com/zhutao100/codex/tree/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a)|

Source inspection establishes mechanisms and defaults. The data-size comparison is a deterministic projection of checked-in JSON. Historical V8 timings are attributed to their original PR and implementation. No live macOS/Codex/model latency, cache-hit rate, quality, RSS, or release-binary benchmark was run for this research. The [evaluation plan](evaluation.md) separates contract tests from those measurements.

## User configuration and effective execution

The supplied configuration is retained here because the invocation and helper settings materially change the comparison:

```toml
model = "gpt-6.2-sol"
model_reasoning_effort = "max"
review_model = "gpt-6.2-astra"
sandbox_mode = "workspace-write"
web_search = "live"

[features]
output_token_replay = true
exec_job_completion = true
recoverable_exec_output = true
auto_rename_thread = true

[sandbox_workspace_write]
network_access = true

[sandbox_read_only]
writeable_slash_tmp_subdir = true
writeable_tmpdir_env_var_subdir = true
```

For an ordinary launch the configured workspace sandbox applies. `--yolo` selects `DangerFullAccess` and approval `Never` for the main session. Automatic completion review still creates a fresh read-only reviewer with approval escalation disabled, web search disabled, and collaboration disabled. With this configuration it selects Astra and inherits the requested `max` effort; there is no separate review-effort option at the inspected current revision. Actual reasoning serialization remains subject to the selected model's capability gate, which the examined Sol/Astra cache entries enable. The read-only temporary-directory options consequently matter to reviewers even though they do not govern the main `--yolo` execution. See [workflow and prefix findings](runtime.md#automatic-review-and-helper-costs).

Both compared customized branches support compile-time `CODEX_VERSION_OVERRIDE`, for example `0.170.0`; the current build also uses `GIT_VERSION_OVERRIDE_CARGO_PKG_VERSION=1` when its package-version override is wanted. The reference branch's own [version contract](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/docs/model_client_version.md) supersedes the earlier assumption that only changing `CARGO_PKG_VERSION` can avoid discovery version `0.0.0`. Preserve normalized discovery/cache-version semantics. A version string can influence server catalog selection and cache compatibility; it does not install missing executors or request protocols.

## Reading map

|Question|Findings|
|---|---|
|Which defaults actually govern the configured models, and how is the disk cache produced?|[Effective model info and cache](model-info-and-cache.md).|
|What do concrete multi-round requests and accumulated context look like?|[Agent-loop example](agent-loop-example.md).|
|Which runtime architectures pay for themselves on this workload?|[Runtime rationale](runtime.md).|
|Which small catalog or transport changes should be implemented?|[Catalog packages](model-catalog.md) and [WebSocket packages](websocket.md).|
|How should implementation and performance claims be checked?|[Evaluation plan](evaluation.md).|

## Recommended sequence

|Work|Decision|Expected benefit and boundary|
|---|---|---|
|[C1: throttle matching-ETag renewals](model-catalog.md#c1-throttle-matching-etag-renewals)|First small catalog patch.|Avoid repeated full-cache serialization/writes on ordinary response handling; retain read/parse, TTL, and fetch semantics.|
|[C2: polling cadence and ownership moves](model-catalog.md#c2-align-polling-and-remove-redundant-clones)|Small independent follow-up.|Reduce steady periodic requests and unnecessary refresh-path copies; no new cache framework.|
|[W1: oversized-request fallback](websocket.md#w1-handle-oversized-requests-before-repeated-retries)|First small transport patch.|Avoid repeated doomed WebSocket uploads and retry delay for large full-history requests.|
|[W2: ordinary-chain reuse across turns](websocket.md#w2-retain-an-owner-bound-completed-chain-across-turns)|Recommended bounded backport after ownership fixtures.|Send U2/advisory suffixes when the same completed ordinary chain survives; isolate title helpers and preserve full replay.|
|[C3: one picker projection](model-catalog.md#c3-remove-the-second-picker-merge)|Maintainability cleanup.|Remove duplicate preset merging while preserving bundled/remote/provider authority.|
|[C4: reasoning-summary metadata](model-catalog.md#c4-separate-effort-from-summary-capability-and-defaults)|Focused protocol alignment.|Honor model summary capability/default independently from reasoning effort, without changing captured helper controls.|
|[C5: canonical instruction representation](model-catalog.md#c5-consolidate-instruction-storage-only-if-the-whole-path-simplifies)|Conditional; decide the overlay migration first.|Remove duplicated storage and instruction-source code only if total complexity decreases.|
|[Compatible known-model refresh](model-catalog.md#known-model-coverage-and-cache-ownership)|After the relevant decoding contract is settled.|Cover configured Sol/Astra offline without importing unsupported operational modes or rewriting existing sessions.|
|[W3/W4: prewarm and idle recovery](websocket.md#w3-prewarm-only-when-it-overlaps-useful-idle-time)|Measure before adding mechanisms.|Do not add a mandatory warmup round or a second transport supervisor without a demonstrated target problem.|

Implement these as small independent commits with their scoped evidence. C1/C2 and W1 do not require a JS runtime, Responses Lite, incremental tool declarations, or multi-agent v2. W2 changes an explicit current state-lifetime contract and must update that contract when implemented.

## Deliberate exclusions

- Keep direct local tools and hosted `web_search` as the current default. Upstream standalone search was required by its Lite backend and supports code composition; the evidence does not establish an inherent single-search latency advantage.
- Do not backport the standalone JS/V8 host, its gRPC protocol, multi-agent v2, Guardian, general provider/cache abstractions, or WebSocket multiplexing through this plan.
- Do not remove periodic model refresh, stale-compatible model lookup, provider binding, output replay, or existing review-frame anchoring under a claim of upstream alignment.
- Do not lower review effort, disable review, reuse mutable reviewer workspaces, or retain superseded user instructions merely to improve a cache metric. Any future policy change requires a separate quality comparison.
- Do not treat a fresh per-turn client-session object, a full request, or a different helper cache key as proof of a cold inference cache. Measure the distinct layers.

## Resume from a fresh agent session

1. Resolve both branch heads again and compare relevant changes with the pins above. Preserve unrelated user changes and account for any implementation already completed.
2. Read [runtime rationale](runtime.md), then only the selected [catalog](model-catalog.md) or [WebSocket](websocket.md) work package and its owning feature contract.
3. Confirm effective provider, compiled discovery version, model metadata, helper settings, and whether title generation is active. Do not infer those from a model name alone.
4. Implement one package, run its focused checks under the repository wrappers, and use [evaluation.md](evaluation.md) before claiming live gains. Documentation-only changes require link and source-consistency checks, not a Rust rebuild.
5. Move implemented guarantees into the owning feature document, update this status/index, and remove completed plan material. Keep raw captures and per-run logs outside permanent project documentation.
