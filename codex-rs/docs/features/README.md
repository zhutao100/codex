# Feature contracts

Choose the feature being changed. Each page states current behavior, non-obvious decisions, limitations and relevant source/tests; detailed review and compaction pages have their own indexes.

## Session and context

|Change|Read|
|---|---|
|Migrate a retired switch or check the current configuration owner|[Feature controls](feature-controls.md)|
|Pause, interrupt, continue or resume unfinished work|[Pause and continue](pause-continue.md)|
|Accept mid-turn input or manage queued messages|[Steering and queue](steering-and-queue.md)|
|Capture exact work notes around compaction|[Session work notes](session-work-notes.md)|
|Reconstruct history, compaction epochs or rollback|[History and replay](history-replay.md)|
|Select/run streaming compaction or install its replacement|[Remote compaction](remote_compaction_v2/README.md)|
|Change Responses transport, caching or fallback|[WebSocket transport](responses-websocket.md)|
|Preserve sampled output on full replay or diagnose prefix loss|[Responses output replay](responses-output-replay.md)|

## Reviews and delegated work

|Change|Read|
|---|---|
|Review a completed answer or continue from advice|[Completion review](post_turn_completion_review/README.md)|
|Select a review model/provider and resolve its authentication|[Review provider](review-provider.md)|
|Display the active delegate's model, status or usage|[Delegate runtime status](delegate-runtime-status.md)|

## Models and configuration

|Change|Read|
|---|---|
|Refresh bundled models or change discovery/cache identity|[Model catalog](model-catalog.md)|
|Overlay model metadata, instructions or provider bindings|[Model overlay](model-overlay.md)|
|Select, normalize or persist service tiers|[Service tier](service-tier.md)|

## Tools and presentation

|Change|Read|
|---|---|
|Collect evidence, retrieve retained output, delegate exploration or wait for a command|[Context harness](context-harness.md)|
|Install local skills/MCP bundles or change activation|[Local plugins](local_plugins.md)|
|Use macOS desktop assets or qualify Computer Use|[ChatGPT 40556 and Computer Use](desktop-assets/chatgpt-40556.md) · [Install the kit](desktop-assets/kit-40556.md) · [Other builds](desktop-assets/README.md)|
|Grant temp writes without expanding `$TMPDIR` in prompts|[Writable temp directories](read-only-temp.md)|
|Fetch and display account token activity|[Usage command](usage-command.md)|
|Render pipe tables in assistant replies|[TUI Markdown tables](tui-markdown-tables.md)|

For core operations or client integration, return to the [documentation index](../README.md). Unfinished features remain in [active plans](../dev_plans/README.md).
