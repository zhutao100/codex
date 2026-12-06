# Effective model metadata and the generated cache

This comparison uses the [pinned customized branches and configuration](README.md). The two `model_info.rs` files construct fallback descriptors and apply configuration overrides. They do not, by themselves, describe the effective Sol/Astra agent. Selected catalog metadata, configuration, feature gates, tool registration, and request construction determine that behavior together.

The supplied current-client cache was inspected locally: 515,971 bytes, 12 model records, `client_version = "0.170.0"`, and `fetched_at = "2026-12-06T02:23:56.741960Z"`. Its SHA-256 is `1623f7520fc6263b9e3d2de95d2af9a06441961fb17e7839382f345bf0e27fac`. Only metadata findings are recorded here; the complete cache and instruction text are not republished. The timestamp can represent TTL renewal as well as an actual download. This is evidence of this client's persisted snapshot, not a capture of the original HTTP response or a guarantee about a later service response.

## How a selected model acquires its effective settings

Current initializes from a process-wide parsed bundled catalog. OpenAI discovery replaces matching bundled slugs and appends new server slugs in memory. Lookup uses the longest matching slug prefix, with a narrowly scoped namespaced-suffix retry; it applies configured overlays and final configuration overrides. A missing OpenAI slug also consults a version-compatible disk cache, even when stale, before constructing fallback metadata. Non-OpenAI model bindings use their own bundled/overlay path. The explicitly configured model name remains selected; the picker default does not replace it. See [current manager](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/core/src/models_manager/manager.rs) and [bundled catalog loader](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/core/src/models_manager/model_presets.rs).

Current's bundled catalog contains neither `gpt-6.2-sol` nor `gpt-6.2-astra`; the inspected cache supplies both. Upstream's bundle contains both. Consequently, editing the generic fallback would not change the user's ordinary successfully resolved Sol/Astra requests. A compatible catalog refresh has a clearer offline benefit. Upstream also has a different authority policy: an eligible visible remote catalog can replace fallback availability entirely, whereas current always merges bundled entries. That policy is separate from simplifying picker construction. See the [current bundle](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/core/models.json), [upstream bundle](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/models-manager/models.json), and [upstream catalog publication](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/models-manager/src/manager.rs).

## Generic fallback differences

These values apply when catalog resolution fails. Sources are [current fallback/overrides](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/core/src/models_manager/model_info.rs) and [upstream fallback/overrides](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/models-manager/src/model_info.rs).

|Field or behavior|Current fallback|Upstream fallback|Practical effect|
|---|---|---|---|
|Reasoning effort|Medium; low/medium/high advertised.|Same.|Explicit supported configuration takes precedence.|
|Reasoning summary|Old `supports_reasoning_summaries = true`; config defaults to Auto.|Separate summary-parameter capability; model default Auto.|Upstream separates reasoning effort from summary support.|
|Shell metadata|`shell_command`.|`unified_exec`.|Current macOS normally still selects unified execution through its default feature gate.|
|Verbosity|Supported; low default.|Unsupported; no default.|Unknown-model requests differ; known Sol/Astra support low verbosity in both inspected sources.|
|Context and maximum|163,840 context; no maximum.|163,840 context and maximum.|Upstream caps an explicit context override for an unknown model at 163,840.|
|Automatic compaction|109,226 tokens, explicitly set.|Same fallback value.|Separate from the general 90% derivation used when metadata omits the threshold.|
|Tool truncation|10,000 bytes.|10,000 bytes.|Known Sol/Astra instead advertise 10,000 tokens.|
|Instructions|Legacy base string, no template.|Canonical template containing the fallback prompt.|Representation differs; actual prompt text must be compared independently.|
|Other common settings|Freeform patch; 95% effective context; text/image inputs.|Same.|These are not missing upstream capabilities.|

