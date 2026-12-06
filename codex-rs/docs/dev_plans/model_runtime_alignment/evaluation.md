# Validation and live evaluation

Status: proposed runtime checks and live comparisons; this research did not execute the macOS binaries or call a model for a task benchmark. The documentation changes themselves require source/link/format consistency checks. Reuse [development guidance](../../development.md) and the [existing context-harness evaluation principles](../context_harness/evaluation_plan.md); do not create a separate benchmark framework merely for this plan.

## Separate three kinds of evidence

|Evidence|Can establish|Cannot establish|
|---|---|---|
|Source/history/data inspection|Effective gates, ownership, operation counts, deleted code/data, author-stated intent.|Live task latency, cache-hit probability, or model quality.|
|Scripted local HTTP/WS fixtures|Actual request shape, suffix/full selection, retry/fallback, pairing, cache reads/writes, interruption and helper ownership.|Backend prompt rendering, hosted cached-token receipts, or quality.|
|Paired live macOS tasks|Observed end-to-end latency, usage, quality, cold/warm costs under the recorded setup.|Universal gains across other models, providers, networks, or workflows.|

Historical V8 microbenchmarks belong to their original implementation and platform scope. Static removal of duplicated catalog fields is not a token or total-memory benchmark. Generic Code Mode vendor examples do not replace a comparison with this branch's efficient direct-tool baseline.

## Focused implementation checks

Use `CODEX_SANDBOX_NETWORK_DISABLED=1 cargo-local` and the existing localhost-aware guards. The wrapper owns localhost capability; do not forge it. An early-return skipped network test is not transport coverage. Match filters to the actual test names at implementation time rather than running an unrelated workspace suite.

|Package|Existing entry points and assertions|
|---|---|
|C1/C2|`core/tests/suite/models_cache_ttl.rs`, manager/worker tests: recent bytes unchanged, old timestamp renewed, no unnecessary fetch, version mismatch/changed ETag, lifecycle, unchanged effective request.|
|C3|Manager picker/overlay/provider tests: equivalent model visibility, default, order, custom-provider authority, and sync/async results after deleting the second merge.|
|C4/C5|Protocol/model-info/overlay and review/notes/compaction suites: legacy/new decoding, explicit configuration, exact instructions, frozen receipt omission/effort, model/provider changes, restart.|
|W1|`core/tests/suite/websocket_fallback.rs`: no oversized upload with advertised limit, immediate early-1009 fallback, ordinary behavior after any text, full HTTP history and sticky fallback.|
|W2|`core/tests/suite/client_websockets.rs` plus review/replay suites: U2/U3 suffixes, helper ownership, completed-response retention, fresh turn routing, stale-ID full recovery, cancellation, compaction, new user scope, restart.|

When wire/config types change, regenerate only the corresponding schema artifacts required by the repository instructions. Do not silently widen a research patch into API regeneration or a workspace refactor.

## Live comparison design

Use two launch profiles: ordinary configured TUI and `codex --yolo --enable auto_post_turn_completion_review`. Record the effective resolved profile, not merely the command text. Keep task revision, provider/account route, model, requested/effective effort, instructions, tools, catalog/discovery version, output limits, review policy, and context length fixed except for the named treatment. Randomize/interleave baseline and treatment to reduce service-load and cache-warmth bias. Record cold and warm runs separately; repeated tasks can themselves warm backend prefixes.

Start with the smallest comparison that answers the selected change: C1 renewal operation counts, W1 controlled size rejection, or W2 next-turn continuation. For a native upstream comparison, report its missing automatic review as a workload difference or provide the same review policy externally; do not attribute an unreviewed run's shorter time to JS/WS. If fixed direct and code-mode tool contracts cannot be made identical, label the architectural comparison and score quality instead of treating it as a pure runtime microbenchmark.

|Scenario|Purpose|
|---|---|
|Small local edit and test|Expose overhead when direct tools already suffice.|
|Multi-file inspection with deterministic batching|Compare against current parallel calls and shell/Python batching, not one forced model round per file.|
|Reasoning-dependent compile/fix cycle|Measure how many inference boundaries are actually removable.|
|Web research plus local inspection|Measure hosted search against client composition, including result quality and all continuation calls.|
|Long tool-output history, then U2/U3|Measure suffix bytes and service latency at an equivalent logical prefix.|
|Same history after idle/disconnect|Separate live reuse from reconnect and stale-ID recovery.|
|Automatic title plus clean review; then advice/repair/re-review|Exercise the user's helper ownership and full completion policy.|
|Actual heterogeneous MCP pipeline, only if used|Test the differentiated reason to consider JS composition.|

## Capture useful metrics

- Quality: task correctness, material defects caught by review, false-positive repair work, repeated tool actions, and final-answer completeness. Keep requested review quality as a constraint.
- Time: first-main-answer and final-review-complete latency, p50/p95 when enough repeated runs exist, model/API time, tool critical path, client serialization, cache I/O, and retry/idle stalls.
- Requests: completed inference responses versus wire attempts; main, review, title, notes/compaction, model-list fetches, and no-generation warmups separately.
- Transport: handshake count, full versus delta bytes, continuation-mismatch reason, endpoint/owner changes, early-size fallback, and accepted/full replay after stale IDs. Never log credentials or entire private prompts just to diagnose cache ownership.
- Model context: logical input, absolute cached/uncached input and output/reasoning usage when reported, effective reasoning context, and input-transformation diagnostics when supported. A full request, a new key, or a high cache fraction alone is insufficient evidence.
- Local resources: cache renewal writes/bytes, allocations at relevant history sizes, and, only for a JS experiment, first host launch, warm cell cost, IPC/catalog cost, peak RSS, binary/deployment footprint, and build cost.

For M ordinary responses excluding repairs, Ri responses per reviewer attempt, Fi responses per repair, and H completed helper responses, completed model responses are `M + sum(Ri) + sum(Fi) + H`. Count every response in a multi-response helper, and assign it to only one category. Wire attempts also include retries, warmups, and unfinished responses. Use this separation when interpreting fewer main-loop requests.

## Acceptance and handoff

A small behavior-preserving cleanup can land on deterministic equivalence and a demonstrated reduction in redundant operations; it need not promise visible speed. W2 additionally requires the title/review/ownership fixture matrix and a live next-turn comparison before claiming user-visible acceleration. A large JS/search architecture experiment requires useful quality-adjusted end-to-end gains and acceptable implementation/deployment cost; source novelty alone is insufficient.

Retain measurement manifests and raw captures outside permanent docs. Record only the resulting decision, scope, supported invariants, and unresolved limitations in the owning feature document. Update the [active plan](README.md) as each package lands; no work here is complete merely because a proposal resembles upstream code.
