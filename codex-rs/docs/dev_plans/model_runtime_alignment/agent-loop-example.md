# A concrete multi-round agent loop

This example uses the [pinned branches and macOS configuration](README.md), then connects their wire shapes to accumulated model context. It is an illustrative execution, not a captured session or timing benchmark. IDs, file contents, outputs and encrypted blobs are invented; field names and routing distinctions follow the inspected serializers. Large instructions, complete tool descriptions/grammars, environment messages and optional telemetry are represented by named blocks rather than reproduced.

## Scenario and effective modes

U1: **“Fix `build_url` so spaces and `&` in a query are encoded. Check Python's official documentation, add a regression test, and run the tests.”** The example repository initially contains:

```python
# search_url.py
def build_url(query):
    return "https://example.test/search?q=" + query

# test_search_url.py
from search_url import build_url
def test_basic():
    assert build_url("cat") == "https://example.test/search?q=cat"
```

U2, after U1 finishes: **“Also verify the empty query; explain whether it becomes `q=`.”** Assume no compaction, model change, changed tools, incoming steering or output truncation during this short example.

|Property|Current branch example|Native pinned-upstream example|
|---|---|---|
|Model metadata|The supplied current-generated Sol cache has summary support, freeform patching and parallel calls; configured effort `max` wins over metadata's `low`.|Bundled Sol declares `tool_mode: code_mode_only`, `use_responses_lite: true`, `prefer_websockets: true`, summary default `none`. A different effective remote catalog can select differently.|
|Local tools|macOS default UnifiedExec selects `exec_command`/`write_stdin` despite metadata's `shell_command`; freeform `apply_patch` is direct.|Code mode exposes outer `exec`/`wait`; its nested catalog includes `tools.exec_command`, `tools.apply_patch`, and `tools.web__run`.|
|Web|Hosted `web_search`, with `external_web_access:true`.|Standalone client-executed `web.run`, backed by remote authenticated `POST alpha/search`; Lite suppresses hosted tools.|
|Reasoning controls|Here `{"effort":"max","summary":"auto"}`; no `context` field exists in the current reasoning serializer.|With the bundled defaults resolved, `{"effort":"max","context":"all_turns"}`; explicit summary configuration can change this.|
|Review|The frequent `--yolo --enable auto_post_turn_completion_review` launch adds independent Astra review.|No equivalent automatic completion-review implementation in this pin.|

Upstream needs the separately installed `codex-code-mode-host`; building only `--bin codex` does not produce that binary. Its metadata-selected code-mode-only path must not be assumed usable without the host. Current's omitted reasoning `context` does not establish that prior reasoning is forgotten; service defaults and effective model policy also matter. See [runtime qualifications](runtime.md). Source: current [tool gates](../../../core/src/tools/spec.rs), upstream [mode selection](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/core/src/tools/mod.rs), [Sol catalog](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/models-manager/models.json), and [search gating](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/core/src/tools/spec_plan.rs).

## Request envelope and tool declarations

Let `P_C` and `P_U` mean each branch's complete ordered initial context: selected base instructions, policy/environment, repository guidance and applicable context fragments. They differ between branches and launch profiles. In current, the stable base is a leading developer message in `input`; the serializer has **no top-level `instructions` field**. Do not manufacture `instructions:""` or move that base to the growing tail.

Here are concrete item shapes defining the named messages below. The surrounding `U1`/`U2`/`Q`/`A4` keys are documentation labels, not API fields. Ciphertext and final wording are illustrative; `summary:[]` is a possible returned value, not a prediction. No `phase` field is required for this example:

```json
{
  "U1":{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix build_url so spaces and & in a query are encoded. Check Python's official documentation, add a regression test, and run the tests."}]},
  "U2":{"type":"message","role":"user","content":[{"type":"input_text","text":"Also verify the empty query; explain whether it becomes q=."}]},
  "Q":{"type":"reasoning","summary":[],"encrypted_content":"<opaque reasoning bytes returned by service>"},
  "A4":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Updated build_url to use urlencode. The encoding regression and existing test pass."}],"encrypted_content":"<ordinary output replay, if returned>"}
}
```

The leading base item similarly has `type:"message", role:"developer", content:[{type:"input_text",text:"<selected base instructions>"}]`. During streaming, `response.output_item.done` delivers completed output items and `response.completed` supplies the response identity used for continuation; the following tool observation is a new client input item.

