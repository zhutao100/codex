# Selective model and runtime backports

Status: proposed. Implement catalog compatibility first, then the bounded runtime changes below. These plans do not change runtime behavior or select a different main model.

The target is a macOS terminal session with direct tools, retained command output, automatic completion review and long-lived, append-compatible model history. The accepted constraints are a small maintenance surface, stable request prefixes and complete recovery without a live response ID. Read the [project principles](../../principles.md) and preserve the existing [model catalog](../../features/model-catalog.md), [WebSocket ownership](../../features/responses-websocket.md), [output replay](../../features/responses-output-replay.md) and [review prefix](../../features/post_turn_completion_review/request_prefix.md) contracts.

## Implementation order

|Priority|Work|Reason|Plan|
|---|---|---|---|
|P0|Accept modern catalog metadata without enabling unsupported execution modes|An audio modality or an unsupported effort selector can reject a whole catalog before the configured model is selected.|[Catalog compatibility](catalog.md)|
|P1|Add an adapted GPT-6.3 Astra bundled profile|Offline and failed-refresh paths should use accurate model metadata while preserving explicit main/reviewer selection.|[Catalog compatibility](catalog.md)|
|P1|Recover WebSockets after transient HTTP fallback|A recoverable connection failure should not remove incremental upload for the rest of a long session.|[Runtime changes](runtime.md)|
|P2|Move shell discovery off the async worker; borrow exec completion fallback text|These are small changes with identifiable blocking/copying costs and no new runtime subsystem.|[Runtime changes](runtime.md)|

Implement each independently and keep the owning feature documentation synchronized. The catalog parser must land before a bundle containing new metadata. The runtime changes have no audio, persistent reasoning, Responses Lite or Code Mode dependency. Use the [qualification plan](qualification.md) to distinguish deterministic compatibility checks from measured model or performance outcomes.

## Preserve the selected workflow

- Keep explicit main-model and reviewer-model settings independent. Main `gpt-6.2-sol` at `xhigh` and reviewer `gpt-6.3-astra` at `max` are a qualification scenario, not new defaults. Independent review effort and live inheritance are already implemented.
- Preserve explicit main-instruction and completion-review prompt precedence. Catalog refresh must not rewrite an established instruction prefix or replace an explicit reviewer prompt.
- Preserve sampled controls, paired tool calls/results, opaque output replay and request-only review frames. Keep retained-output receipts and durable job records outside model input except through their existing projections.
- Only accepted ordinary work may publish a reusable WebSocket continuation. A helper response, a completed transport stream or a UI terminal event does not establish that ownership.
- Keep configured context budgets deliberate. A public model context limit does not replace the Codex catalog's limits or an explicit local overlay. This work does not enlarge the context window or change compaction thresholds.

## Capability boundaries and deferred work

|Candidate|Decision|Condition for reconsidering it|
|---|---|---|
|Native audio and the WAV accounting fixes [100adadf](https://github.com/zhutao100/codex/commit/100adadf0e4bc7050e2fb79c176f87535885b8b1), [56079cce](https://github.com/zhutao100/codex/commit/56079cced2938dc44f0ac65dbe73b9c38a8a5c6b)|Recognize audio metadata now; defer audio payloads. These commits correct an existing audio pipeline and do not create an attachment workflow.|A specific local-file or native tool-audio workflow justifies protocol, preparation, accounting, replay, persistence and TUI work.|
|Persistent reasoning|Keep it out of selectable fixed efforts. It has request controls, timing items and lifecycle requirements beyond an enum value; see the [API contract](https://developers.openai.com/api/docs/guides/persistent-reasoning).|A concrete long-running task requires the complete mode, including restart, compaction, cancellation and deadline behavior.|
|Responses Lite, incremental declarations and Code Mode|Treat these as one separately evaluated model-interface project. A catalog flag does not implement the interface.|Representative tasks show a quality, total-token or latency benefit that justifies the additional runtime and dependency surface.|
|Startup prewarm and dispatch before response completion|Defer. Each changes scheduling, cancellation and ownership beyond ordinary connection reuse.|Measured startup wait or tool/stream overlap is material; preserve the current incomplete-batch behavior during any experiment.|
|COW history snapshots and borrowed WebSocket envelopes|Defer pending allocation evidence. Projection-aware history costs are already cached.|Profiling identifies owned history/request copies as a material cost at realistic history sizes.|
|Immediate steering after compaction [9b04ebb9](https://github.com/zhutao100/codex/commit/9b04ebb905d6774c86919479957717e61e03d994)|Exclude from this plan; it conflicts with the existing first-response steering barrier.|A separate design intentionally changes [steering ownership](../../features/steering-and-queue.md) and its restart semantics.|
|Automatic main-model migrations and trial UI|Exclude. Explicit model selection is already available.|A separate product decision calls for changing model-selection policy.|

For a future audio implementation, capture accepted bytes once and preserve clip admission across replay. Better duration estimates must not change previously accepted tool output. Treat audio trimming as an explicit context transition with durable recovery; the combined-audio change [e8cb6d11](https://github.com/zhutao100/codex/commit/e8cb6d112c69cc4a1a5f867f68b9145eb64d079e) illustrates that wider contract. Microphone capture, realtime voice and Code Mode are separate choices, not prerequisites for recognizing `audio` in a model catalog.

## Source-build version contract

Keep the existing compile-time `CODEX_VERSION_OVERRIDE` path and normalized discovery/cache identity. The [shared version constant](../../../version/src/lib.rs) feeds discovery, the current user agent and TUI version. `GIT_VERSION_OVERRIDE_CARGO_PKG_VERSION` is the separate crate-local build-script mechanism; it is not a model capability switch. See [discovery/cache version](../../features/model-catalog.md#discoverycache-version).

The reference implementation also honors `CODEX_VERSION_OVERRIDE` for model discovery in [models-manager](https://github.com/zhutao100/codex/blob/c238be037a64bbdcb90b4227e865b792de66f639/codex-rs/models-manager/src/lib.rs); no version-helper backport is needed. Its other package-version consumers are a separate build identity concern. A recent advertised version can expose newer metadata, so qualify the actual parser and request shape rather than inferring compatibility from the version string.

## Completion

Mark each implemented slice in its owning plan, retain the resulting contracts in feature docs, and remove completed plan sections. Keep measured results in the implementation change or evaluation record; this directory should not become a history of research runs.
