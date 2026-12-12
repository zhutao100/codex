# Selective runtime backports

Status: proposed; implementation and validation remain pending. These changes preserve the existing [transport ownership contract](../../features/responses-websocket.md#state-ownership), completion-review admission, retained command output and ordered model history.

## P1: Recover WebSockets after transient HTTP fallback

Reference: [`9b2441946e7c0d44ac800893a2aeea5a4c4e4a92`](https://github.com/zhutao100/codex/commit/9b2441946e7c0d44ac800893a2aeea5a4c4e4a92), “Retry Responses WebSockets after an HTTP fallback cooldown.” Adapt its transport policy without importing startup prewarm, Guardian integration, extension infrastructure or a different agent loop.

### Problem and expected benefit

[`ModelClientState`](../../../core/src/client.rs) stores `http_fallback_cause` in a `OnceLock`. `disable_websockets`, `switch_to_http` and `store_cached_websocket_connection` keep a shared fallback active for the remaining session. The existing `websocket_fallback_is_sticky_across_turns` test in [websocket_fallback.rs](../../../core/tests/suite/websocket_fallback.rs) checks that behavior. A transient failure can therefore leave a recovered, long-running TUI session sending full requests over HTTP.

The proposed change restores the opportunity for incremental WebSocket uploads after recovery. It does not itself guarantee hosted prefix-cache hits or a particular latency improvement. Durable history remains sufficient for full replay.

### Implementation boundary

Replace the permanent fallback slot with a small reason-aware state owned by the existing client. Distinguish session-long disablement from a monotonic retry deadline. Keep provider capability checks, explicitly selected HTTP transport, fixture behavior and current authentication recovery unchanged; only causes already eligible for transport fallback receive the new recovery policy.

|Condition|Proposed behavior|
|---|---|
|HTTP 426 rejects the WebSocket upgrade|Disable WebSockets for the rest of this session.|
|Retryable failures exhaust the provider budget, or the request exceeds the WebSocket message limit|Use HTTP for the current logical request; make WebSockets eligible after five minutes.|
|Current error carries a later server retry delay|Preserve that later deadline instead of retrying after only five minutes.|
|A new ordinary sampling request or foreground compaction starts after the deadline|Attempt a fresh WebSocket connection using complete surviving input.|
|An HTTP attempt or retry crosses the deadline|Finish that logical request on HTTP; do not restart its WebSocket retry loop.|
|A recovered request succeeds and accepted ordinary work completes|Allow subsequent compatible requests to recover normal delta continuation.|

The current error types represent some server advice as a duration rather than upstream's typed deadline. Convert available advice to a monotonic deadline once when fallback activates; absence of an applicable hint uses the five-minute cooldown. Do not extend a deadline repeatedly while retrying the same HTTP request.

Put the recovery decision outside the retry loop in [`run_sampling_request`](../../../core/src/session/turn.rs) and the applicable foreground compaction entry points in [compact.rs](../../../core/src/compact.rs) and [compact_remote_v2.rs](../../../core/src/compact_remote_v2.rs). Gate ordinary sampling by its existing purpose so an unrelated helper does not recover or publish the parent's transport. There is no need to add upstream's background-compaction scheduler or request-phase framework.

Clear both cached physical connections and logical continuation when recovery begins. The first recovered request must have full input and no stale `previous_response_id`; keep opaque output replay data and ordered tools/settings intact. Preserve the distinction between a completed response and accepted ordinary work: `take_completed_ordinary_websocket` still hands the chain to its task owner, and only the existing acceptance path releases it for another turn.

Keep `new_one_shot_session` and `WebsocketOwner::OneShot` isolation, including automatic titles. A title failure must not disable the main transport or clear its chain, and its completion must not become the parent's continuation. A cached connection returned by an older owner must not repopulate the cache after recovery. First use existing task ownership and the client lock to make this check explicit; add a local generation value only if a demonstrated concurrent return cannot be excluded by those owners. Do not introduce a general epoch framework.

Update the [fallback contract](../../features/responses-websocket.md#lifecycle-and-fallback) and cache-trace reasons together with implementation. Report permanent fallback, cooldown and recovered full send distinctly, while retaining full-versus-incremental request diagnostics.

### Focused validation

Extend [websocket_fallback.rs](../../../core/tests/suite/websocket_fallback.rs), [client_websockets.rs](../../../core/tests/suite/client_websockets.rs) and the client unit tests using a controlled clock:

- A transient failure remains on HTTP before expiry; expiry permits a fresh WebSocket only at the next eligible request. A long HTTP retry crossing expiry stays on HTTP.
- HTTP 426 remains permanent. A later server retry deadline postpones recovery. Repeated retries do not move the same deadline forward indefinitely.
- Recovery sends complete logical input without the old response ID. A subsequent accepted ordinary turn can send only its suffix, with identical prior items and settings.
- Oversized full replay falls back without losing input or repeatedly probing within the same request. A later eligible request may retry once under the same cooldown policy.
- Automatic title failure and completion leave the main connection and continuation unchanged. A delayed owner return cannot restore a pre-recovery connection.
- Pause/continue, successful compaction, changed provider/auth/model and interrupted output retain their existing invalidation rules. A review/helper completion cannot release an ordinary cross-turn chain.

Reuse the existing localhost-aware transport guards and scoped test wrapper. Fixtures establish request and ownership behavior; only paired live runs can establish cache use and latency. For a live comparison, record full/suffix bytes, handshakes and retry time separately from reported cached tokens and time to the settled reviewed result.

## P2: Move shell discovery off the async startup worker

Reference: [`598c854530a0eb0a874e8406eaab86af0f7c62a4`](https://github.com/zhutao100/codex/commit/598c854530a0eb0a874e8406eaab86af0f7c62a4).

[`Session::new`](../../../core/src/session/session.rs) synchronously calls `shell::default_user_shell()` before shell snapshot setup. Execute that existing resolver with `tokio::task::spawn_blocking` and await its result, preserving the selected executable, startup error propagation and snapshot initialization order. This is a small ownership change with no new setting or shell-selection policy.

Verify selected shell and snapshot behavior with focused startup coverage. The expected gain is avoiding synchronous discovery I/O on a Tokio worker. Measure startup separately before claiming a shorter elapsed startup time. Do not combine this change with upstream's same-type shell substitution: an explicitly requested different executable path must continue to select that executable.

## P2: Borrow unified-exec fallback output

Reference: [`d74f993b3b4b8f1b0d42063142dc038c83f0817d`](https://github.com/zhutao100/codex/commit/d74f993b3b4b8f1b0d42063142dc038c83f0817d).

[`process_manager.rs`](../../../core/src/unified_exec/process_manager.rs) clones the formatted output passed to `emit_exec_end_for_unified_exec`. Change that fallback parameter and [`resolve_aggregated_output`](../../../core/src/unified_exec/async_watcher.rs) to borrow `&str`, creating owned text only when the transcript is empty. Update the background watcher call consistently.

Retain the existing completion-event fields and contents, including `stdout`, `stderr`, `aggregated_output` and formatted output. The reference commit's aggregate-only representation is outside this plan. Keep retained output capture and receipts, preview truncation, durable job outcomes and `read_exec_output` unchanged. Under `--yolo`, the existing `SandboxType::None` shortcut already skips denial heuristics; do not claim the reference commit's zero-exit shortcut as an additional gain for that path.

Use [unified_exec.rs](../../../core/tests/suite/unified_exec.rs) and the watcher unit tests to compare completed events and tool output for immediate exit, background completion, empty-transcript fallback, non-UTF8 bytes and truncated previews with retained output. Confirm that command completion still delivers one outcome and the retained receipt retrieves the same bytes. The expected improvement is one avoidable fallback-string allocation/copy per applicable completion; the complete task latency remains unmeasured.

## Preserve current context behavior

Do not import [`9b04ebb9`](https://github.com/zhutao100/codex/commit/9b04ebb905d6774c86919479957717e61e03d994)'s immediate post-compaction steering drain. The current [steering barrier](../../features/steering-and-queue.md#core-contract) deliberately keeps uninstalled input out until the first ordinary response completes, preserving task ownership through live execution and restart. Likewise, [`history.rs`](../../../core/src/context_manager/history.rs) already caches projection-aware item costs and totals; the newer reference's scalar token cache is not missing functionality. COW history storage and broader retry-policy changes require a separately demonstrated benefit before increasing this plan's scope.
