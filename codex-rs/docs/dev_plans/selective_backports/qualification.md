# Qualification of selective backports

Status: proposed validation for [catalog](catalog.md) and [runtime](runtime.md) implementation. Source inspection establishes the identified incompatibilities and code paths. Deterministic fixtures establish client behavior; a live macOS evaluation is required before claiming improved model quality, task latency or hosted cache reuse.

## Focused verification

|Slice|Required evidence|Existing owners to extend|
|---|---|---|
|Catalog parsing|A mixed Astra/Sol response accepts `audio`, omits unsupported effort selectors from selection, retains `max`, and still rejects malformed field structures. Unsupported defaults remain absent. Decode errors omit response bodies.|[Protocol metadata](../../../protocol/src/openai_models.rs), [models endpoint](../../../codex-api/src/endpoint/models.rs)|
|Cache and bundle|Legacy and compact caches preserve the normalized metadata and identical instruction bytes; remote-over-bundle precedence and version/ETag rules remain unchanged. Offline Astra lookup uses its own profile without changing explicit Sol selection.|[Cache](../../../core/src/models_manager/cache.rs), [remote models](../../../core/tests/suite/remote_models.rs), [cache TTL tests](../../../core/tests/suite/models_cache_ttl.rs)|
|Model/reviewer selection|Main `xhigh` and reviewer `max` reach their respective requests after refresh and resume. Explicit prompts retain precedence. A filtered selector stays unavailable, and an absent default stays omitted through ordinary selection and rate-limit switching.|[Review tests](../../../core/tests/suite/review.rs), [completion review](../../../core/tests/suite/completion_review.rs), [review setup](../../../core/src/tasks/review.rs), [switch actions](../../../tui/src/chatwidget/rate_limits.rs)|
|WebSocket recovery|A fake clock demonstrates fallback, cooldown and a fresh full-history recovery request; the next compatible request can use a suffix. Permanent 426, HTTP-only retries of one request, helper isolation and accepted-work release remain correct.|[Fallback suite](../../../core/tests/suite/websocket_fallback.rs), [client](../../../core/src/client.rs), [WebSocket contract](../../features/responses-websocket.md)|
|Shell discovery|The async startup path preserves the selected executable, snapshot setup, failure handling and startup ordering after moving synchronous discovery.|[Session construction](../../../core/src/session/session.rs), [shell](../../../core/src/shell.rs)|
|Exec borrowing|Completion output, previews, receipts, durable job outcomes and background completion retain the same bytes and event fields, including the empty-transcript fallback.|[Unified exec](../../../core/src/unified_exec/async_watcher.rs), [process manager](../../../core/src/unified_exec/process_manager.rs), [tool events](../../../core/src/tools/events.rs)|

Use [scoped verification](../../development.md#scoped-validation), `cargo-local` and `CODEX_SANDBOX_NETWORK_DISABLED=1`. Extend affected protocol, API, core and TUI checks; regenerate schemas only when the corresponding public types change. A skipped mock transport fixture does not establish transport coverage. This documentation change itself requires link, formatting and source-consistency checks, not a Rust rebuild.

## Minimal end-to-end scenarios

1. Start with a fresh temporary Codex home, the selected main/reviewer models and a recent compiled client version. Exercise a deterministic model endpoint first, then inspect an actual account catalog when available. Verify normalized capabilities rather than merely finding the model slug in the cache.
2. Complete a small coding task with one command and one file change, run automatic completion review, then submit a related second user request. Capture effective model/effort, stable instruction/tool ordering, whole-output replay and full-versus-incremental WebSocket sends across the review transition.
3. Trigger a controlled transient WebSocket failure in a fixture, complete the request over HTTP, advance the mock clock, and issue a later ordinary request. Verify its complete surviving input, absent old `previous_response_id`, and eventual compatible suffix continuation. Repeat with a helper failure and permanent 426 as distinct cases.
4. Pause/continue, compact and resume from disk in focused fixtures. Preserve the existing first ordinary post-compaction response before deferred steering is admitted. Verify no stale socket release or helper output becomes ordinary continuation state.
5. Finish a background command with truncated preview and retained output. After completion and restart, retrieve the retained range and compare the durable outcome and existing completion-event fields with the pre-change contract.

The feature plans define narrower boundary cases; these scenarios check that the slices compose without replacing the branch's custom recovery behavior.

## Measure changes that can affect the recommendation

Compare the baseline and one changed slice at a time, using the same effective main/reviewer models, reasoning efforts, instruction bytes, tools, project and task. Keep the context overlay and review policy constant. Repeat comparable tasks before interpreting a timing difference; record the model route and whether the server actually reported each metric.

|Question|Record|Interpretation|
|---|---|---|
|Did transport recover?|Fallback cause/deadline, transport per request, full/suffix bytes, request settings and continuation decision|Restored delta uploads establish the client benefit; they do not establish a hosted KV-cache hit.|
|Was useful inference work reused?|Input tokens and reported cached tokens; effective reasoning context when available|Distinguish missing usage from zero. A full replay can still reuse a prompt cache.|
|Did review improve completed work?|Time to main answer, time to accepted reviewed result, review/repair rounds and useful defects found|Include reviewer and repair work in the result; keep `max` unchanged during compatibility qualification.|
|Did local optimizations matter?|Startup blocking time, allocations/copies and relevant output sizes|Do not infer a task-latency percentage from fewer clones or a different executor.|
|Was the resulting task correct?|Focused task checks and whether all requested behavior was delivered|Token reduction alone is insufficient evidence for an interface migration.|

The existing observation entry point is:

```bash
CODEX_TRACE_PROMPT_CACHE=1 \
RUST_LOG=off,codex_core::cache_trace=debug \
codex --yolo
```

See [cache diagnostics](../../features/responses-output-replay.md#diagnosing-a-drop) for what these records establish. In a separate supported API probe, `prompt_cache_options.comparison_response_id` can explain a rendered-prefix mismatch; it does not load history or alter caching. Use actual usage fields for reported reuse, as described by the [public diagnostics contract](https://developers.openai.com/api/docs/guides/prompt-caching/diagnostics).

## Conditional model-interface questions

Current direct-tool requests omit `reasoning.context`; the reference Lite request explicitly selects `all_turns`. Omission uses the model default, so establish the effective response value before adding a new control. If a control is introduced, preserve it in request comparison, sampled-control receipts, helper budgeting and resume. The [reasoning guide](https://developers.openai.com/api/docs/guides/reasoning) describes the distinction between retained items and reasoning actually rendered by the model.

The Astra catalog's Code Mode selection is a meaningful interface difference. The public [migration guide](https://developers.openai.com/api/docs/guides/latest-model) permits retaining most tools and fixed efforts when migrating from Astra 6.2, but that does not establish parity on the authenticated Codex route. Compare representative direct-tool tasks before deciding whether a larger Lite/Code Mode change is justified.

For image-heavy tool histories, public guidance describes a possible WebSocket-to-HTTP prefix difference when `image.context_compression` is automatic. Neither inspected request implementation supplies that control, so this is a separate design/evaluation question, not an identified upstream backport. If a trace demonstrates the issue, preserve the returned explicit compression value only on compatible same-model replay and budget paths; see [WebSocket recovery and image settings](https://developers.openai.com/api/docs/guides/websocket-mode).