Upstream additionally clamps an explicitly supplied automatic-compaction threshold to 90% of resolved context; current accepts that threshold as supplied. The user's configuration sets neither a context override nor a compaction threshold, so this distinction does not change the computed budgets below. See the two [current](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/protocol/src/openai_models.rs) and [upstream](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/protocol/src/openai_models.rs) `ModelInfo` methods.

## Resolved Sol/Astra metadata and actual execution

The following values were read from the current cache. Upstream's pinned bundle agrees on the corresponding numeric fields, effort menu, verbosity, patch format, and truncation policy. These are different catalog snapshots, so agreement does not establish identical endpoint payloads.

|Setting|Sol|Astra|
|---|---|---|
|Catalog default effort|Low.|Low.|
|Advertised effort choices|Low, medium, high, xhigh, max, ultra.|Same.|
|User's effective effort|`max`.|Fresh reviewer inherits `max`.|
|Context window|500,000.|272,000.|
|Maximum configurable context|872,000.|872,000.|
|95% usable context budget|475,000.|258,400.|
|Derived 90% compaction threshold|450,000.|244,800.|
|Tool-output policy|10,000 tokens.|10,000 tokens.|
|Verbosity / patch / inputs|Low / freeform / text and image.|Same.|
|Persisted shell metadata|`shell_command`.|`shell_command`.|
|Persisted Lite selection|`true`.|`true`.|

Neither cached model supplies `auto_compact_token_limit`; the 90% values follow the current protocol method. The 95% usable budget is computed separately in [turn context](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/core/src/session/turn_context.rs). A maximum of 872,000 is an override ceiling, not the selected context size. Compaction is also a deliberate history boundary; the threshold alone does not prove when a live task will compact.

On macOS, current enables `UnifiedExec` by default. Its tool configuration checks shell availability and then that feature before using the catalog's shell spelling. Both cached models therefore ordinarily expose `exec_command` and `write_stdin`, not only `shell_command`. The configured live search adds hosted `web_search` with external access enabled. A string in `experimental_supported_tools` only has effect if current registers its implementation: advertising `multi_agent_v2_in_code_mode`, for example, does not install that subsystem. See [feature defaults](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/core/src/features.rs) and [tool construction](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/core/src/tools/spec.rs).

|Metadata group|Effect in this comparison|Scope for alignment|
|---|---|---|
|Instructions, effort, context, truncation, verbosity|Directly affect ordinary model inputs, reasoning controls, and history retention.|Core behavior; preserve exact effective instructions and explicit overrides.|
|Summary capability/default|Current cached support is true, so `max` is sent with default Auto summary. Upstream Sol/Astra default to none and omit the summary parameter.|Focused protocol improvement in C4.|
|`use_responses_lite`|Current retains it for context/accounting classification but does not select a Lite transport. Upstream implements Lite request shapes, including developer tool items and `reasoning.context = all_turns`.|Substantial execution-mode feature, not a field-only alignment.|
|`tool_mode`, `multi_agent_version`, effort-update support|Upstream Sol/Astra advertise code-mode-only, v2, and effort updates. Current's schema does not consume those fields.|Optional backport scope; consequential to core execution once implemented.|
|Search/image details, service tiers, Guardian, plugin/apps guidance|Upstream adds independent capabilities, policies, or UX metadata with their own runtime gates.|Evaluate only for a concrete target requirement.|

Upstream's model-selected tool mode takes precedence over feature defaults; `code_mode_only` requires its runtime. Its Lite request builder also suppresses the ordinary top-level parallel-tool flag while JS can orchestrate concurrency internally. Copying these fields into current cannot reproduce the behavior. Conversely, deleting current's retained Lite field would affect accounting and is not a free cleanup. See [current request controls](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/core/src/client.rs), [current measured-context ownership](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/core/src/session/mod.rs), [upstream tool-mode resolution](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/core/src/tools/mod.rs), and [upstream request builder](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/core/src/client.rs).

## How `models_cache.json` is generated

Current uses `$CODEX_HOME/models_cache.json`, ordinarily `~/.codex/models_cache.json`. Its lifecycle follows the [manager](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/core/src/models_manager/manager.rs), [models endpoint](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/codex-api/src/endpoint/models.rs), and [file cache](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/core/src/models_manager/cache.rs):

