# Writable Temp Directories

Use this when changing sandbox roots or the paths shown in model permissions instructions.

## Read-Only

```toml
sandbox_mode = "read-only"

[sandbox_read_only]
writeable_slash_tmp_subdir = true
writeable_tmpdir_env_var = true
```

Both fields default to `false`. The grants initialize on first entry into read-only mode, whether at startup or after a permissions change. The same grants are reused on later read-only turns in the session. They leave network access unchanged and do not add the workspace as a separate writable root.

- `writeable_slash_tmp_subdir` creates an owner-only `/tmp/codex-readonly-<six characters>` directory. The model sees its canonical path. The directory remains after the session ends; a restarted or resumed session creates a new one.
- `writeable_tmpdir_env_var` grants writes to the existing directory named by the launch environment's `$TMPDIR`, not a child. The model's permissions message omits this implicit grant entirely, including aliases of the directory. With the setting off, a separately declared root at that location is shown normally. Patch eligibility and shell enforcement use the resolved directory. An unset, relative, nonexistent or filesystem-root value does not grant writes.
- If a checkout is inside `$TMPDIR`, the whole-directory read-only grant covers that checkout too, including `.git` and `.codex`. Unlike workspace-write, this grant does not exclude checkout metadata.
- The two settings are independent. `/tmp` itself is not writable unless `$TMPDIR` names it and `writeable_tmpdir_env_var` is enabled.
- Restarted work and child sessions inherit declared roots and resolve implicit grants afresh. Historical rollout references can record an effective physical `$TMPDIR`; that does not put the path in model input or grant it again on restart. A restarted `/continue` appends a permissions message only when its text changes, without rewriting historical messages or changing outgoing compaction helper input. Backtracking removes a permissions update together with the turn that received it.

## Workspace-Write

The effective `writable_roots` automatically includes the launch environment's absolute `$TMPDIR` at startup and on workspace-write policy changes unless `exclude_tmpdir_env_var` is true. Aliases of this directory use one effective root without modifying the declared paths. Permissions messages render the implicit grant as `$TMPDIR`; with the implicit grant disabled, an explicitly declared root is displayed as a path. Implicit temp grants preserve already-discovered workspace protections, including when a checkout is inside `$TMPDIR` or `/tmp`. Explicit grants and the separate `/tmp` setting still apply.

## Source and Verification

- [Read-only materialization](../../core/src/session/read_only_temp.rs), [writable-root computation](../../protocol/src/protocol.rs), and [permissions rendering](../../protocol/src/models.rs).
- [Seatbelt integration tests](../../core/tests/suite/seatbelt.rs) verify real writes inside the scratch child and `$TMPDIR`, and denied sibling writes. Run nested Seatbelt checks in an unsandboxed disposable guest rather than lifting the host test wrapper's exclusions.
- The shared roots also feed [Linux bubblewrap](../../linux-sandbox/src/bwrap.rs) and [apply-patch eligibility](../../core/src/safety.rs). Windows read-only temp enforcement is not covered by this contract.