This JavaScript-shaped construction is a wire prototype: `P_C`, `U1`, and `T_C` stand for actual arrays/items, not literal JSON strings sent to the service:

```javascript
const currentR1 = {
  type: "response.create",
  model: "gpt-6.2-sol",
  input: [...P_C, U1],
  tools: T_C,
  tool_choice: "auto", parallel_tool_calls: true,
  reasoning: {effort: "max", summary: "auto"},
  store: false, stream: true,
  include: ["reasoning.encrypted_content", "output.encrypted_content"],
  prompt_cache_key: "<ordinary-thread-key>",
  text: {verbosity: "low"}
};
```

`T_C` preserves the complete registry order. Its relevant declarations are projected below; omitted optional parameters and description/grammar bytes must come from the source in an executable fixture. Other enabled declarations such as `update_plan`, `write_stdin`, `view_image`, job/output recovery or installed tools remain present even when unused:

```json
[
  {"type":"function","name":"exec_command","description":"<actual description>","strict":false,"parameters":{"type":"object","properties":{"cmd":{"type":"string"},"workdir":{"type":"string"},"max_output_tokens":{"type":"number"}},"required":["cmd"],"additionalProperties":false}},
  {"type":"custom","name":"apply_patch","description":"<actual description>","format":{"type":"grammar","syntax":"lark","definition":"<actual patch grammar>"}},
  {"type":"web_search","external_web_access":true}
]
```

For HTTP streaming, current uses the same logical fields without the WebSocket `type`/`previous_response_id` wrapper and receives SSE. Source: [request serializers](../../../codex-api/src/common.rs), [tool serializers](../../../core/src/client_common.rs), [patch declaration](../../../core/src/tools/handlers/apply_patch.rs).

## Current: local observation, hosted search, patch, test

**R1** emits reasoning `Q1` and local function call `C1`. `arguments` is a JSON **string**, not an object. The client executes it and appends `O1`:

```json
{"type":"function_call","name":"exec_command","call_id":"c1","arguments":"{\"cmd\":\"rg -n . search_url.py test_search_url.py\",\"max_output_tokens\":2000}"}
```

```json
{"type":"function_call_output","call_id":"c1","output":"Chunk ID: example-1\nWall time: <measured> seconds\nProcess exited with code 0\nOutput:\nsearch_url.py:1:def build_url(query):\nsearch_url.py:2:    return \"https://example.test/search?q=\" + query\ntest_search_url.py:1:from search_url import build_url\ntest_search_url.py:2:def test_basic():\ntest_search_url.py:3:    assert build_url(\"cat\") == \"https://example.test/search?q=cat\""}
```

The enclosing output string follows current UnifiedExec's [formatter](../../../core/src/tools/handlers/unified_exec.rs); measured timing and chunk identity are placeholders. A long job can instead return a running session ID. `wait_for_completion:true`, when chosen under the enabled job-completion feature, changes how completion is observed; it does not make every command asynchronous. This short command finishes in its initial result.

**R2** receives `O1`, searches within the hosted Responses execution, then requests a patch. A client-visible hosted search item can be:

```json
{"type":"web_search_call","status":"completed","action":{"type":"search","query":"site:docs.python.org urllib.parse urlencode query parameters"},"encrypted_content":"<opaque W2 replay, if returned>"}
```

