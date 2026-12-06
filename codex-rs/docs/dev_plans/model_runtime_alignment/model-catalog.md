# Focused model-info and cache alignment

These packages use the [target and pinned revisions](README.md). They preserve the existing [catalog](../../features/model-catalog.md) and [overlay](../../features/model-overlay.md) ownership contracts. A model-catalog cleanup must not implicitly enable an execution mode that the binary cannot implement.

## Current data flow and its costs

1. [ModelsManager](../../../core/src/models_manager/manager.rs) starts from the process-wide parsed bundled catalog and separately derived local picker presets.
2. The direct TUI starts the shared [refresh worker](../../../core/src/models_manager/refresh_worker.rs). It performs an immediate online refresh and waits 180 seconds after each completion. Session initialization can independently refresh the explicitly selected OpenAI model.
3. ChatGPT-authenticated discovery calls `GET models?client_version=<normalized compiled version>` with a five-second timeout and decodes a typed `ModelsResponse`. API-key/unauthenticated sessions can read compatible cache data but do not fetch it. Non-OpenAI bindings retain their own bundled/overlay authority.
4. Current publishes a bundled-plus-server merge in memory, then [persists](../../../core/src/models_manager/cache.rs) the original decoded server vector with timestamp, ETag, and client version. The persisted vector is not the merged in-memory catalog. The file is client-generated JSON, not a downloaded file preserved byte-for-byte.
5. Unknown fields are discarded by typed decoding; known omitted fields can acquire defaults. Overlay and explicit configuration changes apply in memory and never expand the server cache.
6. A missing explicit slug can consult a stale but version-compatible disk cache before using generic fallback metadata. This protects newer model metadata and context limits when the bundled catalog is older or refresh is unavailable.
7. A matching streamed model ETag awaits cache renewal from the [response-event handler](../../../core/src/session/turn.rs); a changed ETag triggers an online refresh. Current renewal reads/parses and then serializes/writes the complete cache each time.

The disk cache, in-memory model catalog, rendered LLM prefix, and server inference cache have different lifetimes. A more compact model cache does not imply fewer LLM tokens: current rendering already chooses one effective instruction source. ETags on inference responses avoid a new model-list fetch when matching; the inspected fetch path does not implement an `If-None-Match`/HTTP-304 catalog protocol.

## C1: throttle matching-ETag renewals

