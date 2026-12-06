# Model catalog and discovery

## Contract

[The bundled catalog](../../core/models.json) supplies fallback model metadata, including instructions, reasoning levels, tools, visibility and context limits. The process parses it once; picker presets and offline turns read the same immutable entries instead of deserializing the catalog on a turn worker's stack. Presets are sorted by priority; the first picker-visible model is the default. A remote refresh modifies only the manager's own copy.

An overlay-selected provider owns discovery from the first turn. Only a turn served by OpenAI can refresh its catalog on a response ETag. The picker chooses each candidate from the same provider catalog as the runtime, then applies overlays and builds presets once. A model bound to another provider uses bundled/overlay visibility and input modalities even when OpenAI has a cached entry for the same slug. Conversely, a model explicitly bound to OpenAI can use the bundled-plus-remote catalog when the configured default is another provider.

A global overlay patch also applies to bundled models that have no per-model entry, including when the default provider is not OpenAI. A text-only global modality setting therefore disables image input consistently in both picker paths and in turns.

Persist the model and personality opt-out state with catalog-rendered base instructions. Reuse the saved bytes for the same selection; an actual change selects the appropriate catalog text. Explicit configuration and final-instruction overrides retain precedence. Historical text without catalog provenance stays pinned; matching text alone is not proof of origin.

An explicit `model_reasoning_summary` (including `auto` or `none`) wins over the selected model's default. If older metadata has no default, use `auto`. A model that does not support the summary parameter omits it even with an explicit preference. OpenAI models that advertise reasoning effort can still send effort and request encrypted reasoning without visible summaries; other providers retain their legacy reasoning gate.

On the same [checkpoint route](session-work-notes.md#fit-and-prefix-reuse), helpers restore sampled reasoning effort, summary and verbosity, including omission, across catalog and configuration refreshes. Select these overrides for the authenticated send, not by changing the turn's model capabilities. A rebind, live login change to a different endpoint or missing owner uses the selected model's native controls. Destination work uses its current settings. Independent reviews resolve their own model metadata and inherit the explicit summary preference, not the parent's sampled controls.

- Thread naming selects the dedicated model in [thread naming](../../core/src/thread_name.rs), with low reasoning effort and title-only instructions. If that model is unavailable or hidden, it falls back through configured/default model selection and then the current model.
- [Explorer selection](../../core/src/agent/role.rs) and [rate-limit switching](../../tui/src/chatwidget/rate_limits.rs) have their own selectors. Keep them compatible with the catalog when updating models; do not assume they share naming's fallback logic.
- Removing a bundled entry changes discovery/pickers, not the ability to configure a custom provider's explicit model identifier. Retain valid tests of custom identifiers.
- Preserve prompt strings and metadata exactly during a catalog refresh. Migration notices belong to model metadata; do not duplicate retirement dates in documentation.

## Discovery/cache version

Only the selected `openai` provider identity participates in remote discovery; fetching requires ChatGPT authentication. API-key and unauthenticated sessions may read a compatible local cache but do not fetch it. Other providers use bundled/fallback metadata and their explicit overlay; they do not inherit the OpenAI account's remote catalog or renew its ETag.

[Model discovery](../../core/src/models_manager/manager.rs) uses the compiled `CODEX_VERSION_OVERRIDE`, or `CARGO_PKG_VERSION` when unset. [Version normalization](../../core/src/models_manager/mod.rs) removes prerelease and build metadata: `1.2.3-alpha.4+build.5` becomes `1.2.3`.

Use this same normalized version in the `/models` query, persisted `models_cache.json` and compatibility checks. A mismatched cache is ignored and refreshed normally; no manual migration is needed. Runtime environment changes do not alter a compiled version. TTL and ETag behavior are independent of version normalization.

The disk TTL is five minutes. A changed response ETag triggers refresh; a matching one reads and validates the cache but rewrites its timestamp only after half the TTL. Renewal does not change the server snapshot or extend a different ETag or client version.

The direct TUI's worker refreshes immediately, then waits 270 seconds after each refresh. Stopping the worker cancels future refreshes, not publication or persistence of an in-flight fetch. Cache-first lookup and stale compatible lookup on an unknown OpenAI slug remain independent of polling.

## Refresh procedure

The bundle covers GPT-6.2 Sol and Astra for explicit selection without discovery. It preserves their instruction templates as both template and legacy base, and retains context and reasoning metadata; it does not select code mode, a Lite transport, or unregistered tools. Offline default selection remains GPT-6.1 Sol.

1. Extract only the `models` array from a server-populated cache into the bundled `{"models": [...]}` object. Leave cache timestamps, ETags and local state out of the catalog.
2. Project records to the supported schema before bundling. Preserve supported metadata and exact instruction text; inspect structured summaries rather than dumping full prompts. Keep base and template distinct until their consolidation can preserve [overlay fallback](model-overlay.md#effective-instructions) without a parallel compatibility path.
3. Update affected selectors, examples and snapshots; remove unused retired prompt assets. Check [custom model overlays](model-overlay.md) when changing metadata/instruction resolution.
4. Check offline presets, discovery/cache behavior, naming requests and the affected picker/app-server model-list tests.

## Test entry points

|Contract|Source/tests|
|---|---|
|Catalog conversion and one picker default|[Model presets](../../core/src/models_manager/model_presets.rs)|
|Compile-time version and suffix removal|[Version tests](../../core/src/models_manager/version_tests.rs)|
|Query/cache version, ETag renewal and reuse|[Cache TTL suite](../../core/tests/suite/models_cache_ttl.rs)|
|Naming selection and private request instructions|[Auto-rename suite](../../core/tests/suite/auto_rename_thread.rs)|
|Offline profiles, instructions and direct tools|[Remote model suite](../../core/tests/suite/remote_models.rs)|
|RPC model metadata and pagination|[App-server model list](../../app-server/tests/suite/v2/model_list.rs)|

Use [scoped validation](../development.md#scoped-validation). To check a compile-time override, rebuild the focused version/cache tests with a prerelease-plus-build value such as `CODEX_VERSION_OVERRIDE=1.2.3-alpha.4+build.5`.