The server may search, read results and continue generation before R2 completes. There is no client-issued `function_call_output` containing these search results. The item above is search metadata, not a complete transcript of server retrieval evidence. The source to consult is [Python's urllib.parse documentation](https://docs.python.org/3/library/urllib.parse.html#urllib.parse.urlencode); the illustrative model chooses `urlencode` and emits `C2`:

```json
{"type":"custom_tool_call","name":"apply_patch","call_id":"c2","input":"*** Begin Patch\n*** Update File: search_url.py\n@@\n+from urllib.parse import urlencode\n+\n def build_url(query):\n-    return \"https://example.test/search?q=\" + query\n+    return \"https://example.test/search?\" + urlencode({\"q\": query})\n*** Update File: test_search_url.py\n@@\n     assert build_url(\"cat\") == \"https://example.test/search?q=cat\"\n+\n+def test_query_encoding():\n+    assert build_url(\"a b&c\") == \"https://example.test/search?q=a+b%26c\"\n*** End Patch"}
```

```json
{"type":"custom_tool_call_output","call_id":"c2","output":"Success. Updated the following files:\nM search_url.py\nM test_search_url.py"}
```

**R3** emits `C3 = exec_command({cmd:"python -m pytest -q",max_output_tokens:2000})`; `O3` is a `function_call_output` string with exit code zero and illustrative `2 passed` output. **R4** emits final answer `A4`, explaining the fix, verification and source. Freeform patch output is a string-valued `custom_tool_call_output`; a function tool's output can be a string or structured content items. See [item serialization](../../../protocol/src/models.rs) and [tool-output pairing](../../../core/src/tools/context.rs).

### Complete accumulation and wire deltas

`+` means ordered concatenation, not replacement. `Qn` denotes any reasoning items actually returned; it can be empty. This trace assumes server order `Q2,W2,C2`; preserve actual received order in real execution.

|Sampling request|Complete canonical logical input|Eligible WebSocket wire input|
|---|---|---|
|R1|`P_C + U1`|Full input; no previous ID.|
|R2|`P_C + U1 + Q1 + C1 + O1`|`[O1]`, `previous_response_id:r1`.|
|R3|`P_C + U1 + Q1 + C1 + O1 + Q2 + W2 + C2 + O2`|`[O2]`, `previous_response_id:r2`.|
|R4|`P_C + U1 + Q1 + C1 + O1 + Q2 + W2 + C2 + O2 + Q3 + C3 + O3`|`[O3]`, `previous_response_id:r3`.|
|R5, U2|`P_C + U1 + Q1 + C1 + O1 + Q2 + W2 + C2 + O2 + Q3 + C3 + O3 + Q4 + A4 + U2`|Current starts a new logical session: full input, no previous ID, possibly the same socket.|
|R6|All R5 input `+ Q5 + C5 + O5`|`[O5]`, `previous_response_id:r5`; answer `A6` follows.|

Here `C5` executes `python -c 'from search_url import build_url; print(build_url(""))'`; `O5` reports `https://example.test/search?q=`. The complete prior output is already known to the service when a delta references its response. No client-side deletion of earlier user/tool history is implied.

## Upstream: JS composition and explicit search observations

Under the bundled Sol mode, Lite carries tool declarations as developer `additional_tools` input items, with ordinary unnamespaced tools grouped into the `functions` namespace. Top-level `tools` is omitted. The relevant projection is:

```json
{"type":"additional_tools","role":"developer","tools":[{"type":"namespace","name":"functions","description":"<actual namespace description>","tools":[{"type":"custom","name":"exec","description":"<runtime guidance and nested catalog>","format":{"type":"grammar","syntax":"lark","definition":"<actual exec grammar>"}}]}]}
```

`P_U` includes the actual initial declaration/instruction order and other context. Incremental-tools support keeps declarations in history and appends applicable changes; it does not mean the full nested catalog is absent from the exec description. The normal unchanged-catalog example needs no additional declarations after startup. Source: [Lite tool conversion](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/tools/src/tool_spec.rs), [prompt construction](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/core/src/session/turn.rs), [request construction](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/core/src/client.rs).

The S1 WebSocket counterpart, again using named input blocks and omitting unrelated optional metadata, is:

```javascript
const upstreamS1 = {
  type: "response.create", model: "gpt-6.2-sol", stream: true,
  input: [...P_U, U1],
  tool_choice: "auto", parallel_tool_calls: false,
  reasoning: {effort: "max", context: "all_turns"},
  store: false,
  include: ["reasoning.encrypted_content", "output.encrypted_content"],
  prompt_cache_key: "<ordinary-thread-key>",
  text: {verbosity: "low"},
  client_metadata: {
    ws_request_header_x_openai_internal_codex_responses_lite: "true"
  }
};
```

Lite forces the outer `parallel_tool_calls` false; a single exec can still schedule independent nested tools concurrently. This body omits top-level `tools`, `instructions` and an initial previous ID. The inspected client uses `OpenAI-Beta: responses_websockets=2026-02-06` for the WS handshake, the shown per-request metadata marker for Lite over WS, and `x-openai-internal-codex-responses-lite:true` for the HTTP options path. These are pinned client implementation details, not a claim of a portable public Lite API. Authentication, session headers and later turn-routing metadata are omitted here, not removed by the client.

**S1** emits a `custom_tool_call` with `name:"exec"`, optional/default namespace `functions`, and this raw JavaScript `input`:

```javascript
const [files, web] = await Promise.all([
  tools.exec_command({cmd: "rg -n . search_url.py test_search_url.py", max_output_tokens: 2000}),
  tools.web__run({search_query: [{q: "site:docs.python.org urllib.parse urlencode query parameters"}], response_length: "short"})
]);
text(files.output);
text(web);
```

The script returns ordered emitted text; it can filter intermediate data before emission. Nested tool work does not inherently create another main LLM round. `tools.web__run` is the JS bridge identifier; a **direct** standalone call instead has `type:"function_call", namespace:"web", name:"run"` and JSON-string `arguments`. Its successful result is a `function_call_output` with `output:[{"type":"input_text","text":"<search result text>"}]`. Code-mode-only normally hides that nested direct surface. See [search executor/output](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/ext/web-search/src/output.rs) and [namespace mapping](https://github.com/zhutao100/codex/blob/4a594df0b1aa7a15f1e4ebee6c97fe49c38f967a/codex-rs/tools/src/code_mode.rs).

The outer observation `E1` is a `custom_tool_call_output` paired with S1's exec `call_id`, containing structured `input_text` items: a status/timing header, the file output, and emitted search result. Unlike current string-only custom outputs, upstream permits structured custom output. Nested execution receipts/metadata can also be attached; do not interpret this illustration as proving that un-emitted intermediate data can never accompany a request.

For example, the following is a shortened E1 projection with invented text and the actual outer pairing/content shape:

```json
{"type":"custom_tool_call_output","call_id":"x1","output":[{"type":"input_text","text":"<exec status and timing header>"},{"type":"input_text","text":"search_url.py:2: return \"https://example.test/search?q=\" + query\n<remaining emitted file lines>"},{"type":"input_text","text":"Python urllib.parse documentation: urlencode encodes a mapping into a query string; its default quoting uses quote_plus. https://docs.python.org/3/library/urllib.parse.html#urllib.parse.urlencode"}]}
```

**S2**, after the model inspects E1, emits another exec cell that awaits `tools.apply_patch(PATCH)` with the same patch, then awaits `tools.exec_command({cmd:"python -m pytest -q"})`, emitting both results as `E2`. **S3** produces final answer `B3`. The model still decides the patch; JS only performs the already-specified dependency sequence.

|Request|Complete logical input|Eligible wire input|
|---|---|---|
|S1|`P_U + U1`|Full input, or an eligible prewarmed continuation if startup warmup actually occurred.|
|S2|`P_U + U1 + Qs1 + X1 + E1`|`[E1]` with S1's response ID.|
|S3|`P_U + U1 + Qs1 + X1 + E1 + Qs2 + X2 + E2`|`[E2]` with S2's ID.|
|S4, U2|`P_U + U1 + Qs1 + X1 + E1 + Qs2 + X2 + E2 + Qs3 + B3 + U2`|`[U2]` with S3's ID when owner, settings and prefix still match.|
|S5|All S4 input `+ Qs4 + X4 + E4`|`[E4]` with S4's ID; empty-query explanation follows.|

`Xn` are outer exec calls; X4 runs the same empty-query check. This chosen trace has different sampling boundaries, not a guaranteed four-versus-three advantage: current can batch deterministic operations or emit compatible calls together, and upstream can still require extra reasoning/tool rounds. Search/local parallelism is useful only when their inputs are independent. A search depending on newly read code must receive those facts in its arguments; standalone search's auxiliary history excludes local tool outputs.

## Review and title side branches

With the user's frequent launch, A4 is a candidate for independent Astra review at inherited `max`. The reviewer has a fresh client/thread/key and read-only tool policy; it receives consumed user scope and selected answer texts, then can inspect the files and tests. It does not inherit `Q1…O3` or Sol's previous response ID. Clean review permits completion without another synthesis response. Advice appends an advisory to main history and supplies anchored request-only framing; repairs and repeated reviews add their own rounds. Consequently the plain R5 table applies after a clean review; after advice, substitute the actual surviving main history and review frames. See [review prefix contract](../../features/post_turn_completion_review/request_prefix.md).

The Luna title helper is another prompt/model branch. Current uses the parent's client pool, which matters for any proposed retained ordinary chain. Its title text does not become a Sol tool result merely because transport is shared. [W2](websocket.md#w2-retain-an-owner-bound-completed-chain-across-turns) requires ownership isolation or intentional invalidation. Upstream's native trace omits the unavailable automatic review policy; comparable latency/quality evaluation must account for that difference.

## From API items to model input: published facts and a prototype

[OpenAI's agent-loop explanation](https://openai.com/index/unrolling-the-codex-agent-loop/) describes server rendering of instructions, tool definitions and input into a role-tagged sequence. JSON object syntax is not automatically the literal text fed to the model. The [WebSocket article](https://openai.com/index/speeding-up-agentic-workflows-with-websockets/) explains reuse of prior input/output, tool/namespace definitions and rendered tokens; the launched protocol uses `response.create` and a previous ID. Current [prefix guidance](https://developers.openai.com/api/docs/guides/prompt-caching) distinguishes leading developer messages from top-level `instructions`, which can occur after input for GPT-6.2. Public [Harmony formatting](https://github.com/openai/harmony/blob/main/docs/format.md) and the [GPT-OSS tokenizer](https://github.com/openai/gpt-oss/blob/main/gpt_oss/tokenizer.py) provide precedents for explicit message/control tokens; they do not establish the exact GPT-6.2 tokenizer, special-token IDs or complete server chat template.

Define this **hypothetical rendering**, solely to make accumulation explicit:

```text
Render(P + U + Q + C + O) =
  POLICY/TOOLS(P)
  <user> U.text <end>
  <reasoning-state> ExpandOpaque(Q) <end>
  <assistant-tool-call name=C.name id=C.call_id> C.arguments_or_input <end>
  <tool-result id=O.call_id> O.output <end>
  <assistant-generation-prefix>

ModelInput = HypotheticalTokenizer(Render(Reconstruct(full_or_delta_request)))
```

Extend the prototype with `<assistant> A.text <end>` for normal messages and `<hosted-search-state> W.action + any retained/restored retrieval state <end>` for hosted search. Those delimiter strings, rendering order within `POLICY/TOOLS`, tokenizer and `ExpandOpaque` are prototypes, not asserted OpenAI internals. In particular, the visible search item does not establish which retrieval passages the service retains for later samples. Expand each complete-input row above with these rules to obtain its accumulated text/state sequence. For R3, the visible items plus opaque-state placeholders would read schematically:

```text
<policy/tools> P_C and T_C <end>
<user> Fix build_url so spaces and & are encoded; check documentation, add a test, run tests. <end>
<reasoning-state> Q1, if present <end>
<assistant-tool-call id=c1> exec_command: rg -n . search_url.py test_search_url.py <end>
<tool-result id=c1> Original implementation and test, exactly O1 above <end>
<reasoning-state> Q2, if present <end>
<hosted-search-state> W2 query plus any retained/restored retrieval evidence <end>
<assistant-tool-call id=c2> apply_patch: complete C2 patch above <end>
<tool-result id=c2> Success. Updated search_url.py and test_search_url.py. <end>
<assistant-generation-prefix>
```

Only O2 crossed the eligible R3 WebSocket, while this longer context remains relevant to inference. For S2, explicit search text appears inside outer exec result E1 instead of a hosted-search state block.

Actual reasoning items can carry `summary` and opaque `encrypted_content`; ordinary assistant/tool/search outputs can also carry output replay ciphertext when requested and returned. Preserve those fields unchanged. A visible reasoning summary is not the hidden reasoning trace, and ciphertext is not plaintext to tokenize locally or replace with a guessed explanation. Current requests both encrypted include fields here; absence of a returned blob remains possible. Hosted search evidence and replay expansion prevent an exact reconstruction from visible JSON alone. See [output replay](../../features/responses-output-replay.md).

Append-only canonical items and stable declarations make a reusable prefix possible. Reconnection/full replay can still hit an inference prefix cache; delta transport can still miss it. Settings, rendered instruction changes, service routing/cache residency and legitimate history replacement affect the outcome. Measure actual usage and latency as described in [evaluation](evaluation.md), rather than counting visible JSON characters or assuming that only the suffix reaches the LLM.
