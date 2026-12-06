#![cfg(not(target_os = "windows"))]

use std::sync::Arc;

use anyhow::Result;
use codex_core::CodexAuth;
use codex_core::ThreadManager;
use codex_core::config::types::CompactionMode;
use codex_core::config::types::ResponsesTransport;
use codex_core::protocol::AskForApproval;
use codex_core::protocol::EventMsg;
use codex_core::protocol::Op;
use codex_core::protocol::SandboxPolicy;
use codex_protocol::config_types::ReasoningSummary;
use codex_protocol::openai_models::ModelsResponse;
use codex_protocol::user_input::UserInput;
use core_test_support::load_default_config_for_test;
use core_test_support::responses;
use core_test_support::responses::WebSocketConnectionConfig;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_local_shell_call;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::sse;
use core_test_support::responses::sse_response;
use core_test_support::responses::start_websocket_server_with_headers;
use core_test_support::skip_if_no_network_unless_localhost;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use serde_json::json;
use tempfile::TempDir;
use wiremock::MockServer;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refresh_models_on_models_etag_mismatch_and_avoid_duplicate_models_fetch() -> Result<()> {
    skip_if_no_network_unless_localhost!(Ok(()));

    const ETAG_1: &str = "\"models-etag-1\"";
    const ETAG_2: &str = "\"models-etag-2\"";
    const CALL_ID: &str = "local-shell-call-1";

    let server = MockServer::start().await;

    // 1) On spawn, Codex fetches /models and stores the ETag.
    let spawn_models_mock = responses::mount_models_once_with_etag(
        &server,
        ModelsResponse { models: Vec::new() },
        ETAG_1,
    )
    .await;

    let auth = CodexAuth::create_dummy_chatgpt_auth_for_testing();
    let mut builder = test_codex()
        .with_auth(auth)
        .with_model("gpt-5")
        .with_config(|config| {
            // Keep this test deterministic: no request retries, and a small stream retry budget.
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        });

    let test = builder.build(&server).await?;
    let codex = Arc::clone(&test.codex);
    let cwd = Arc::clone(&test.cwd);
    let session_model = test.session_configured.model.clone();

    assert_eq!(spawn_models_mock.requests().len(), 1);
    assert_eq!(spawn_models_mock.single_request_path(), "/v1/models");

    // 2) If the server sends a different X-Models-Etag on /responses, Codex refreshes /models.
    let refresh_models_mock = responses::mount_models_once_with_etag(
        &server,
        ModelsResponse { models: Vec::new() },
        ETAG_2,
    )
    .await;

    // First /responses request (user message) succeeds and returns a tool call.
    // It also includes a mismatched X-Models-Etag, which should trigger a /models refresh.
    let first_response_body = sse(vec![
        ev_response_created("resp-1"),
        ev_local_shell_call(CALL_ID, "completed", vec!["/bin/echo", "etag ok"]),
        ev_completed("resp-1"),
    ]);
    responses::mount_response_once(
        &server,
        sse_response(first_response_body).insert_header("X-Models-Etag", ETAG_2),
    )
    .await;

    // Second /responses request (tool output) includes the same X-Models-Etag; Codex should not
    // refetch /models again after it has already refreshed the catalog.
    let completion_response_body = sse(vec![
        ev_response_created("resp-2"),
        ev_assistant_message("msg-1", "done"),
        ev_completed("resp-2"),
    ]);
    let tool_output_mock = responses::mount_response_once(
        &server,
        sse_response(completion_response_body).insert_header("X-Models-Etag", ETAG_2),
    )
    .await;

    codex
        .submit(Op::UserTurn {
            items: vec![UserInput::Text {
                text: "please run a tool".into(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
            cwd: cwd.path().to_path_buf(),
            approval_policy: AskForApproval::Never,
            sandbox_policy: SandboxPolicy::DangerFullAccess,
            model: session_model,
            effort: None,
            summary: Some(ReasoningSummary::Auto),
            collaboration_mode: None,
            personality: None,
            service_tier: None,
        })
        .await?;

    let _ = wait_for_event(&codex, |ev| matches!(ev, EventMsg::TurnComplete(_))).await;

    // Assert /models was refreshed exactly once after the X-Models-Etag mismatch.
    assert_eq!(refresh_models_mock.requests().len(), 1);
    assert_eq!(refresh_models_mock.single_request_path(), "/v1/models");
    let refresh_req = refresh_models_mock
        .requests()
        .into_iter()
        .next()
        .expect("one request");
    // Ensure Codex includes client_version on refresh. (This is a stable signal that we're using the /models client.)
    assert!(
        refresh_req
            .url
            .query_pairs()
            .any(|(k, _)| k == "client_version"),
        "expected /models refresh to include client_version query param"
    );

    // Assert the tool output /responses request succeeded and did not trigger another /models fetch.
    let tool_req = tool_output_mock.single_request();
    let _ = tool_req.function_call_output(CALL_ID);
    assert_eq!(refresh_models_mock.requests().len(), 1);

    Ok(())
}

#[test_case::test_case(None; "ordinary first request")]
#[test_case::test_case(Some(CompactionMode::Auto); "remote streaming compaction first")]
#[test_case::test_case(Some(CompactionMode::Local); "local compaction first")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_catalog_etag_is_not_replayed_after_newer_response_metadata(
    first_compaction: Option<CompactionMode>,
) -> Result<()> {
    skip_if_no_network_unless_localhost!(Ok(()));

    const FIRST: &str = "\"first-handshake\"";
    const NEWER: &str = "\"newer-response\"";
    const RECONNECTED: &str = "\"reconnected-handshake\"";
    let reply = |id| {
        vec![
            ev_response_created(id),
            ev_assistant_message(id, "Done"),
            ev_completed(id),
        ]
    };
    let first_response = if first_compaction == Some(CompactionMode::Auto) {
        vec![
            ev_response_created("first"),
            json!({
                "type": "response.output_item.done",
                "item": {"type": "compaction", "encrypted_content": "summary"}
            }),
            ev_completed("first"),
        ]
    } else {
        reply("first")
    };
    let mut updated_response = reply("second");
    updated_response.insert(
        0,
        json!({"type": "codex.response.metadata", "headers": {"X-Models-Etag": NEWER}}),
    );
    let ws = start_websocket_server_with_headers(vec![
        WebSocketConnectionConfig {
            requests: vec![first_response, updated_response, reply("third")],
            response_headers: vec![("x-models-etag".into(), FIRST.into())],
            keep_open: false,
        },
        WebSocketConnectionConfig {
            requests: vec![reply("fourth")],
            response_headers: vec![("x-models-etag".into(), RECONNECTED.into())],
            keep_open: false,
        },
    ])
    .await;
    let models = MockServer::start().await;
    let catalog = ModelsResponse { models: Vec::new() };
    let startup =
        responses::mount_models_once_with_etag(&models, catalog.clone(), "\"startup\"").await;
    let home = TempDir::new()?;
    let mut config = load_default_config_for_test(&home).await;
    config.model = Some("gpt-6.1-sol".into());
    let mut discovery_provider = config.model_provider.clone();
    discovery_provider.base_url = Some(format!("{}/v1", models.uri()));
    config.model_provider.base_url = Some(format!("{}/v1", ws.uri()));
    config.model_provider.supports_websockets = true;
    config.model_provider.request_max_retries = Some(0);
    config.model_provider.stream_max_retries = Some(1);
    config.responses_transport = ResponsesTransport::Auto;
    config.compaction_mode = first_compaction.unwrap_or_default();
    let manager = ThreadManager::with_models_provider_and_home(
        CodexAuth::create_dummy_chatgpt_auth_for_testing(),
        discovery_provider,
        config.codex_home.clone(),
    );
    let thread = manager.start_thread(config).await?.thread;
    assert_eq!(startup.requests().len(), 1);

    for (text, etag, catalog_requests) in [
        ("first", Some(FIRST), 2),
        ("second", Some(NEWER), 3),
        ("third", None, 3),
        ("fourth", Some(RECONNECTED), 4),
    ] {
        let mock = match etag {
            Some(etag) => {
                Some(responses::mount_models_once_with_etag(&models, catalog.clone(), etag).await)
            }
            None => None,
        };
        let op = if text == "first" && first_compaction.is_some() {
            Op::Compact
        } else {
            Op::UserInput {
                items: vec![UserInput::Text {
                    text: text.into(),
                    text_elements: Vec::new(),
                }],
                final_output_json_schema: None,
            }
        };
        thread.submit(op).await?;
        wait_for_event(&thread, |event| match event {
            EventMsg::Error(error) => panic!("turn {text} failed: {}", error.message),
            EventMsg::TurnComplete(_) => true,
            _ => false,
        })
        .await;
        if let Some(mock) = mock {
            assert_eq!(mock.single_request_path(), "/v1/models");
        }
        assert_eq!(
            models.received_requests().await.unwrap_or_default().len(),
            catalog_requests,
            "unexpected catalog fetch count after {text}",
        );
    }
    assert_eq!(ws.handshakes().len(), 2);
    assert_eq!(
        ws.connections().iter().map(Vec::len).collect::<Vec<_>>(),
        [3, 1]
    );
    thread.submit(Op::Shutdown).await?;
    wait_for_event(&thread, |event| matches!(event, EventMsg::ShutdownComplete)).await;
    ws.shutdown().await;
    Ok(())
}
