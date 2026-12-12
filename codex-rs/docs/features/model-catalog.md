# Model catalog and discovery

## Contract

[The bundled catalog](../../core/models.json) supplies fallback model metadata, including instructions, reasoning levels, tools, visibility and context limits. The process parses it once; picker presets and offline turns read the same immutable entries instead of deserializing the catalog on a turn worker's stack. Presets are sorted by priority; the first picker-visible model is the default. A remote refresh modifies only the manager's own copy.

An overlay-selected provider owns discovery from the first turn. Only a turn served by OpenAI can refresh its catalog on a response ETag. The picker chooses each candidate from the same provider catalog as the runtime, then applies overlays and builds presets once. A model bound to another provider uses bundled/overlay visibility and input modalities even when OpenAI has a cached entry for the same slug. Conversely, a model explicitly bound to OpenAI can use the bundled-plus-remote catalog when the configured default is another provider.

A global overlay patch also applies to bundled models that have no per-model entry, including when the default provider is not OpenAI. A text-only global modality setting therefore disables image input consistently in both picker paths and in turns.

Persist the model and personality opt-out state with catalog-rendered base instructions. Reuse the saved bytes for the same selection; an actual change selects the appropriate catalog text. Explicit configuration and final-instruction overrides retain precedence. Historical text without catalog provenance stays pinned; matching text alone is not proof of origin.

An explicit `model_reasoning_summary` (including `auto` or `none`) wins over the selected model's default. A full `UserTurn` without `summary` clears an earlier explicit preference and uses the model default; omission in a partial `OverrideTurnContext` leaves the preference unchanged. If older metadata has no default, use `auto`.

Modern `/models` records omit both summary capability fields when the parameter is supported. An explicit modern value wins; otherwise an explicit legacy `false` stays false. If support is disabled, omit the summary even with an explicit preference. OpenAI models that advertise effort through the catalog or an overlay can still send effort and request encrypted reasoning without visible summaries. An uncatalogued model with summary support disabled gets no synthetic effort defaults or choices; an unrelated metadata overlay does not change that. Other providers retain their legacy reasoning gate. A catalog refresh replaces any cached capability normalized by an older decoder.

Only [catalog fields](../../protocol/src/openai_models.rs) tolerate unknown effort strings. Network and disk decoding discard unsupported selectors such as `persistent` and leave an unsupported default unset; configuration and requests still use strict fixed efforts. Malformed records reject the refresh. Diagnostics report the error category, location and response size, not the catalog or rejected value. `audio` is capability metadata only; it does not add an input item or tool. Missing modalities still mean text and image.

The TUI selects models without effort choices immediately. If filtering leaves fixed efforts but no default, the picker offers **Model default** (no override) even when only one fixed effort survives. It never promotes the first surviving effort to default. The picker, shortcut and rate-limit switch distinguish omission from an explicitly advertised `none`. A full `UserTurn` with no effort clears a configured override; `UserInput` retains it.

