# Runtime rationale and performance boundaries

This analysis applies to the [target and source pins](README.md#target-and-evidence-boundary). Decisions are based on the implementation and historical intent; expected workload effects are inferences unless explicitly identified as measurements.

## Compare equivalent completed work

For this user, total time includes main Sol work, independent Astra review, any advised repair and subsequent reviews, and relevant helper work. Upstream does not implement the current automatic completion-review feature. Its earlier completion of an unreviewed task would not measure equivalent work. Report time to the first main answer and time to the final settled workflow separately.

A useful accounting model is:

```text
T_task = model/API round time + tool dependency critical path
       + client/IPC/catalog work + review/rework critical path

model/API round time = transport + service preparation
                     + uncached prefill + generation/reasoning
```

Overlapping stages should be counted on the critical path, not blindly added. A code cell improves time when eliminated inference boundaries and smaller useful observations outweigh extra code generation, runtime/IPC, discovery, and recovery. A larger cached-token percentage can accompany a larger total prompt; report absolute cached and uncached tokens too. WebSocket deltas reduce transmission and service processing but do not eliminate construction of canonical client history or imply that only the delta enters model context. [OpenAI's agent-loop article](https://openai.com/index/unrolling-the-codex-agent-loop/) and [WebSocket engineering article](https://openai.com/index/speeding-up-agentic-workflows-with-websockets/) explain these separate stages.

## Why upstream introduced code execution

|History|Established initiative|Relevance to this branch|
|---|---|---|
|[PR #13418](https://github.com/openai/codex/pull/13418), `da616136ccff31142b159e97da67705bf0ab7555`|An experimental isolated code mode narrower than the earlier Node REPL.|Execution semantics and tool composition were part of the design, beyond speed.|
|[PR #14167](https://github.com/openai/codex/pull/14167), `710682598d20c8a51d41b99a4d709b3a7b827115`|Expose enabled tool metadata and a JS tool bridge.|Generated programs can call heterogeneous tools directly.|
|[PR #15276](https://github.com/openai/codex/pull/15276), `e4eedd6170580d5b06fb539635a78f261a6b7369`|Replace an external Node runner with in-process Rust-owned V8 and measure setup overhead.|Historical optimization evidence; this is not the current standalone-host implementation.|
|[PR #17287](https://github.com/openai/codex/pull/17287), `9c6d0386220071f3fd313c819c8eb3a8c54b6dec`|Defer nested MCP/app descriptions that still made the exec declaration large.|Few outer tool names alone do not guarantee a small prompt.|
|[PR #30111](https://github.com/openai/codex/pull/30111), [#30112](https://github.com/openai/codex/pull/30112), [#36217](https://github.com/openai/codex/pull/36217)|Move to a supervised standalone host and remove embedded fallback.|Deployment, process ownership, callbacks, cancellation, and recovery become part of the runtime.|
|[PR #62476](https://github.com/openai/codex/pull/62476), `336dc645fbaf00b3f0b56f598aa872b244f687b5`|Remove legacy framed stdio; retain gRPC over stdio.|The pinned design is neither a Node subprocess per call nor the original in-process V8 version.|
|[PR #61845](https://github.com/openai/codex/pull/61845), [#61846](https://github.com/openai/codex/pull/61846)|Build JS tool/catalog objects lazily and avoid resending unchanged IPC catalogs.|The abstraction has costs that upstream subsequently optimized.|

At the upstream pin, [core's host client](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/core/src/code_mode_host.rs) lazily reuses a process-owned connection to `codex-code-mode-host` over local gRPC+stdio. [V8 initialization](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/code-mode-runtime/src/v8_init.rs) is process-wide, but [each exec](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/code-mode-runtime/src/runtime/mod.rs#L75-L185) creates a runtime thread and fresh isolate/context. Serializable stored values are explicit; arbitrary JS bindings are not a persistent general REPL. `code_mode_prewarm` defaults false at this pin.

A scoped source census of the four code-mode crates and `core/src/tools/code_mode` counted 129 Rust files and 33,107 physical lines including tests and runtime UI support. This excludes shared integration/build code and is not a minimal backport diff, binary-size measurement, or RSS estimate. It indicates a substantial subsystem compared with the catalog and transport packages proposed here.

There is also a concrete source-build obligation: `cargo build --release --bin codex` alone does not produce the separate [`codex-code-mode-host` binary](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/code-mode-host/Cargo.toml#L7-L9). The [runtime selection](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/core/src/tools/code_mode/mod.rs#L116-L125) fails closed when selected CodeMode/CodeModeOnly cannot start its host; direct mode has a separate fallback policy. A partial backport that changes model metadata but omits host packaging would not supply the expected execution mode.

### Historical timings

The author of PR #15276 reported mean cold in-process exec times of 1.03–1.14 ms, warm means of 0.473–0.575 ms, and fresh-process maximum-RSS deltas around 8.05–8.34 MiB across 0/32/128 tools, using 30 samples and 25 warm iterations. The excerpt does not establish the target hardware/platform. These numbers predate standalone host/gRPC and exclude model/API, shell/search, TUI, and review time. They establish that isolate setup need not take seconds; they do not predict current macOS end-to-end gains.

### Where code mode earns its cost

|Workload|Potential gain|Efficient current baseline and remaining cost|
|---|---|---|
|Many independent local reads|Parallel nested calls and one outer result.|Current already supports parallel-safe `exec_command`; a shell/Python invocation can batch reads.|
|Deterministic dependent operations across apps/MCP|Loops, branches, and data transfer without intermediate model sampling.|This is the strongest differentiated use case; local-only pipelines already fit shell/Python.|
|Large intermediate results|Filter or pass data to another tool before emitting it.|The model still needs sufficient evidence; emitting the whole object forfeits most context savings.|
|Large heterogeneous catalogs|Discover only needed declarations.|The small fixed toolset here offers less opportunity; exec descriptions still contain runtime instructions and nested schemas.|
|One shell call per code cell|No inference boundary removed.|Adds JS tokens, isolate/IPC work, and another failure surface around the same shell execution.|
|Steps requiring fresh model judgment|May simplify surrounding orchestration.|The next inference is still necessary; code cannot remove the reasoning dependency.|
|Long jobs|Can wait and compose follow-ups locally.|Current already has retained process sessions and opt-in job-completion observation; avoid comparing against needless model-driven short polling.|

Current's [tool registration](../../../core/src/tools/spec.rs) marks ordinary exec parallel-safe, and [parallel dispatch](../../../core/src/tools/parallel.rs) distinguishes shared and exclusive execution. Do not benchmark an artificially serialized current baseline. Cloudflare's [Code Mode guidance](https://developers.cloudflare.com/agents/tools/codemode/) likewise distinguishes small fixed toolsets from composed/discovered workflows. [Cloudflare's original article](https://blog.cloudflare.com/code-mode/) and [Anthropic's MCP code-execution article](https://www.anthropic.com/research/code-execution-with-mcp) explain intermediate-data and catalog savings; their dramatic large-catalog examples are not performance estimates for this fork.

## Why client-executed web.run exists

[PR #26490](https://github.com/openai/codex/pull/26490), merge `ffe90cb5c37d4cf6ccfa9de0126a5ff61cb959e5`, states that Responses Lite does not execute hosted tools and therefore needs Codex-owned standalone web/image executors. [PR #26719](https://github.com/openai/codex/pull/26719), merge `ed6e5cf919fdb8b388eb5643669dc175f26188cb`, exposes standalone search to code mode after the endpoint began returning plaintext that JS could consume. These are direct evidence of compatibility and composition initiatives, not a benchmark showing faster individual searches.

The upstream [handler](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/ext/web-search/src/tool.rs#L110-L173) still calls remote authenticated `POST alpha/search`. Local execution refers to client orchestration, not a local index or offline crawler. Its [context projection](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/ext/web-search/src/history.rs#L10-L27) sends the last two user text messages and bounded assistant text, not the whole tool transcript. Details learned only from a shell result must be carried in the generated search command if needed.

|Path|Useful properties|Costs and qualifications|
|---|---|---|
|Current hosted `web_search`|Server can search and continue within one Responses request; compact client-visible search metadata.|Internal retrieval evidence is not a local text result; its later replay cannot be reconstructed from the query alone.|
|Upstream standalone `web.run`|Explicit result text, client-side filtering/composition, search/local parallelism, Lite compatibility.|Another client service call and observation/continuation boundary when used serially; endpoint/auth/routing, errors, output limits, and UI mapping need implementation.|

[PR #25702](https://github.com/openai/codex/pull/25702) removed a serial restriction once the endpoint supported parallel requests. [PR #58147](https://github.com/openai/codex/pull/58147) made search failures bounded tool observations instead of fatal turns. These changes show integration responsibilities. Fewer visible bytes in current history do not prove a smaller server prompt, and plaintext output upstream does not by itself prove lower latency.

Retain hosted search for this plan. A standalone direct function could be evaluated without JS if a real mixed-tool workload needs it, but that is a separate endpoint/executor experiment. Enabling Lite alone would break the intended hosted-tool contract.

## Automatic review and helper costs

The current [review workflow](../../features/post_turn_completion_review/README.md) creates a fresh reviewer for each candidate. It receives consumed user scope and selected answer texts, then inspects artifacts; it does not inherit the main reasoning/tool transcript or the main Sol connection. [Review configuration](../../../core/src/tasks/post_turn_completion_review.rs) selects Astra here and preserves the requested `max` effort; actual reasoning serialization still follows the selected model's capability gate. Model switches also resolve model-specific context limits rather than blindly retaining Sol's limits.

With a clean review, no extra synthesis answer is required. Advice can cause main repair plus another review without a round cap. Thus quality-driven rework and reviewer inference can outweigh millisecond catalog/JS changes. A branch comparison must preserve that policy, and any later effort policy experiment must report defects caught and false-positive rework as well as speed.

Each reviewer has its own client/thread/cache key. A different key alone does not prove a KV-cache miss. The supplied read-only temp options also create fresh UUID-named writable temp roots, exposed in an early permissions developer message. That is a concrete source of prefix variation across independent reviewers. Keep the isolation contract; neither stable shared temp directories nor lower reviewer effort is justified solely by a desired cache ratio.

The main review-follow-up path already appends advice and uses [anchored request-only frames](../../features/post_turn_completion_review/request_prefix.md). Do not move those frames to a growing tail or rewrite older frames. Consuming a new user revision can legitimately invalidate earlier review framing, so some U2 requests must remain full even after W2.

Automatic naming is different: [thread_name.rs](../../../core/src/thread_name.rs) uses a Luna helper through the parent's client pool. That is relevant to cross-turn continuation ownership; see [W2](websocket.md#w2-retain-an-owner-bound-completed-chain-across-turns). It is not part of the Sol conversation, and its transport activity must not silently replace Sol's reusable baseline.

## Prefix principles that apply without the large backports

- Keep effective instruction bytes, ordered tool schemas, sampled controls, and opaque output stable after sampling. Fresh metadata is not permission to re-render earlier input.
- Treat history append-only within a valid context window. Explicit compaction, real instruction/model changes, and consumed user revisions may replace that window; preserve correctness rather than stale cache eligibility.
- Keep inference KV reuse, connection-local rendered-context reuse, append-only tool declarations, and host-internal catalog revisions conceptually separate.
- Ordinary `IncrementalTools` is enabled in the upstream pin, but granular `IncrementalExecTools` from [PR #60163](https://github.com/openai/codex/pull/60163) is disabled by default. Do not infer default granular nested-tool stability from the presence of that implementation.
- Current already prepends stable developer base instructions and preserves ordinary-output replay. Do not move stable instructions to a per-request tail as a blanket optimization. Current [GPT-6.2 caching guidance](https://developers.openai.com/api/docs/guides/prompt-caching) places top-level `instructions` after `input`; the byte/rendering contract remains model-specific.

## Reports and retrieval limits

Historical reports [#28168](https://github.com/openai/codex/issues/28168) and [#41145](https://github.com/openai/codex/issues/41145) describe standalone-tool namespace and Darwin/custom-provider availability failures. They motivate tool-availability/deployment checks, not a failure-rate estimate for this configuration. WS reports are scoped in the [transport plan](websocket.md#idle-reports-and-what-they-establish).

GitHub HTML retrieval failed for PRs #15276 and #61846; the REST API returned their full records. The Markdown endpoint for OpenAI's prefix guide had failed in the preceding investigation; its [canonical HTML page](https://developers.openai.com/api/docs/guides/keep-prefix-unchanged) is accessible. No required source or PR remained unavailable. Exact private GPT-6.2 prompt rendering and ordinary `output.encrypted_content` expansion were not established; neither is necessary to justify the bounded changes here.
