# Responses WebSocket transport

Read this when changing request construction, client lifetime, retry/fallback, or compaction/continuation transport state. [Pause and continue](pause-continue.md), [history replay](history-replay.md), and [review request prefixes](post_turn_completion_review/request_prefix.md) define the history the transport must carry.

## Activation and wire contract

`responses_transport = "auto"` (default) uses WebSockets only when the selected provider declares `supports_websockets`. Set `responses_transport = "http"` globally or in the active profile for HTTP/SSE only. An SSE fixture also disables WebSockets. The session retains its existing fallback state; selecting transport does not change `wire_api`. The [configuration migration](feature-controls.md) preserves explicitly configured legacy opt-outs.

The outbound operation is `response.create`. Requests are serialized directly to the wire string; there is no `response.append` or `response.processed` path. Complete local history remains available for full requests and HTTP fallback.

Both HTTP and WebSocket full requests put nonempty base instructions in the first `input` item, a `developer` message, not in top-level `instructions`. Its `msg_` ID is derived from the thread and exact text: retry and resume reproduce it; a fork or changed text gets a different ID. This makes reusable instructions [eligible for prompt caching](https://developers.openai.com/api/docs/guides/prompt-caching), not a guaranteed hit. The prefix is request-only: do not append it to history, count it twice in budgets, or send it in a continuation delta. Streaming compaction uses the same prefix; the separate legacy `responses/compact` endpoint retains its own `instructions` field.

## Incremental requests

A completed response permits the next request on the same connection to send `previous_response_id` plus only new input. Within a turn, use the immediately preceding completed response. Across turns, use only a chain released by the ordinary task finalizer. Both cases require all of the following:

- The prior response ID is nonempty and the stream mapper supplied a completed response.
- The current full input begins with the prior full request input followed by the exact output items returned by that response.
- The base instruction prefix and request properties match: model, tools, tool choice, parallel-tool setting, reasoning, storage, streaming, included fields, service tier, prompt cache key, and text/output-schema settings.

The comparison walks the borrowed prior input and output, then clones only the suffix for the delta. An empty delta is allowed. `client_metadata` and `generate` are excluded from the property comparison; ordinary generation leaves `generate` unset. See [output replay](responses-output-replay.md) for full-request fidelity and continuation/removal diagnostics.

If any condition fails, send a full `response.create` with no previous response ID. Do not infer eligibility from matching user text, token counts, or the presence of a cached socket. Server prompt caching and transport continuation are separate: an appended prompt can reuse a token prefix even when this client deliberately starts a new logical chain.

## State ownership

|State|Lifetime and rule|
|---|---|
|Local conversation history|Session-owned; required for restart and full requests.|
|Physical socket|May be cached between client sessions only for the same provider and effective handshake credentials (auth mode, bearer token, and account ID). A closed socket, account switch, or token rotation requires a new handshake.|
|Last full request and completed response ID/output|One ordinary chain may travel with the socket. A terminal sample is staged on the owning task and published only after history flush and task acceptance. Changes to provider or effective credentials invalidate the socket and chain together. A shared HTTP request also retires the pooled chain, including when visiting an HTTP-only provider and later returning to the old one. Never persist these IDs.|
|`x-codex-turn-state`|Capture from response headers/metadata and send through request-scoped `response.create.client_metadata`. Neither a new turn nor a credential change within a turn inherits the prior routing token.|
|HTTP fallback selection|Shared by the session, pinned through retries of a logical request. A naming helper respects that selection; its own fallback does not disable the ordinary transport.|

Create a fresh `ModelClientSession` and routing token for every logical turn. Reuse it for that turn's sampling and retries. Ordinary U2 and a review-derived repair may reuse the accepted connection and chain when their full projection extends the previous input and output. Ordinary `/continue` after pause or interruption and restart reconstruct full requests. The title uses a one-shot socket with the same request identity; an independent completion reviewer has its own client. Neither can replace the ordinary chain.

## Lifecycle and fallback

|Event|Required behavior|
|---|---|
|Normal completed response|Permit same-turn incremental requests. Cache a cross-turn chain only after terminal ordinary work is accepted; a successful tool round or helper response is not enough.|
|Pause/cancel while response is in flight, or mapper ends without completion|Dropping the response consumer interrupts a blocked upload or receive and retires the socket; it does not wait for an idle timeout. `/continue` starts a new client session and sends full surviving history.|
|Pause after protocol completion during local processing|A healthy socket may survive; its logical request/response chain still does not cross into `/continue`.|
|Successful compaction|Clear the logical chain; keep the socket only if its last response completed. The replacement becomes the next full request.|
|History rewrite or changed request properties|Fail incremental eligibility and send full input.|
|HTTP 426 during upgrade|Switch to HTTP for the rest of the session.|
|Advertised message limit exceeded, or close 1009 before any received text frame|Switch directly to HTTP without spending the WebSocket retry budget. Replay the complete logical request. A title retries on its one-shot client without changing the main chain or transport.|
|Retryable stream errors exhaust provider retry budget|Switch once to HTTP and reset retries.|
|Connection lifetime-limit error|Treat as retryable, discard the closed connection, and reconnect.|
|Wrapped `previous_response_not_found`|Use the normal stream retry budget; resend complete surviving input without the stale ID. Other invalid requests remain terminal.|

Size and retry-exhaustion fallback start a five-minute monotonic cooldown, extended by a longer server delay on the triggering error. Only the start of ordinary work or foreground streaming compaction reconsiders an expired deadline. Notes, titles and retries cannot lift or renew it. Recovery requires a fresh handshake and full surviving input without `previous_response_id`; a connection staged before recovery cannot be returned to the new pool. Only a later compatible request can use a suffix.

A connection is cacheable only when no request is outstanding or its completion receiver yields a finished response. Both an empty receiver and a closed receiver without a result are non-cacheable. The mapper's exact completed output moves with the baseline; probing completion must not discard it. An unaccepted or failed rollout owner cannot publish a chain. Transport continuation is an optimization, not a durability or inference-cache receipt.

An upgrade's catalog ETag is delivered once for the socket's first generating request. Ordinary sampling and both streaming compaction collectors apply it through the same provider-gated catalog refresh. Later response metadata can announce a newer tag without the earlier hint being replayed. A new handshake can supply a fresh hint. See [catalog refresh](model-catalog.md#discoverycache-version).

The [socket pump](../../codex-api/src/endpoint/responses_websocket/pump.rs) reads during blocked writes and flushes automatic Pongs while idle. Small requests can use negotiated per-message deflate. Requests larger than 1 MiB use bounded, uncompressed continuation frames that form one text message. Upload read-ahead is bounded; if an upload started and then failed, already-received peer responses are processed before a local write error. A failed send retires the socket. Replies received before a request starts cannot complete that request.

The handshake's `x-codex-websocket-max-message-bytes` is optional. Compare a valid positive limit with the serialized UTF-8 `response.create` byte length before upload or committing a [proposed review frame](post_turn_completion_review/request_prefix.md#accounting). Fragmentation does not change the whole-message limit. A later close 1009 follows ordinary retry behavior after any text frame (including metadata or rate-limit updates).

## Known configuration limits

The connect timeout is a fixed 10 seconds in `core/src/client.rs`; provider configuration does not expose `websocket_connect_timeout_ms`. The secure-WebSocket call passes no custom TLS connector, and there is no shared custom-CA environment policy for HTTP and WebSockets. If custom-CA support is needed, implement one shared certificate/provider policy for both transports and test the same chain against each; HTTP success alone does not establish secure-WebSocket compatibility.

There is no generation warmup or proactive idle keepalive. The pump handles Pings and detects observed closure, but cannot promptly detect a silently dropped idle flow. Consider idle recovery only after reproducing that failure on the target route, and preconnect only when it can overlap useful idle time without blocking ordinary work.

## Performance evaluation

Record full versus suffix bytes, handshake count, retries and reported cached and uncached tokens separately. Use equivalent history, model, effort, tools, provider and review policy. Compare first main answer and settled reviewed-task time separately; title setup is its own request. Loopback tests establish wire behavior; only paired live runs can establish hosted cache usage, latency or quality gains.

## Implementation and checks

|Concern|Entry point|
|---|---|
|Eligibility, state cache, recovery|[`core/src/client.rs`](../../core/src/client.rs): `retry_websocket_at_request_start`, `prepare_websocket_request`, `get_incremental_items`, `response_create_properties_mismatch`, `reset_after_compaction`, `ModelClientSession::drop`|
|Wire types and connection I/O|[`codex-api/src/common.rs`](../../codex-api/src/common.rs), [`responses_websocket.rs`](../../codex-api/src/endpoint/responses_websocket.rs)|
|Shared event semantics|[`codex-api/src/sse/responses.rs`](../../codex-api/src/sse/responses.rs)|
|Retry budget and cancellation|[`core/src/session/turn.rs`](../../core/src/session/turn.rs), [`core/src/client_common.rs`](../../core/src/client_common.rs)|

[`client_websockets.rs`](../../core/tests/suite/client_websockets.rs) checks compatible U2/U3 suffixes, fresh turn routing, review repair and new-scope replay, stale-ID and idle reconnect, pause/continue, compaction, restart, and provider isolation across both transports. [`completion_review_tests.rs`](../../core/src/session/completion_review_tests.rs) checks that a refused capture cannot publish a staged chain. [`auto_rename_thread.rs`](../../core/tests/suite/auto_rename_thread.rs) exercises title and reviewer ownership. [`websocket_fallback.rs`](../../core/tests/suite/websocket_fallback.rs) covers full-history replay, isolated title fallback, upgrade failure, retry exhaustion, and cooldown expiry during HTTP retry. Use the localhost-capable test guard; a skipped fixture is not transport coverage. These tests establish wire behavior and lifecycle, not live-service latency or cache-hit rates.
