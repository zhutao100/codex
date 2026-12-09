use anyhow::Result;
use codex_core::config::Constrained;
use codex_core::protocol::AskForApproval;
use codex_core::protocol::EventMsg;
use codex_core::protocol::Op;
use codex_core::protocol::SandboxPolicy;
use codex_execpolicy::Policy;
use codex_protocol::models::DeveloperInstructions;
use codex_protocol::user_input::UserInput;
use codex_utils_absolute_path::AbsolutePathBuf;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::skip_if_no_network;
#[cfg(unix)]
use core_test_support::skip_if_no_network_unless_localhost;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use std::collections::HashSet;
use tempfile::TempDir;

fn permissions_texts(input: &[serde_json::Value]) -> Vec<String> {
    input
        .iter()
        .filter_map(|item| {
            let role = item.get("role")?.as_str()?;
            if role != "developer" {
                return None;
            }
            let text = item
                .get("content")?
                .as_array()?
                .first()?
                .get("text")?
                .as_str()?;
            if text.contains("<permissions instructions>") {
                Some(text.to_string())
            } else {
                None
            }
        })
        .collect()
}

#[cfg(unix)]
fn set_policy(sandbox_policy: SandboxPolicy) -> Op {
    Op::OverrideTurnContext {
        cwd: None,
        approval_policy: Some(AskForApproval::Never),
        sandbox_policy: Some(sandbox_policy),
        windows_sandbox_level: None,
        model: None,
        effort: None,
        summary: None,
        collaboration_mode: None,
        personality: None,
        service_tier: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn permissions_message_sent_once_on_start() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let req = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-1"), ev_completed("resp-1")]),
    )
    .await;

    let mut builder = test_codex().with_config(move |config| {
        config.approval_policy = Constrained::allow_any(AskForApproval::OnRequest);
    });
    let test = builder.build(&server).await?;

    test.codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "hello".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&test.codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let request = req.single_request();
    let body = request.body_json();
    let input = body["input"].as_array().expect("input array");
    let permissions = permissions_texts(input);
    assert_eq!(permissions.len(), 1);

    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn entering_read_only_initializes_and_reuses_configured_temp_grants() -> Result<()> {
    skip_if_no_network_unless_localhost!(Ok(()));

    let server = start_mock_server().await;
    let mut builder = test_codex().with_config(|config| {
        config.sandbox_policy = Constrained::allow_any(SandboxPolicy::DangerFullAccess);
        config.sandbox_read_only.writeable_slash_tmp_subdir = true;
        config.sandbox_read_only.writeable_tmpdir_env_var = true;
    });
    let test = builder.build(&server).await?;
    assert_eq!(
        test.session_configured.sandbox_policy,
        SandboxPolicy::DangerFullAccess
    );
    let read_only = SandboxPolicy::new_read_only_policy();
    let first = mount_sse_once(
        &server,
        sse(vec![ev_response_created("first"), ev_completed("first")]),
    )
    .await;
    test.codex.submit(set_policy(read_only.clone())).await?;
    test.codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "first".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&test.codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let effective_policy = test.codex.config_snapshot().await.sandbox_policy;
    let SandboxPolicy::ReadOnly {
        temp_writable_roots,
    } = &effective_policy
    else {
        panic!("expected read-only sandbox");
    };
    let scratch = &temp_writable_roots[0];
    assert!(scratch.as_path().is_dir());
    let tmpdir = std::env::var_os("TMPDIR")
        .and_then(|path| codex_protocol::protocol::canonical_tmpdir(std::path::Path::new(&path)));
    let first_permissions = permissions_texts(&first.single_request().input());
    let [text] = first_permissions.as_slice() else {
        panic!("expected one permissions message: {first_permissions:?}");
    };
    assert!(text.contains(&format!("`{}`", scratch.display())));
    assert!(!text.contains("$TMPDIR"));
    if let Some(tmpdir) = &tmpdir {
        assert!(temp_writable_roots.contains(tmpdir));
        assert!(!text.contains(&format!("`{}`", tmpdir.display())));
    }

    let second = mount_sse_once(
        &server,
        sse(vec![ev_response_created("second"), ev_completed("second")]),
    )
    .await;
    test.codex
        .submit(set_policy(SandboxPolicy::DangerFullAccess))
        .await?;
    test.codex.submit(set_policy(read_only.clone())).await?;
    test.submit_turn_with_policy("second", read_only).await?;
    assert_eq!(
        test.codex.config_snapshot().await.sandbox_policy,
        effective_policy
    );
    assert_eq!(
        permissions_texts(&second.single_request().input()),
        first_permissions
    );
    std::fs::remove_dir(scratch.as_path())?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn declared_read_only_tmpdir_is_hidden_only_with_implicit_grant() -> Result<()> {
    skip_if_no_network_unless_localhost!(Ok(()));
    let Some(tmpdir) = std::env::var_os("TMPDIR")
        .and_then(|path| codex_protocol::protocol::canonical_tmpdir(std::path::Path::new(&path)))
    else {
        return Ok(());
    };
    let policy = SandboxPolicy::read_only_with_temp_writable_roots(vec![tmpdir.clone()]);
    let listed = format!("`{}`", tmpdir.display());
    let server = start_mock_server().await;
    let first = mount_sse_once(&server, sse(vec![ev_completed("explicit")])).await;
    let explicit_policy = policy.clone();
    let original = test_codex()
        .with_config(move |config| {
            config.sandbox_policy = Constrained::allow_any(explicit_policy);
        })
        .build(&server)
        .await?;
    original
        .submit_turn_with_policy("Explicit only", policy.clone())
        .await?;
    let messages = permissions_texts(&first.single_request().input());
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains(&listed));
    original.codex.submit(Op::Shutdown).await?;
    wait_for_event(&original.codex, |event| {
        matches!(event, EventMsg::ShutdownComplete)
    })
    .await;

    let second = mount_sse_once(&server, sse(vec![ev_completed("implicit")])).await;
    let implicit_policy = policy.clone();
    let resumed = test_codex()
        .with_config(move |config| {
            config.sandbox_policy = Constrained::allow_any(implicit_policy);
            config.sandbox_read_only.writeable_tmpdir_env_var = true;
        })
        .resume(
            &server,
            std::sync::Arc::new(TempDir::new()?),
            original.session_configured.rollout_path.unwrap(),
        )
        .await?;
    assert_eq!(resumed.session_configured.sandbox_policy, policy);
    resumed
        .submit_turn_with_policy("Implicit grant enabled", policy)
        .await?;
    let messages = permissions_texts(&second.single_request().input());
    assert_eq!(messages.len(), 2);
    assert!(messages[0].contains(&listed));
    assert!(!messages[1].contains(&listed));
    assert!(!messages[1].contains("$TMPDIR"));
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_write_preset_keeps_tmpdir_in_the_session_policy() -> Result<()> {
    skip_if_no_network_unless_localhost!(Ok(()));

    let server = start_mock_server().await;
    let preset = SandboxPolicy::new_workspace_write_policy();
    let expected_roots: Vec<_> = preset.workspace_write_tmpdir().into_iter().collect();
    let startup_policy = preset.clone();
    let test = test_codex()
        .with_config(move |config| {
            config.sandbox_policy = Constrained::allow_any(startup_policy);
        })
        .build(&server)
        .await?;
    let expected_policy = SandboxPolicy::WorkspaceWrite {
        writable_roots: expected_roots,
        network_access: false,
        exclude_tmpdir_env_var: false,
        exclude_slash_tmp: false,
    };
    assert_eq!(test.session_configured.sandbox_policy, expected_policy);
    test.codex
        .submit(set_policy(SandboxPolicy::DangerFullAccess))
        .await?;
    let mut previous_permissions = None;
    for id in ["first", "second"] {
        let response = mount_sse_once(
            &server,
            sse(vec![ev_response_created(id), ev_completed(id)]),
        )
        .await;
        test.codex.submit(set_policy(preset.clone())).await?;
        test.codex
            .submit(Op::UserInput {
                items: vec![UserInput::Text {
                    text: id.into(),
                    text_elements: Vec::new(),
                }],
                final_output_json_schema: None,
            })
            .await?;
        wait_for_event(&test.codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

        assert_eq!(
            test.codex.config_snapshot().await.sandbox_policy,
            expected_policy
        );
        let permissions = permissions_texts(&response.single_request().input());
        assert_eq!(permissions.len(), 1);
        if let Some(previous) = &previous_permissions {
            assert_eq!(&permissions, previous);
        }
        previous_permissions = Some(permissions);
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn continued_turn_uses_new_temp_roots_after_restart() -> Result<()> {
    skip_if_no_network_unless_localhost!(Ok(()));

    const FIXTURE_ENV: &str = "CODEX_TEST_CONTINUE_TEMP_FIXTURE";
    if let Some(fixture) = std::env::var_os(FIXTURE_ENV) {
        return continue_temp_roots_phase(fixture.into()).await;
    }

    let fixture = TempDir::new()?;
    for mode in ["read-only", "workspace-write"] {
        let mode_fixture = fixture.path().join(mode);
        for phase in ["previous-tmp", "current-tmp"] {
            let tmpdir = mode_fixture.join(phase);
            std::fs::create_dir_all(&tmpdir)?;
            let output = tokio::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "suite::permissions_messages::continued_turn_uses_new_temp_roots_after_restart",
                ])
                .env(FIXTURE_ENV, &mode_fixture)
                .env("TMPDIR", tmpdir)
                .output()
                .await?;
            assert!(
                output.status.success(),
                "{mode}/{phase}: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
    Ok(())
}

#[cfg(unix)]
async fn continue_temp_roots_phase(fixture: std::path::PathBuf) -> Result<()> {
    use codex_protocol::protocol::canonical_tmpdir;
    use core_test_support::streaming_sse::StreamingSseChunk;
    use core_test_support::streaming_sse::start_streaming_sse_server;

    let explicit = AbsolutePathBuf::from_absolute_path(fixture.join("explicit"))?;
    std::fs::create_dir_all(explicit.as_path())?;
    let read_only = fixture.ends_with("read-only");
    let receipt = fixture.join("paused.json");
    let restarting = receipt.exists();
    let declared_roots = if restarting {
        Vec::new()
    } else {
        vec![explicit.clone()]
    };
    let declared = if read_only {
        SandboxPolicy::read_only_with_temp_writable_roots(declared_roots)
    } else {
        SandboxPolicy::WorkspaceWrite {
            writable_roots: declared_roots,
            network_access: false,
            exclude_tmpdir_env_var: false,
            exclude_slash_tmp: true,
        }
    };
    let cwd = explicit.to_path_buf();
    let mut builder = test_codex().with_config(move |config| {
        config.cwd = cwd;
        config.sandbox_policy = Constrained::allow_any(declared);
        config.approval_policy = Constrained::allow_any(AskForApproval::Never);
        config.sandbox_read_only.writeable_slash_tmp_subdir = true;
        config.sandbox_read_only.writeable_tmpdir_env_var = true;
    });
    if !restarting {
        let (_hold, gate) = tokio::sync::oneshot::channel();
        let (server, _) = start_streaming_sse_server(vec![vec![StreamingSseChunk {
            gate: Some(gate),
            body: sse(vec![ev_completed("paused")]),
        }]])
        .await;
        let test = builder.build_with_streaming_server(&server).await?;
        test.codex
            .submit(Op::UserInput {
                items: vec![UserInput::Text {
                    text: "pause this task".into(),
                    text_elements: Vec::new(),
                }],
                final_output_json_schema: None,
            })
            .await?;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while server.requests().await.is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await?;
        test.codex.submit(Op::Pause).await?;
        wait_for_event(&test.codex, |event| {
            matches!(event, EventMsg::TurnPaused(_))
        })
        .await;
        test.codex.submit(Op::Shutdown).await?;
        wait_for_event(&test.codex, |event| {
            matches!(event, EventMsg::ShutdownComplete)
        })
        .await;
        let rollout = test.session_configured.rollout_path.as_ref().unwrap();
        let saved = fixture.join(rollout.file_name().unwrap());
        std::fs::copy(rollout, &saved)?;
        std::fs::write(
            receipt,
            serde_json::to_vec(&(saved, test.session_configured.sandbox_policy))?,
        )?;
        return Ok(());
    }

    let (rollout, previous): (std::path::PathBuf, SandboxPolicy) =
        serde_json::from_slice(&std::fs::read(receipt)?)?;
    let server = start_mock_server().await;
    let response = mount_sse_once(&server, sse(vec![ev_completed("continued")])).await;
    let resumed = builder
        .resume(&server, std::sync::Arc::new(TempDir::new()?), rollout)
        .await?;
    assert!(!explicit_temp_roots(&resumed.session_configured.sandbox_policy).contains(&explicit));
    resumed.codex.submit(Op::Continue).await?;
    wait_for_event(&resumed.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    let effective = resumed.codex.config_snapshot().await.sandbox_policy;
    let [explicit_root, scratch @ .., tmpdir] = explicit_temp_roots(&effective) else {
        panic!("expected only the declared root and current temp grants: {effective:?}");
    };
    assert_eq!(explicit_root, &explicit);
    assert_eq!(scratch.len(), usize::from(read_only));
    assert_eq!(
        canonical_tmpdir(tmpdir.as_path()),
        canonical_tmpdir(&fixture.join("current-tmp"))
    );
    let [_, old_scratch @ .., old_tmpdir] = explicit_temp_roots(&previous) else {
        panic!("expected previous declared root and temp grants: {previous:?}");
    };
    assert_eq!(old_scratch.len(), scratch.len());
    assert_ne!(tmpdir, old_tmpdir);
    let messages = permissions_texts(&response.single_request().input());
    assert_eq!(
        messages.len(),
        if read_only { 2 } else { 1 },
        "{messages:?}"
    );
    let current = messages.last().expect("current permissions message");
    assert_eq!(current.contains("$TMPDIR"), !read_only);
    assert!(!current.contains(&format!("`{}`", tmpdir.display())));
    assert!(!current.contains(&format!("`{}`", old_tmpdir.display())));

    let after_rollback = mount_sse_once(&server, sse(vec![ev_completed("after-rollback")])).await;
    resumed
        .codex
        .submit(Op::ThreadRollback { num_turns: 1 })
        .await?;
    wait_for_event(&resumed.codex, |event| {
        matches!(event, EventMsg::ThreadRolledBack(_))
    })
    .await;
    resumed
        .codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "new work after backtracking".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&resumed.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    let rolled_back_messages = permissions_texts(&after_rollback.single_request().input());
    assert_eq!(rolled_back_messages.last(), Some(current));

    for (scratch, old_scratch) in scratch.iter().zip(old_scratch) {
        assert_ne!(scratch, old_scratch);
        assert!(current.contains(&format!("`{}`", scratch.display())));
        assert!(!current.contains(&format!("`{}`", old_scratch.display())));
        std::fs::remove_dir(scratch.as_path())?;
        std::fs::remove_dir(old_scratch.as_path())?;
    }
    Ok(())
}

#[cfg(unix)]
fn explicit_temp_roots(policy: &SandboxPolicy) -> &[AbsolutePathBuf] {
    match policy {
        SandboxPolicy::ReadOnly {
            temp_writable_roots,
        } => temp_writable_roots,
        SandboxPolicy::WorkspaceWrite { writable_roots, .. } => writable_roots,
        _ => panic!("sandbox did not carry temp roots: {policy:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn permissions_message_added_on_override_change() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let req1 = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-1"), ev_completed("resp-1")]),
    )
    .await;
    let req2 = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-2"), ev_completed("resp-2")]),
    )
    .await;

    let mut builder = test_codex().with_config(move |config| {
        config.approval_policy = Constrained::allow_any(AskForApproval::OnRequest);
    });
    let test = builder.build(&server).await?;

    test.codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "hello 1".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&test.codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    test.codex
        .submit(Op::OverrideTurnContext {
            cwd: None,
            approval_policy: Some(AskForApproval::Never),
            sandbox_policy: None,
            windows_sandbox_level: None,
            model: None,
            effort: None,
            summary: None,
            collaboration_mode: None,
            personality: None,
            service_tier: None,
        })
        .await?;

    test.codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "hello 2".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&test.codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let body1 = req1.single_request().body_json();
    let body2 = req2.single_request().body_json();
    let input1 = body1["input"].as_array().expect("input array");
    let input2 = body2["input"].as_array().expect("input array");
    let permissions_1 = permissions_texts(input1);
    let permissions_2 = permissions_texts(input2);

    assert_eq!(permissions_1.len(), 1);
    assert_eq!(permissions_2.len(), 2);
    let unique = permissions_2.into_iter().collect::<HashSet<String>>();
    assert_eq!(unique.len(), 2);

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn permissions_message_not_added_when_no_change() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let req1 = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-1"), ev_completed("resp-1")]),
    )
    .await;
    let req2 = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-2"), ev_completed("resp-2")]),
    )
    .await;

    let mut builder = test_codex().with_config(move |config| {
        config.approval_policy = Constrained::allow_any(AskForApproval::OnRequest);
    });
    let test = builder.build(&server).await?;

    test.codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "hello 1".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&test.codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    test.codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "hello 2".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&test.codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let body1 = req1.single_request().body_json();
    let body2 = req2.single_request().body_json();
    let input1 = body1["input"].as_array().expect("input array");
    let input2 = body2["input"].as_array().expect("input array");
    let permissions_1 = permissions_texts(input1);
    let permissions_2 = permissions_texts(input2);

    assert_eq!(permissions_1.len(), 1);
    assert_eq!(permissions_2.len(), 1);
    assert_eq!(permissions_1, permissions_2);

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resume_replays_permissions_messages() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let _req1 = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-1"), ev_completed("resp-1")]),
    )
    .await;
    let _req2 = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-2"), ev_completed("resp-2")]),
    )
    .await;
    let req3 = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-3"), ev_completed("resp-3")]),
    )
    .await;

    let mut builder = test_codex().with_config(|config| {
        config.approval_policy = Constrained::allow_any(AskForApproval::OnRequest);
    });
    let initial = builder.build(&server).await?;
    let rollout_path = initial
        .session_configured
        .rollout_path
        .clone()
        .expect("rollout path");
    let home = initial.home.clone();

    initial
        .codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "hello 1".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&initial.codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    initial
        .codex
        .submit(Op::OverrideTurnContext {
            cwd: None,
            approval_policy: Some(AskForApproval::Never),
            sandbox_policy: None,
            windows_sandbox_level: None,
            model: None,
            effort: None,
            summary: None,
            collaboration_mode: None,
            personality: None,
            service_tier: None,
        })
        .await?;

    initial
        .codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "hello 2".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&initial.codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let resumed = builder.resume(&server, home, rollout_path).await?;
    resumed
        .codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "after resume".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&resumed.codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let body3 = req3.single_request().body_json();
    let input = body3["input"].as_array().expect("input array");
    let permissions = permissions_texts(input);
    assert_eq!(permissions.len(), 3);
    let unique = permissions.into_iter().collect::<HashSet<String>>();
    assert_eq!(unique.len(), 2);

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resume_and_fork_append_permissions_messages() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let _req1 = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-1"), ev_completed("resp-1")]),
    )
    .await;
    let req2 = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-2"), ev_completed("resp-2")]),
    )
    .await;
    let req3 = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-3"), ev_completed("resp-3")]),
    )
    .await;
    let req4 = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-4"), ev_completed("resp-4")]),
    )
    .await;

    let mut builder = test_codex().with_config(|config| {
        config.approval_policy = Constrained::allow_any(AskForApproval::OnRequest);
    });
    let initial = builder.build(&server).await?;
    let rollout_path = initial
        .session_configured
        .rollout_path
        .clone()
        .expect("rollout path");
    let home = initial.home.clone();

    initial
        .codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "hello 1".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&initial.codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    initial
        .codex
        .submit(Op::OverrideTurnContext {
            cwd: None,
            approval_policy: Some(AskForApproval::Never),
            sandbox_policy: None,
            windows_sandbox_level: None,
            model: None,
            effort: None,
            summary: None,
            collaboration_mode: None,
            personality: None,
            service_tier: None,
        })
        .await?;

    initial
        .codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "hello 2".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&initial.codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let body2 = req2.single_request().body_json();
    let input2 = body2["input"].as_array().expect("input array");
    let permissions_base = permissions_texts(input2);
    assert_eq!(permissions_base.len(), 2);

    builder = builder.with_config(|config| {
        config.approval_policy = Constrained::allow_any(AskForApproval::UnlessTrusted);
    });
    let resumed = builder.resume(&server, home, rollout_path.clone()).await?;
    resumed
        .codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "after resume".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&resumed.codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let body3 = req3.single_request().body_json();
    let input3 = body3["input"].as_array().expect("input array");
    let permissions_resume = permissions_texts(input3);
    assert_eq!(permissions_resume.len(), permissions_base.len() + 1);
    assert_eq!(
        &permissions_resume[..permissions_base.len()],
        permissions_base.as_slice()
    );
    assert!(!permissions_base.contains(permissions_resume.last().expect("new permissions")));

    let mut fork_config = initial.config.clone();
    fork_config.approval_policy = Constrained::allow_any(AskForApproval::UnlessTrusted);
    let forked = initial
        .thread_manager
        .fork_thread(usize::MAX, fork_config, rollout_path)
        .await?;
    forked
        .thread
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "after fork".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&forked.thread, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let body4 = req4.single_request().body_json();
    let input4 = body4["input"].as_array().expect("input array");
    let permissions_fork = permissions_texts(input4);
    assert_eq!(permissions_fork.len(), permissions_base.len() + 2);
    assert_eq!(
        &permissions_fork[..permissions_base.len()],
        permissions_base.as_slice()
    );
    let new_permissions = &permissions_fork[permissions_base.len()..];
    assert_eq!(new_permissions.len(), 2);
    assert_eq!(new_permissions[0], new_permissions[1]);
    assert!(!permissions_base.contains(&new_permissions[0]));

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn permissions_message_includes_writable_roots() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let req = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-1"), ev_completed("resp-1")]),
    )
    .await;
    let writable = TempDir::new()?;
    let writable_root = AbsolutePathBuf::try_from(writable.path())?;
    let sandbox_policy = SandboxPolicy::WorkspaceWrite {
        writable_roots: vec![writable_root],
        network_access: false,
        exclude_tmpdir_env_var: false,
        exclude_slash_tmp: false,
    };
    let sandbox_policy_for_config = sandbox_policy.clone();

    let mut builder = test_codex().with_config(move |config| {
        config.approval_policy = Constrained::allow_any(AskForApproval::OnRequest);
        config.sandbox_policy = Constrained::allow_any(sandbox_policy_for_config);
    });
    let test = builder.build(&server).await?;

    test.codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "hello".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&test.codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    let body = req.single_request().body_json();
    let input = body["input"].as_array().expect("input array");
    let permissions = permissions_texts(input);
    let expected = DeveloperInstructions::from_policy(
        &sandbox_policy,
        AskForApproval::OnRequest,
        &Policy::empty(),
        test.config.cwd.as_path(),
    )
    .into_text();
    // Normalize line endings to handle Windows vs Unix differences
    let normalize_line_endings = |s: &str| s.replace("\r\n", "\n");
    let expected_normalized = normalize_line_endings(&expected);
    let actual_normalized: Vec<String> = permissions
        .iter()
        .map(|s| normalize_line_endings(s))
        .collect();
    assert_eq!(actual_normalized, vec![expected_normalized]);

    Ok(())
}