On the same [checkpoint route](session-work-notes.md#fit-and-prefix-reuse), helpers restore sampled reasoning effort, summary and verbosity, including omission, across catalog and configuration refreshes. Select these overrides for the authenticated send, not by changing the turn's model capabilities. A rebind, live login change to a different endpoint or missing owner uses the selected model's native controls. Destination work uses its current settings. Independent reviews resolve their own model metadata and inherit the explicit summary preference, not the parent's sampled controls.

- Thread naming selects the dedicated model in [thread naming](../../core/src/thread_name.rs), with low reasoning effort and title-only instructions. If that model is unavailable or hidden, it falls back through configured/default model selection and then the current model.
- [Explorer selection](../../core/src/agent/role.rs) and [rate-limit switching](../../tui/src/chatwidget/rate_limits.rs) have their own selectors. Keep them compatible with the catalog when updating models; do not assume they share naming's fallback logic.
- Removing a bundled entry changes discovery/pickers, not the ability to configure a custom provider's explicit model identifier. Retain valid tests of custom identifiers.
- Preserve prompt strings and metadata exactly during a catalog refresh. Migration notices belong to model metadata; do not duplicate retirement dates in documentation.

## Discovery/cache version

Only the selected `openai` provider identity participates in remote discovery; fetching requires ChatGPT authentication. API-key and unauthenticated sessions may read a compatible local cache but do not fetch it. Other providers use bundled/fallback metadata and their explicit overlay; they do not inherit the OpenAI account's remote catalog or renew its ETag.

[Model discovery](../../core/src/models_manager/manager.rs) uses the compiled `CODEX_VERSION_OVERRIDE`, or `CARGO_PKG_VERSION` when unset. [Version normalization](../../core/src/models_manager/mod.rs) removes prerelease and build metadata: `1.2.3-alpha.4+build.5` becomes `1.2.3`.

The [Git build switch](../../build.rs) `GIT_VERSION_OVERRIDE_CARGO_PKG_VERSION` affects the package version displayed by `codex --version`. That label can differ from the shared version used for discovery, the user agent and the TUI. Check `client_version` in a fresh cache rather than inferring catalog compatibility from the CLI label.

Use this same normalized version in the `/models` query, persisted `models_cache.json` and compatibility checks. A mismatched cache is ignored and refreshed normally; no manual migration is needed. Runtime environment changes do not alter a compiled version. TTL and ETag behavior are independent of version normalization.

The disk TTL is five minutes. A changed response ETag triggers refresh; a matching one reads and validates the cache but rewrites its timestamp only after half the TTL. Renewal does not change the server snapshot or extend a different ETag or client version. Each WebSocket handshake contributes one hint on its first generation. Later response metadata can announce a new ETag; the old handshake hint is not repeated on subsequent requests.

The direct TUI's worker refreshes immediately, then waits 270 seconds after each refresh. Stopping the worker cancels future refreshes, not publication or persistence of an in-flight fetch. Cache-first lookup and stale compatible lookup on an unknown OpenAI slug remain independent of polling.

## Disk snapshot

[`models_cache.json`](../../core/src/models_manager/cache.rs) contains the parsed remote `models` array plus `fetched_at`, `client_version` and the response ETag when supplied. It does not store bundled-only records, a default or selected model marker, or local overlays. The manager seeds from the bundle, replaces matching slugs with remote records and appends new slugs. Picker filtering and default selection by priority happen after that merge; a configured model selects a slug without pinning its metadata.

The disk writer uses JSON with two-space indentation. It omits a per-model `base_instructions` only when it exactly matches `model_messages.instructions_template`; a distinct fallback is still observable when an overlay clears the template. A repeated template is written as a zero-based index into the original `models` array, pointing to its first occurrence. Loading resolves these references and restores any omitted base from the raw template before merging or applying overlays. Nothing is reconstructed from bundled prompt text.

Existing caches with inline instructions or single-line JSON remain readable and are written in the indented, deduplicated format on a successful refresh or ETag TTL renewal. Disk references are private to this build; older or upstream binaries may reject them and refresh their own cache. Neither `/models` nor bundled `models.json` uses disk references.

## Refresh procedure

The bundle covers GPT-6.2 Sol and Astra and GPT-6.3 Astra for explicit selection without discovery. Offline default selection remains GPT-6.1 Sol. Project newer profiles onto supported fields: preserve the canonical instruction template as both template and legacy base, retain fixed efforts and context limits, and omit unregistered tools. `use_responses_lite` informs [history accounting](../../core/src/context_manager/history.rs); it does not select a Lite transport or Code Mode.

The GPT-6.2 templates include guidance to batch searches with `functions.exec` and `Promise.allSettled`. This build exposes direct tools, not that JavaScript tool. Offline selection preserves the catalog text and request settings; it does not make every directive in the template actionable.

1. Extract only the `models` array from a server-populated cache into the bundled `{"models": [...]}` object. Resolve references before filtering or sorting the records, and restore omitted bases. Leave cache timestamps, ETags and local state out of the catalog.
2. Project records to the supported schema before bundling. Preserve supported metadata and exact instruction text; inspect structured summaries rather than dumping full prompts. Keep base and template distinct until their consolidation can preserve [overlay fallback](model-overlay.md#effective-instructions) without a parallel compatibility path.
3. Update affected selectors, examples and snapshots; remove unused retired prompt assets. Check [custom model overlays](model-overlay.md) when changing metadata/instruction resolution.
4. Check offline presets, discovery/cache behavior, naming requests and the affected picker/app-server model-list tests.

To expand either disk layout for step 1:

```jq
.models as $models | {models: [$models[] |
  if (.model_messages.instructions_template | type) == "number" then
    .model_messages.instructions_template = $models[.model_messages.instructions_template].model_messages.instructions_template
  else . end |
  if has("base_instructions") then . else .base_instructions = .model_messages.instructions_template end
]}
```

## Test entry points

|Contract|Source/tests|
|---|---|
|Catalog conversion and one picker default|[Model presets](../../core/src/models_manager/model_presets.rs)|
|Compile-time version and suffix removal|[Version tests](../../core/src/models_manager/version_tests.rs)|
|Indented, deduplicated disk format, legacy cache read and lossless renewal|[Disk cache tests](../../core/src/models_manager/cache.rs)|
|Query/cache version, ETag renewal and summary defaults|[Cache TTL suite](../../core/tests/suite/models_cache_ttl.rs)|
|ETag refresh, same-socket reuse and reconnect|[Response ETag suite](../../core/tests/suite/models_etag_responses.rs)|
|Naming selection and private request instructions|[Auto-rename suite](../../core/tests/suite/auto_rename_thread.rs)|
|Offline profiles, instructions and direct tools|[Remote model suite](../../core/tests/suite/remote_models.rs)|
|RPC model metadata and pagination|[App-server model list](../../app-server/tests/suite/v2/model_list.rs)|

Use [scoped validation](../development.md#scoped-validation). To check a compile-time override, rebuild the focused version/cache tests with a prerelease-plus-build value such as `CODEX_VERSION_OVERRIDE=1.2.3-alpha.4+build.5`.