**Recommendation: first patch.** Upstream [PR #35772](https://github.com/openai/codex/pull/35772), commit [`7cde2323f3712999e9ab98b16287e08b7735d52f`](https://github.com/openai/codex/commit/7cde2323f3712999e9ab98b16287e08b7735d52f), explicitly addresses matching ETags arriving on every response. Its original cache change adds a half-TTL freshness check before updating the timestamp and serializing.

In `cache.rs::renew_cache_ttl`, return after loading when the existing cache remains fresh for half of the configured TTL. Both branches use a 300-second TTL, so an initially fresh entry need not be rewritten during its first 150 seconds. Preserve the models, version, and ETag. Retain changed-ETag fetches and ordinary refresh behavior. This small change does not require upstream cache traits or account/originator infrastructure.

The check is after the disk read and JSON parse. For a constructed sequence of 20 matching responses in the first 120 seconds after a fresh write, with no intervening forced fetch, current performs 20 renewal writes and the proposal performs zero; both still perform 20 reads/parses. Later matching responses renew after half the TTL, and periodic online refresh still writes fetched results. This is an operation-count example, not a measured latency result.

Extend [models_cache_ttl.rs](../../../core/tests/suite/models_cache_ttl.rs): a recent matching cache stays byte/timestamp-identical; an older matching cache renews without another `/models` request; changed ETag and incompatible version retain their existing behavior. Confirm the next normal request retains its selected instruction/tool prefix and output replay. Do not change publication ordering or introduce a write-behind worker to save these writes.

## C2: align polling and remove redundant clones

**Recommendation: small independent follow-up.** Upstream [PR #40498](https://github.com/openai/codex/pull/40498), commit [`4ef1d4b89bd419c976b04fefa0fd36844e898340`](https://github.com/openai/codex/commit/4ef1d4b89bd419c976b04fefa0fd36844e898340), changes the interval from 180 to 270 seconds. The steady periodic rate changes from approximately 20 to 13.3 requests/hour, a one-third reduction excluding startup and request duration. The tradeoff is a longer polling-only discovery delay; immediate startup and response-ETag refresh stay available. This is lower periodic work, not a claimed first-token improvement.

Change the one interval constant in the current shared worker. Preserve weak manager ownership, immediate first execution, cancellation of future scheduling, and completion/persistence of an in-flight refresh. Current [commit `efef118f`](https://github.com/zhutao100/codex/commit/efef118f94d32cd6b1ccd5b2e4003ab815b61f00) deliberately kept the worker in core because this TUI is direct ThreadManager-backed; importing upstream's app-server ownership would be unnecessary architecture work.

In `try_load_cache`, move `cache.models` into the merge instead of cloning into an intermediate vector and cloning that vector again. This removes obvious refresh-path allocations. It is not elimination of a per-sample full-catalog copy. Avoid changing fetch/persist publication order just to save another clone.

Reuse existing refresh-worker cancellation and cache-value checks. Use a supplied short test interval or inspect the constant; do not add a 270-second test sleep. C1 and C2 may be delivered separately because one changes renewal I/O and the other changes polling cadence.

## C3: remove the second picker merge

**Recommendation: maintainability cleanup with modest allocation benefit.** Current merges bundled and remote `ModelInfo` in `apply_remote_models`, then merges converted presets with a second `local_models` vector in `build_available_models`. Upstream's [picker construction](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/models-manager/src/manager.rs) converts, sorts, and filters its selected model catalog directly.

Select the authoritative input catalog first, then apply overlays and produce picker presets once. Delete the manager's `local_models` field and the single-use `ModelPreset::merge` implementation only after making non-OpenAI picker fallback explicitly choose bundled candidates. An empty remote-picker vector currently relies on the second merge to recover those entries; removing it without that replacement would change behavior.

Preserve current bundled-plus-remote availability, exact provider binding, prefix metadata matching, API-key filtering, hidden-model overrides, default selection, and synchronous/asynchronous picker equivalence. Upstream's remote-authoritative catalog policy is a separate behavior change, not a dependency. The static preset cache still has other callers and should remain if needed.

Use existing manager tests, especially `picker_and_turn_use_the_catalog_bound_to_each_slug` and `global_overlay_applies_to_unlisted_bundled_models_in_both_pickers`, plus custom-provider and default-picker cases. Value equivalence establishes this cleanup; a live model run is not required.

## C4: separate effort from summary capability and defaults

**Recommendation: focused metadata/protocol alignment, with control correctness stronger than a proven speed claim.** Upstream [PR #32206](https://github.com/openai/codex/pull/32206), [`d2d00b6632dc991aa4471db0529773029cae5d68`](https://github.com/openai/codex/commit/d2d00b6632dc991aa4471db0529773029cae5d68), separates reasoning from the old summary gate. [PR #32290](https://github.com/openai/codex/pull/32290), [`dffe1f02a3c4849478c4f412a69d25af2e6b9359`](https://github.com/openai/codex/commit/dffe1f02a3c4849478c4f412a69d25af2e6b9359), adds summary-parameter support metadata.

Current `SampledReasoning::for_request` uses `supports_reasoning_summaries` to gate the whole reasoning object and its encrypted-reasoning include. Configuration also resolves an unspecified summary to `Auto` before consulting the selected model. Upstream distinguishes effort, summary-parameter support, and the model's default summary. Its Sol/Astra defaults are `none`.

Add only fields actually consumed here: summary-parameter capability and default-summary preference. Preserve the distinction between absent user configuration and an explicit summary selection; otherwise eager `unwrap_or_default()` defeats model defaults. Resolve explicit configuration first, then selected model metadata, then the documented legacy fallback. Send requested/default effort independently of visible-summary support where the provider/model contract permits it; preserve supported custom-provider behavior rather than unconditionally attaching unsupported fields everywhere.

Do not delete old `SampledReasoning::Disabled` receipt semantics. Notes/compaction helpers replay captured omission, effort, and verbosity only on the owning endpoint. A new fresh Astra reviewer resolves its own selected metadata and inherited explicit config; it does not receive the parent's sampled helper receipt. Keep existing review/notes/compaction ownership tests and add request assertions across a catalog refresh, explicit-summary override, unsupported summary parameter, and helper route change.

The user's currently working Sol `max` setting is not shown to be lost; its observed capability permits reasoning. Honoring a no-summary default can avoid unnecessary visible summaries, but the resulting latency/token savings are unmeasured. This work does not need Lite, concurrent summaries, multi-agent v2, or the new provider framework. An explicit `reasoning.context` policy is separate: omission uses the model's API default, so adding `all_turns` cannot be advertised as recovering reasoning that was proven absent.

## C5: consolidate instruction storage only if the whole path simplifies

**Recommendation: conditional follow-up.** Upstream [PR #36787](https://github.com/openai/codex/pull/36787), [`df72fdb415ee7d21b19aaf3d0e8f30101273273d`](https://github.com/openai/codex/commit/df72fdb415ee7d21b19aaf3d0e8f30101273273d), uses `model_messages.instructions_template` as the canonical in-memory instruction source, promotes legacy base text during decode, and retains legacy response serialization for actual older consumers.

The current source contains measurable duplication:

|Source-data observation|Result|
|---|---|
|Current `core/models.json`|402,582 bytes; 10 models.|
|All ten base strings compared with their template strings|Byte-identical; 190,551 raw UTF-8 prompt bytes duplicated.|
|Remove only the duplicate top-level base fields and serialize with identical formatting|209,790 bytes.|
|Difference|192,792 bytes, or 47.89% of that source JSON.|
|Upstream reference catalog|667,893 bytes; 14 models and a different metadata vocabulary, not a like-for-like size baseline.|

The projection used `json.dumps(..., ensure_ascii=False, indent=2) + '\n'`; serializing the unmodified current object first reproduced its original size. The projected file is not loadable by the current schema without a decoding change. This is storage/allocation evidence, not a 47.89% LLM-token or runtime-memory reduction. Current already renders one effective instruction source.

The desired endpoint is one canonical in-memory template and one narrow legacy input adapter, with literal-template handling and exact rendered bytes preserved. Accept legacy base-only, modern template-only, and both-field inputs with defined precedence. Write canonical model values to the disposable cache; retain legacy serialized response fields only for an identified consumer. Do not import `codex-prompts`, Guardian policies, new message sections, or a general migration framework.

Before implementing, settle the existing overlay contract. A current `base_instructions` patch is deliberately lower priority than a template, and `clear_model_messages` can expose it. Global/per-model combinations and legacy personality variables also matter. Blindly making base text an unconditional template alias changes behavior. Either normalize the existing supported cases without new generalized machinery or document a narrow retirement of the redundant surface. If preserving it requires more code than the consolidation removes, defer this package. Saving roughly 193 KB alone does not justify a new compatibility subsystem.

Preserve persisted session instruction bytes/provenance, personality opt-out, explicit `model_instructions_file`, and explicit review-prompt precedence. Canonical cache output can become unreadable to an older binary requiring a top-level base field when both binaries share a version override. Treat that as a deliberate miss/refetch boundary if selected; do not promise offline downgrade compatibility or introduce raw JSON passthrough solely to keep old bytes.

Focused checks cover legacy/template/both inputs; exact effective instructions under normal/none personality; overlay precedence; explicit ordinary/review overrides; cache roundtrip without overlays; resume, real model switch, and the next tool round after review/helper activity. Report storage/code-size changes separately from live latency.

## Known-model coverage and cache ownership

Current's bundled catalog lacks both configured GPT-6.2 Sol and Astra; ordinary remote/cache resolution supplies them when available. A compatible known-model refresh can improve offline or failed-discovery behavior. Refresh only after settling whichever decoding changes it depends on, or explicitly project a fresh compatible catalog into the existing schema. Do not copy the upstream JSON verbatim: it omits the currently required legacy base field and advertises unsupported operational modes.

Preserve server instruction text exactly when refreshing an appropriate catalog; validate the effective tools and instructions together. Metadata that says code mode/Lite/multi-agent v2 does not provide those implementations. New catalog data applies at normal selection boundaries; existing sampled history and persisted base instructions must not be rewritten for freshness.

The current build/discovery version normalization already matches its cache checks. Preserve `CODEX_VERSION_OVERRIDE` behavior. Current [commit `b8be7679`](https://github.com/zhutao100/codex/commit/b8be7679bed74a444234cfc4cc8cf3e76f817449) already shares parsed bundled metadata, and ordinary no-overlay lookup already borrows the catalog. Upstream [#62525](https://github.com/openai/codex/pull/62525) and much of [#55265](https://github.com/openai/codex/pull/55265) are therefore not missing wins.

The stale-compatible-cache lookup from [current `0e655003`](https://github.com/zhutao100/codex/commit/0e655003e75fa23b31c644ac41ac6061f1f3d3fe) is intentional. A future one-time initialization design could replace the on-miss disk lookup, but only with equivalent offline/new-model/provider behavior. Upstream does not supply a universal single-flight default: its refresh mutex belongs to the explicit-provider source, not default OpenAI discovery. Do not add locks, injectable cache traits, originator partitions, OAuth/catalog providers, or subscription machinery as incidental cleanup.

## Additional bounded follow-up outside the compared pin

OpenAI [PR #63533](https://github.com/openai/codex/pull/63533), merged 2026-11-24 as [`1985925638538b75d5c6058ed3c18afcf1fe21cc`](https://github.com/openai/codex/commit/1985925638538b75d5c6058ed3c18afcf1fe21cc), is absent from the pinned `rebase-main`. It captures `x-models-etag` from the WS handshake and emits it once at first generation, preserving it through warmup and avoiding replay of an old handshake ETag after newer response metadata. This is a small possible freshness improvement if the target service uses that header. Evaluate it after C1 using the existing `ModelsEtag` event path; test one delivery per connection, newer metadata precedence, reconnect, and a single resulting catalog fetch. It is not evidence that the compared upstream already does this, and it is not a reason to remove polling.