1. Start with bundled metadata. For the OpenAI catalog, `OnlineIfUncached` uses a fresh compatible cache, otherwise fetches, and can fall back to compatible stale data after failure. `Offline` permits stale compatible data. `Online` forces a fetch. Current fetches only with ChatGPT authentication; API-key/unauthenticated operation can load compatible data through the offline/cache-first paths.
2. Request `GET models?client_version=<normalized compiled version>` with a five-second timeout. Read the response ETag and deserialize the body as `ModelsResponse`, obtaining typed `Vec<ModelInfo>`.
3. Merge that vector with bundled records and publish the merged in-memory catalog, then update the in-memory ETag.
4. Persist the original decoded server vector, without adding bundled fallback entries, in a new envelope containing `fetched_at`, `etag`, and `client_version`. Serialize it with `serde_json::to_vec_pretty` and write the file. Failure to save is logged; published metadata remains usable.
5. Apply overlay/configuration adjustments when resolving models. These adjustments and generic fallback descriptors are not written into the endpoint snapshot.
6. A matching inference-response ETag renews `fetched_at` by reading, parsing, serializing, and rewriting the cache. A changed ETag requests refresh. The TUI also starts an immediate online refresh and repeats after 180 seconds following completion. The TTL is 300 seconds.

Thus, the client materially determines file contents. Unknown object fields are dropped by typed deserialization; known omitted fields can acquire serde defaults, while `skip_serializing_if` suppresses some empty values. For example, current defaults absent `effective_context_window_percent` to 95 and absent modalities to text/image. This is distinct from calling the generic `model_info_from_slug` constructor: required fields such as current's `base_instructions` must decode successfully; the fallback constructor does not repair every incomplete server record. Both branches' schemas can also reject unsupported enum values. The original server payload cannot be reconstructed from this cache alone. See the pinned [current schema](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/protocol/src/openai_models.rs).

Upstream still persists a typed endpoint snapshot, but stores it before publishing the selected in-memory catalog, validates provider/auth identity, loads only fresh compatible file entries, and throttles matching-ETag writes at half the TTL. Its default polling interval is 270 seconds. Its canonical instruction representation and extra consumed fields also change serialization. The recovered current cache has no identity, so upstream's manager treats it as an unscoped miss even if its legacy instruction adapter can decode the models. Conversely, an upstream canonical cache may lack the base field required by current. Equal version strings therefore do not establish cross-branch cache compatibility. See [upstream manager](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/models-manager/src/manager.rs), [cache](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/models-manager/src/cache.rs), and the scoped [C1/C2/C5 plans](model-catalog.md).

## Source-build version and resulting priorities

Both compared customized branches now prefer compile-time `CODEX_VERSION_OVERRIDE`, falling back to compiled `CARGO_PKG_VERSION`. They strip prerelease/build suffixes and use the same normalized value for discovery and cache compatibility. Upstream's workspace fallback remains `0.0.0`; setting `CODEX_VERSION_OVERRIDE=0.170.0` when compiling already addresses that discovery-version problem. Changing an environment variable only after compilation does not change the embedded value. See [current version constant](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/version/src/lib.rs), [current normalization](https://github.com/zhutao100/codex/blob/9fa77893f60ec3af430fda20847d38faa55bef2a/codex-rs/core/src/models_manager/mod.rs), and [upstream's explicit version contract](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/docs/model_client_version.md).

The evidence supports the existing [small-work sequence](README.md#recommended-sequence): throttle avoidable writes, reduce polling/copies, simplify picker projection, and separate summary metadata from effort. Preserve stale-cache recovery and rendered instruction provenance. Add configured models to a compatible bundle when justified. Treat canonicalization and new execution modes as separate decisions with their own behavioral costs; raw JSON retention or broad feature imports are not prerequisites for an accurate, maintainable model cache.
