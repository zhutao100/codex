# Worthwhile WebSocket backports

This plan extends the [current transport contract](../../features/responses-websocket.md) for the [macOS TUI target](README.md). The largest focused opportunity is reuse of a compatible completed ordinary response chain across U2 or a review-derived main continuation. Two smaller size-limit backports can land independently. None requires Lite, code mode, multi-agent v2, or a new history framework.

## What U2 currently reuses

|Layer|Current|Pinned upstream reference|
|---|---|---|
|Canonical local history|Retained for full requests and recovery.|Retained.|
|Healthy physical WebSocket|Cached across client-session boundaries for matching provider/effective credentials.|Cached as part of a larger session object.|
|Previous full request and completed response ID/output|Discarded at the logical client-session boundary.|Retained in the compatible cached `WebsocketSession`.|
|First U2 wire request|Full input, no previous response ID.|Only the new suffix when full-input prefix and properties match; otherwise full.|
|Turn-routing token|Fresh per turn.|Fresh per turn despite socket/chain retention.|
|Inference KV prefix|A full request may still find a reusable prefix.|Continuation does not itself guarantee a KV hit.|

The current [cross-turn fixture](../../../core/tests/suite/client_websockets.rs) named `responses_websocket_reuses_completed_connection_across_turns` asserts one physical connection for two user turns and no U2 previous-response ID. The [upstream fixture](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/core/tests/suite/client_websockets.rs#L1474-L1564) asserts incremental U2/U3 over one handshake. Therefore a new `ModelClientSession` is not evidence of a new TCP/TLS connection, and a full U2 request is not evidence of zero prefix-cache reuse.

Current [client.rs](../../../core/src/client.rs) deliberately separates these lifetimes. Upstream's [constructor](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/core/src/client.rs#L825-L863) and [Drop](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/core/src/client.rs#L1724-L1730) keep more state. Borrow that lifetime design while retaining the current fork's ownership and history rules.

## Historical basis and existing coverage

|Evidence|What it establishes|
|---|---|
|[PR #10990](https://github.com/openai/codex/pull/10990)|An early proposal to retain connection and response-chain state. It is closed unmerged; do not cite it as the landed change.|
|[PR #12294](https://github.com/openai/codex/pull/12294)|Physical connection pooling; it alone does not establish retained logical continuation.|
|[PR #11258](https://github.com/openai/codex/pull/11258), [`97d0068658a61df999fe545f06c13a69cda19e86`](https://github.com/openai/codex/commit/97d0068658a61df999fe545f06c13a69cda19e86)|The landed warmup change also replaces cached physical connection with cached connection/request/completion state. The diff is the retention reference; the broad warmup implementation is not required here.|
|[PR #27996](https://github.com/openai/codex/pull/27996)|Turn routing belongs to requests rather than connection-lifetime handshake headers.|
|[PR #44489](https://github.com/openai/codex/pull/44489)|Account ownership changes invalidate both connection and incremental response state.|
|[PR #60840](https://github.com/openai/codex/pull/60840), [#60841](https://github.com/openai/codex/pull/60841)|Early oversized-message fallback and advertised-size preflight. Both are ancestors of the pinned upstream revision and absent from current.|

Current already has completed physical pooling ([`575c8035`](https://github.com/zhutao100/codex/commit/575c803502a3e71bf17f4a32c4b12114e3cc054e)), remote-close detection ([`88c81955`](https://github.com/zhutao100/codex/commit/88c81955a3763ef13519e0475f9b02149c2263f3)), credential binding ([`8945bab5`](https://github.com/zhutao100/codex/commit/8945bab5906e0f66dc539c197c58fc4b801770ec)), request-scoped routing ([`ac372a3f`](https://github.com/zhutao100/codex/commit/ac372a3f6d1676eaec3fc47c934adabbb79072ab)), reads/Pongs during blocked uploads ([`5bda9a6c`](https://github.com/zhutao100/codex/commit/5bda9a6ccc74f84204ed4f0755322f49909cdee4)), and cancellation of blocked sockets ([`729790d1`](https://github.com/zhutao100/codex/commit/729790d18e9f21ecbc1e48ad3d53bf8bc8073c0f)). It also already has detailed mismatch reasons, recognized stale-ID recovery, bounded retries, and sticky HTTP fallback. Preserve these; do not count their reimplementation as a new performance gain.

## W1: handle oversized requests before repeated retries

**Recommendation: small transport backport first.** Adapt upstream [#60840](https://github.com/openai/codex/pull/60840), commit `bc3ccba6e1cbf466c29240edb8d1d0fa81638ad7`, and [#60841](https://github.com/openai/codex/pull/60841), commit `ed7ca22bb60ad0e7dbfd3d71687debf6ece91a6b`.

1. Classify close code 1009 before any received text frame as requiring the existing HTTP fallback rather than exhausting repeated WebSocket attempts with the same oversized body.
2. Preserve normal retry/error behavior if any text frame has arrived, including metadata, a rate-limit event, or `response.created`. The criterion is not merely absence of assistant tokens.
3. Read `x-codex-websocket-max-message-bytes` from the handshake response. Check the serialized request's UTF-8 byte length against a valid advertised limit before sending. Missing/invalid limits retain the existing path; do not invent a universal threshold.
4. Use the same full logical request and existing sticky fallback mechanism. Do not truncate history, alter tool pairing, or compact merely to pass the transport limit.

Current fragmentation of large messages does not evade a peer's whole-message limit: the continuation frames still form one text message. This pair is useful after reconnect/full replay and for long histories even if W2 reduces ordinary U2 uploads. Expected gain is avoidance of known-doomed uploads/retries; no user-specific latency magnitude is established.

Extend [websocket_fallback.rs](../../../core/tests/suite/websocket_fallback.rs): early 1009 switches immediately; a one-byte advertised limit produces zero WS generation uploads and one HTTP request; invalid/missing header is ignored; 1009 after a text frame retains existing behavior; other closes remain unchanged. Retain full tool outputs and replay fields in captured HTTP input.

## W2: retain an owner-bound completed chain across turns

**Recommendation: the principal bounded runtime backport.** This is a coherent client-lifetime change with helper integration, not a trivial field copy. Its benefit is lower U2/advisory upload and service preparation work on compatible live connections. It does not remove logical history, promise a billing discount, or speed up local tests or required model reasoning.

### Minimal ownership design

- Extend the existing single ordinary cached entry to retain the physical connection, resolved provider/effective-auth binding, previous full request, and completed response ID/output together. Do not create an unbounded pool indexed by models or purposes.
- Keep current lazy cache acquisition after provider and effective `SocketAuth` resolution. Account/token/provider changes invalidate connection and continuation together. Retain the current effective-credential comparison rather than copying a broader upstream abstraction.
- Create a fresh turn-routing `OnceLock` for every new ordinary client session. Never carry `x-codex-turn-state` merely because the socket and response chain survive.
- Continue reconstructing full canonical projected input. Reuse the current exact property and prior-input-plus-output comparison to choose only the appended suffix. A mismatch selects a full request without a stale ID.
- Return only a healthy completed ordinary chain to the cache. Reconnect, in-flight cancellation, failed upload, incomplete mapping, or abandoned response must not publish a reusable baseline. Reuse existing accepted-history/rollout ownership boundaries; protocol completion alone does not prove task finalization or durable checkpoint success. Do not add a new journal or per-turn fsync requirement for this optimization.
- Do not persist connection-local response IDs for process restart. Local rollout/history stays authoritative for resume and full recovery.

There is a concrete completion-consumption trap in current `websocket_response_finished_for_cache`: `try_recv()` consumes and discards a successful `LastResponse` while deciding whether the physical socket is cacheable. The new cache must retain that completed value or transfer the still-valid completion receiver without losing it. Simply adding request fields beside the current Drop logic would fail to retain the chain.

### Title and other helper ownership

With `auto_rename_thread=true`, [title generation](../../../core/src/thread_name.rs) calls the parent's `new_session_with_provider`, usually using Luna/low. Its distinct prompt/model can replace the shared slot's latest request/response. Keeping Sol's old local baseline while advancing the same socket with a helper is also insufficient: the service's reusable state can change independently.

|Policy|Result|Decision|
|---|---|---|
|Separate one-shot title transport/client|Ordinary connection and chain remain untouched; helper pays its own connection setup.|Preferred bounded option for W2; preserve title model/provider/UI/rollout identity and measure the extra helper setup.|
|Share the socket and deliberately invalidate the ordinary chain|Correct full U2 replay after title work.|Acceptable simpler fallback if helper isolation is not worthwhile, with reduced continuation benefit.|
|Keep an old ordinary ID after helper traffic without invalidation|Local and server continuation can diverge.|Do not implement.|
|General per-model/per-helper connection pool|More possible reuse with greater lifecycle/resource complexity.|Out of scope for this workload.|

The automatic Astra reviewer already has a distinct client and must stay independent. Audit other shared-client callers for notes/compaction/incoming-context work; do not assume every helper is append-compatible. Keep current compaction reset protections until its custom incomplete-helper and recovery cases justify a separate simplification.

### Admission and prefix boundaries

Current compares model, stable base prefix, ordered tools, tool choice, parallel setting, reasoning, store/stream/include fields, service tier, cache key, and text/schema settings. Keep those comparisons. Upstream's tolerance for internal metadata added after completion is not needed unless current introduces the same metadata contract.

An ordinary U2 can become a suffix. An Astra-advised main correction can also become a suffix when its new advisory and anchored frame extend the retained ordinary input/output exactly. Repeated review frames in one consumed scope already preserve their sampled positions. Conversely, consuming a new user revision can invalidate older request-only frames; compaction installs replacement history; model or setting changes alter request properties. Those cases require full replay. Do not retain stale review scope to force a delta.

The [existing completion-review WS fixture](../../../core/tests/suite/client_websockets.rs) expects a full first correction followed by incremental tool rounds. Update that expectation only for a demonstrated compatible ordinary chain, and add the divergent-scope case that must remain full. Preserve [request-prefix](../../features/post_turn_completion_review/request_prefix.md), [budget-accounting](../../features/post_turn_completion_review/budget_accounting.md), and [output-replay](../../features/responses-output-replay.md) behavior.

### Recovery is already present

Current specifically recognizes wrapped `previous_response_not_found` and connection-lifetime errors. Its retry path drops the socket/chain and sends full surviving input, with sticky HTTP fallback after the existing retry budget. Preserve that path and add a stale-U2 case. Do not broaden all 400 errors or strings mentioning an invalid response into blind retries.

The [official WebSocket guide](https://developers.openai.com/api/docs/guides/websocket-mode) supports ordinary between-turn continuation. With `store:false`, an uncached response has no persisted fallback; reconnect/full input remains necessary. A connection-local cache can disappear while the durable client thread remains valid. That is why W2 retains full history and ownership checks rather than treating a response ID as a checkpoint.

## Focused W2 fixtures

|Case|Required observation|
|---|---|
|Completed U1, then compatible U2/U3|One handshake; suffix-only new input and preceding response ID; fresh routing state each turn.|
|Remote close during idle|New handshake and full surviving input; no stale ID.|
|Recognized missing previous response|Bounded reconnect/full retry; no repeated stale-ID loop or discarded local tool observations.|
|Account/token/provider change|Reject old socket and chain; new routing owner and full input.|
|Changed model, effort, base, tool order, schema, tier, or include list|Full request; later compatible rounds can increment again.|
|Title helper completes before U2 or overlaps review/main work|Chosen helper ownership is enforced; no ordinary-slot overwrite or stale Sol ID; bounded connections and cancellation cleanup.|
|Clean Astra review followed by U2|Reviewer remains independent; ordinary continuation eligibility follows the actual main prefix.|
|Advice, repair, and another review|Append-only frames remain stable; compatible first correction may be incremental; tool rounds stay incremental.|
|New consumed user scope after review frames|Remove invalid frames by existing contract; mismatch leads to full replay.|
|Pause/cancel/incomplete stream, failed rollout ownership, compaction|No unfinished/invalid baseline returned; recover from surviving history.|
|Restart/resume|Full reconstruction without persisted response IDs; opaque replay preserved.|
|HTTP fallback already active, then ordinary/helper Drop and another user turn|Remain on HTTP; returning cached state cannot reactivate WebSocket use.|

Use existing local-server suites and localhost-aware guards. Assert request content, handshake counts, routing state, and completed output ownership. These checks establish client behavior, not hosted cache hits or latency percentages. Update the implemented transport contract only after the backport lands.

## W3: prewarm only when it overlaps useful idle time

Connection-only preconnect and a `generate:false` request are distinct mechanisms. The latter prepares known request state but adds a service request and a response ID; it must coordinate with current settings, accepted history, cancellation, and error recovery. Do not import all of #11258's warmup machinery merely to retain completed U1 state.

Measure after W2. An opportunistic preconnect during TUI startup or user composition may hide setup. An awaited warmup inserted immediately before every real request can add latency, especially when the invocation already supplies the prompt. Keep ordinary work able to proceed when warmup is slow or fails; do not make it an additional blocking prerequisite. No default prewarm change is selected by this plan.

## W4: idle liveness is a separate measured decision

Both pinned implementations negotiate per-message deflate and respond to server Pings; neither inspected Responses path schedules proactive client Ping/keepalive. Current's completed-pump detection handles an observed EOF/error, but cannot detect a TCP flow that remains pending while a middlebox silently drops traffic. This is not evidence that the user's macOS path has that failure.

### Idle reports and what they establish

|Report|Evidence classification and consequence|
|---|---|
|[#33163](https://github.com/openai/codex/issues/33163)|Reported stale pooled-socket detection after network loss; current already has closed-pump detection. Preserve its regression.|
|[#42787](https://github.com/openai/codex/issues/42787)|Reporter observed invalid response handles and proposed universal turn-boundary reset. That proposed policy is not the API's general between-turn contract. Test ownership and stale-ID recovery instead of accepting either universal reuse or universal reset.|
|[#58830](https://github.com/openai/codex/issues/58830)|Reported roughly 300-second stalls after idle behind a specific EC2/stateful-network setup. Its packet/timing observations are not measurements on macOS or this fork.|

If an actual target capture shows silent idle reuse stalls, compare a bounded pre-use liveness check or aged-socket replacement with passive reuse. Consider active keepalive only if the improvement justifies background wakeups, battery/traffic, timers, and ownership. Preserve the long inference timeout; lowering it globally also affects legitimate quiet reasoning. Any first-event deadline must distinguish absent response acceptance from a valid long-running response. These are prospective experiments, not backports of a fix already present in the pinned upstream.

## Keep the change bounded

Do not add stream multiplexing, retained steering/drain protocols, runtime-auth frameworks, external compaction-reset removal, or a new COW history architecture to W1/W2. Current history snapshots and request copies can be profiled separately at realistic long contexts; current already caches token estimates, so copying is not proof of repeated full retokenization. Reduce duplicate copies only if measured, preserving projection/admission ownership.

The expected W2 result is precise: eligible U2 and main repair requests transmit a suffix and can reuse connection-local preparation. A full request after a helper, changed scope, idle disconnect, or incompatible settings remains a correct outcome. The [evaluation plan](evaluation.md) measures this separately from inference prefix reuse and total reviewed-task quality.
