# Catalog compatibility and GPT-6.3 Astra

Status: proposed. Complete catalog compatibility before adding the bundled Astra profile. Preserve the selected main model, reviewer effort, instruction overrides, and existing request protocol.

## Why this work is needed

[Upstream commit 219674a3](https://github.com/zhutao100/codex/commit/219674a394f68f29af6b2a10225c5bd176c9b74c) adds `gpt-6.3-astra` with an `audio` modality, a `persistent` effort option, and minimum client version `0.177.0`. The current [metadata types](../../../protocol/src/openai_models.rs) accept only text/image modalities and a fixed effort enum without `persistent`. [ModelsClient::list_models](../../../codex-api/src/endpoint/models.rs) decodes the complete catalog as one `ModelsResponse`; an unsupported value in one row can reject all rows, including metadata for a selected Sol model.

This is a source-established compatibility failure if the returned catalog contains those values. The live account catalog and model-quality impact have not been measured. Refresh failure can retain cached or bundled metadata through [ModelsManager](../../../core/src/models_manager/manager.rs), so the failure does not imply that every generation stops. Validation must distinguish catalog decoding, fixture request behavior, and live model behavior.

A build advertising `CODEX_VERSION_OVERRIDE=0.177.1` can request metadata intended for a recent client. The version does not implement that client's modalities, reasoning modes, or tool interface. Existing [compile-time version handling](../../../version/src/lib.rs) and [discovery/cache normalization](../../../core/src/models_manager/mod.rs) already supply the needed version identity; no new version override or normalization backport is required.

## P0: Accept catalog metadata without enabling new execution modes

### Audio metadata

Add `InputModality::Audio` to the shared metadata type so a model's advertised audio capability can be decoded and cached. Audit consumers and generated schemas affected by that enum. Keep existing text/image behavior and image-membership checks intact. This change does not add an audio content variant, microphone handling, attachment ingestion, media estimation, or an audio tool. Model capability metadata alone must not enable a runtime path that has not been implemented.

### Effort presets and defaults

Use narrowly scoped deserialization at the `ModelInfo` catalog-field boundary to distinguish known fixed efforts from unimplemented selector strings:

- Preserve every effort the current client already implements, including exact `max` selection and the existing `ultra` behavior.
- Remove unimplemented selector values such as `persistent` from `supported_reasoning_levels` before they reach the picker.
- Resolve an unimplemented remote `default_reasoning_level` to no default. Do not invent a replacement effort or reinterpret it as the highest known level.
- Keep malformed structures, non-string effort values, and missing required fields as decode errors. A future selector string is different from a malformed record.
- Keep the runtime/config `ReasoningEffort` enum strict. This metadata adaptation must not make `model_reasoning_effort = "persistent"` accepted.

Carry an absent default through model-switch consumers as absence. `ModelPreset::from` currently projects it to the `ReasoningEffort::None` sentinel; the ordinary picker distinguishes that sentinel with [preset_effort_override](../../../tui/src/chatwidget/model_popups.rs), but [the rate-limit switch prompt](../../../tui/src/chatwidget/rate_limits.rs) writes the preset value directly. Reuse the existing omission-aware helper there so filtering an unsupported default cannot introduce an explicit `none` effort unless the model advertises it.

Share the field-level rules between fresh network decoding and `ModelInfo` construction during cache loading. Keep the current [compact cache](../../../core/src/models_manager/cache.rs) representation, template reference validation, omitted-base reconstruction, version matching, and ETag behavior. A second raw catalog representation or a general extensible runtime enum is unnecessary for this change.

Upstream's [effort resolver](https://github.com/zhutao100/codex/blob/c238be037a64bbdcb90b4227e865b792de66f639/codex-rs/protocol/src/openai_models/reasoning_effort.rs) translates its local `Persistent` selection to the Codex request value `disabled`; [6b9b9fd8](https://github.com/zhutao100/codex/commit/6b9b9fd8dde5d4432704643fe18f72e7d931f053) adds corresponding turn-budget controls. That internal mapping is not a public API instruction. The [public GPT-6.3 Astra documentation](https://developers.openai.com/api/docs/models/gpt-6.3-astra) describes fixed efforts and persistent reasoning separately. A future persistent-mode proposal must define request semantics, ongoing work, stopping, budgets, and recovery together. Adding one enum variant is insufficient.

### Bounded decode diagnostics

Adapt the small diagnostic behavior from upstream [ModelsClient::list_models](https://github.com/zhutao100/codex/blob/c238be037a64bbdcb90b4227e865b792de66f639/codex-rs/codex-api/src/endpoint/models.rs): report the decode error category, location, and response length instead of including the complete catalog body. Retain enough context to diagnose the rejected field without logging instruction templates. Do not import unrelated provider or catalog-URL abstractions.

### Owners and acceptance

|Owner|Required change|
|---|---|
|`protocol/src/openai_models.rs`|Audio metadata and catalog-only effort normalization|
|`codex-api/src/endpoint/models.rs`|Bounded decoding diagnostics and raw-response fixtures|
|`core/src/models_manager/cache.rs`|Exercise the shared normalization through both supported disk forms|
|Model picker, rate-limit switch actions and generated protocol/config schemas|Preserve absent defaults and only implemented effort choices; regenerate affected schemas|

Require these focused cases before the catalog patch is accepted:

1. Decode one full catalog containing Sol and Astra, with Astra advertising both `audio` and `persistent`. Retain both model rows and all supported fixed efforts, including `max`.
2. Decode an unimplemented default effort without substituting another effort. Verify an explicitly configured known effort still determines the request; ordinary selection and rate-limit switching must not turn absent defaults into explicit `none` unless advertised.
3. Reject malformed preset records and non-string values. Preserve an existing usable catalog after a failed refresh.
4. Round-trip the normalized models through the current compact cache and load the legacy cache representation. Preserve instruction bytes, reference validation, version matching, and ETags.
5. Verify `persistent` is absent from the picker and remains rejected in strict config parsing. Confirm audio metadata creates no audio input or tool surface.
6. Trigger a decoder failure using a distinctive instruction string and assert that the error excludes that string and the raw body.

Use the existing protocol tests, [remote-model fixtures](../../../core/tests/suite/remote_models.rs), [cache fixtures](../../../core/tests/suite/models_cache_ttl.rs), and endpoint tests. Regenerate only affected public schemas; do not add an unrelated workspace test requirement.

## P1: Bundle an adapted Astra profile

After P0, add the relevant Astra metadata from `219674a3` to [core/models.json](../../../core/models.json). Keep current default-model policy and the explicitly selected main Sol. The upstream commit also changes provider catalogs and default priorities; those changes are outside this plan.

An explicitly configured unknown slug can already reach the server through [generic fallback metadata](../../../core/src/models_manager/model_info.rs). Bundling Astra improves the accuracy of offline/fallback summary behavior, tool-output truncation, context limits, and metadata-dependent accounting. Preserve the published profile's fixed-effort support, default summary, context and maximum-context values, and accurate modality metadata while applying P0's execution-support rules.

Do not paste the upstream source row verbatim. Its canonical instructions live in `model_messages.instructions_template`, while current `ModelInfo` still requires `base_instructions`. Upstream's [ModelsResponse serializer](https://github.com/zhutao100/codex/blob/c238be037a64bbdcb90b4227e865b792de66f639/codex-rs/protocol/src/openai_models.rs) reconstructs the legacy base field for older wire consumers. Adapt the bundled row to the current representation, including its base text, and exclude unsupported selector modes. A missing field in upstream source JSON does not establish that the server omits it on the wire.

Retain `use_responses_lite` as accurate metadata: current [history accounting](../../../core/src/context_manager/history.rs) uses it when interpreting measured reasoning coverage. It does not switch ordinary requests to Responses Lite. Likewise, importing catalog metadata does not implement upstream's `code_mode_only` tool interface. Leave broader Lite, code-mode, and reasoning-context changes to a separately justified proposal.

Preserve [model-overlay precedence](../../../core/src/models_manager/overlay.rs), including deliberately configured context limits and the final instruction override. Catalog defaults must not replace explicit settings. Preserve the custom reviewer prompt supplied by [configure_review_delegate_config](../../../core/src/tasks/review.rs) and existing [review effort resolution](../../../core/src/config/mod.rs). The main `xhigh` and reviewer `max` configuration already has implementation and fixture coverage; it needs regression verification, not another configuration feature.

### Acceptance

- A clean offline home resolves Astra from the bundle with accurate metadata, rather than generic fallback; an explicit main Sol remains selected.
- Remote metadata still takes precedence over the bundle, followed by deliberate overlays and config overrides.
- Bundled instructions decode correctly and hydrate identically through the compact cache. Existing main-instruction and reviewer-prompt precedence remains intact.
- Extend [completion-review](../../../core/tests/suite/completion_review.rs) and [review](../../../core/tests/suite/review.rs) fixtures to select Astra and verify main `xhigh`, reviewer `max`, and unchanged review permissions and prompt ownership.
- On the target macOS setup, capture a bounded text/tool/review interaction using the selected models and actual catalog. Verify the requested models and efforts are used and the reviewer completes its existing contract. Report model-quality and latency observations separately from deterministic fixture results.

## Staging and completion

Land P0 as a focused compatibility change with its tests, then P1 as an adapted metadata change. Keep full audio execution, persistent mode, provider expansion, default-model migration, and a wholesale Lite/code-mode runtime outside both patches. When implemented, move the durable compatibility contract into the owning feature documentation and remove completed plan content.
