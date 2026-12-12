#![allow(clippy::expect_used, clippy::unwrap_used)]
use codex_core::AuthManager;
use codex_core::CodexAuth;
use codex_core::ContentItem;
use codex_core::ModelClient;
use codex_core::ModelClientSession;
use codex_core::ModelProviderInfo;
use codex_core::Prompt;
use codex_core::ResponseEvent;
use codex_core::ResponseItem;
use codex_core::WireApi;
use codex_core::X_RESPONSESAPI_INCLUDE_TIMING_METRICS_HEADER;
use codex_core::error::CodexErr;
use codex_core::features::Feature;
use codex_core::models_manager::manager::ModelsManager;
use codex_core::models_manager::overlay::ModelOverlay;
use codex_core::models_manager::overlay::ModelOverlayEntry;
use codex_core::protocol::AskForApproval;
use codex_core::protocol::EventMsg;
use codex_core::protocol::Op;
use codex_core::protocol::SandboxPolicy;
use codex_core::protocol::SessionSource;
use codex_otel::OtelManager;
use codex_otel::TelemetryAuthMode;
use codex_otel::metrics::MetricsClient;
use codex_otel::metrics::MetricsConfig;
use codex_protocol::ThreadId;
use codex_protocol::account::PlanType;
use codex_protocol::config_types::ReasoningSummary;
use codex_protocol::models::BaseInstructions;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ReasoningEffort as ReasoningEffortConfig;
use codex_protocol::user_input::UserInput;
use core_test_support::load_default_config_for_test;
use core_test_support::responses::WebSocketConnectionConfig;
use core_test_support::responses::WebSocketTestServer;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_function_call;
use core_test_support::responses::ev_message_item_added;
use core_test_support::responses::ev_output_text_delta;
use core_test_support::responses::ev_reasoning_item;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::responses::start_websocket_server;
use core_test_support::responses::start_websocket_server_with_headers;
use core_test_support::skip_if_no_network_unless_localhost;
use core_test_support::test_codex::TestCodex;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use futures::StreamExt;
use opentelemetry_sdk::metrics::InMemoryMetricExporter;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tracing_test::traced_test;

const MODEL: &str = "gpt-5.2-codex";
const OPENAI_BETA_HEADER: &str = "OpenAI-Beta";
const ORIGINATOR_HEADER: &str = "originator";
const USER_AGENT_HEADER: &str = "user-agent";
const X_CODEX_TURN_STATE_HEADER: &str = "x-codex-turn-state";
const WS_V2_BETA_HEADER_VALUE: &str = "responses_websockets=2026-02-06";

struct WebsocketTestHarness {
    _codex_home: TempDir,
    client: ModelClient,
    model_info: ModelInfo,
    effort: Option<ReasoningEffortConfig>,
    summary: Option<ReasoningSummary>,
    otel_manager: OtelManager,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_streams_request() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![vec![vec![
        ev_response_created("resp-1"),
        ev_completed("resp-1"),
    ]]])
    .await;

    let harness = websocket_harness(&server).await;
    let mut client_session = harness.client.new_session();
    let prompt = prompt_with_input(vec![message_item("hello")]);

    stream_until_complete(&mut client_session, &harness, &prompt).await;

    let connection = server.single_connection();
    assert_eq!(connection.len(), 1);
    let body = connection.first().expect("missing request").body_json();

    assert_eq!(body["type"].as_str(), Some("response.create"));
    assert_eq!(body["model"].as_str(), Some(MODEL));
    assert_eq!(body["stream"], serde_json::Value::Bool(true));
    assert_eq!(body["input"].as_array().map(Vec::len), Some(1));
    let handshake = server.single_handshake();
    assert_eq!(
        handshake.header(OPENAI_BETA_HEADER),
        Some(WS_V2_BETA_HEADER_VALUE.to_string())
    );
    assert_eq!(
        handshake.header(ORIGINATOR_HEADER),
        Some(codex_core::default_client::originator().value)
    );
    assert_eq!(
        handshake.header(USER_AGENT_HEADER),
        Some(codex_core::default_client::get_codex_user_agent())
    );

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[traced_test]
async fn responses_websocket_emits_websocket_telemetry_events() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![vec![vec![
        ev_response_created("resp-1"),
        ev_completed("resp-1"),
    ]]])
    .await;

    let harness = websocket_harness(&server).await;
    harness.otel_manager.reset_runtime_metrics();
    let mut client_session = harness.client.new_session();
    let prompt = prompt_with_input(vec![message_item("hello")]);

    stream_until_complete(&mut client_session, &harness, &prompt).await;

    tokio::time::sleep(Duration::from_millis(10)).await;

    let summary = harness
        .otel_manager
        .runtime_metrics_summary()
        .expect("runtime metrics summary");
    assert_eq!(summary.api_calls.count, 0);
    assert_eq!(summary.streaming_events.count, 0);
    assert_eq!(summary.websocket_calls.count, 1);
    assert_eq!(summary.websocket_events.count, 2);

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_includes_timing_metrics_header_when_runtime_metrics_enabled() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![vec![vec![
        ev_response_created("resp-1"),
        serde_json::json!({
            "type": "responsesapi.websocket_timing",
            "timing_metrics": {
                "responses_duration_excl_engine_and_client_tool_time_ms": 120,
                "engine_service_total_ms": 450
            }
        }),
        ev_completed("resp-1"),
    ]]])
    .await;

    let harness = websocket_harness_with_runtime_metrics(&server, true).await;
    harness.otel_manager.reset_runtime_metrics();
    let mut client_session = harness.client.new_session();
    let prompt = prompt_with_input(vec![message_item("hello")]);

    stream_until_complete(&mut client_session, &harness, &prompt).await;
    tokio::time::sleep(Duration::from_millis(10)).await;

    let handshake = server.single_handshake();
    assert_eq!(
        handshake.header(X_RESPONSESAPI_INCLUDE_TIMING_METRICS_HEADER),
        Some("true".to_string())
    );

    let summary = harness
        .otel_manager
        .runtime_metrics_summary()
        .expect("runtime metrics summary");
    assert_eq!(summary.responses_api_overhead_ms, 120);
    assert_eq!(summary.responses_api_inference_time_ms, 450);

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_omits_timing_metrics_header_when_runtime_metrics_disabled() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![vec![vec![
        ev_response_created("resp-1"),
        ev_completed("resp-1"),
    ]]])
    .await;

    let harness = websocket_harness_with_runtime_metrics(&server, false).await;
    let mut client_session = harness.client.new_session();
    let prompt = prompt_with_input(vec![message_item("hello")]);

    stream_until_complete(&mut client_session, &harness, &prompt).await;

    let handshake = server.single_handshake();
    assert_eq!(
        handshake.header(X_RESPONSESAPI_INCLUDE_TIMING_METRICS_HEADER),
        None
    );

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_emits_reasoning_included_event() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server_with_headers(vec![WebSocketConnectionConfig {
        requests: vec![vec![ev_response_created("resp-1"), ev_completed("resp-1")]],
        response_headers: vec![("X-Reasoning-Included".to_string(), "true".to_string())],
        keep_open: false,
    }])
    .await;

    let harness = websocket_harness(&server).await;
    let mut client_session = harness.client.new_session();
    let prompt = prompt_with_input(vec![message_item("hello")]);

    let mut stream = client_session
        .stream(
            &prompt,
            &harness.model_info,
            &harness.otel_manager,
            harness.effort,
            harness.summary,
            None,
            None,
        )
        .await
        .expect("websocket stream failed");

    let mut saw_reasoning_included = false;
    while let Some(event) = stream.next().await {
        match event.expect("event") {
            ResponseEvent::ServerReasoningIncluded(true) => {
                saw_reasoning_included = true;
            }
            ResponseEvent::Completed { .. } => break,
            _ => {}
        }
    }

    assert!(saw_reasoning_included);
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_emits_server_model_event() {
    let server = start_websocket_server_with_headers(vec![WebSocketConnectionConfig {
        requests: vec![vec![ev_response_created("resp-1"), ev_completed("resp-1")]],
        response_headers: vec![("OpenAI-Model".to_string(), "gpt-5.3-codex".to_string())],
        keep_open: false,
    }])
    .await;

    let harness = websocket_harness(&server).await;
    let mut client_session = harness.client.new_session();
    let prompt = prompt_with_input(vec![message_item("hello")]);

    let mut stream = client_session
        .stream(
            &prompt,
            &harness.model_info,
            &harness.otel_manager,
            harness.effort,
            harness.summary,
            None,
            None,
        )
        .await
        .expect("websocket stream failed");

    let mut saw_server_model = None;
    while let Some(event) = stream.next().await {
        match event.expect("event") {
            ResponseEvent::ServerModel(model) => {
                saw_server_model = Some(model);
            }
            ResponseEvent::Completed { .. } => break,
            _ => {}
        }
    }

    assert_eq!(saw_server_model.as_deref(), Some("gpt-5.3-codex"));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_emits_rate_limit_events() {
    skip_if_no_network_unless_localhost!();

    let rate_limit_event = json!({
        "type": "codex.rate_limits",
        "plan_type": "plus",
        "rate_limits": {
            "allowed": true,
            "limit_reached": false,
            "primary": {
                "used_percent": 42,
                "window_minutes": 60,
                "reset_at": 1700000000
            },
            "secondary": null
        },
        "code_review_rate_limits": null,
        "credits": {
            "has_credits": true,
            "unlimited": false,
            "balance": "123"
        },
        "promo": null
    });

    let server = start_websocket_server_with_headers(vec![WebSocketConnectionConfig {
        requests: vec![vec![
            rate_limit_event,
            ev_response_created("resp-1"),
            ev_completed("resp-1"),
        ]],
        response_headers: vec![
            ("X-Models-Etag".to_string(), "etag-123".to_string()),
            ("X-Reasoning-Included".to_string(), "true".to_string()),
        ],
        keep_open: false,
    }])
    .await;

    let harness = websocket_harness(&server).await;
    let mut client_session = harness.client.new_session();
    let prompt = prompt_with_input(vec![message_item("hello")]);

    let mut stream = client_session
        .stream(
            &prompt,
            &harness.model_info,
            &harness.otel_manager,
            harness.effort,
            harness.summary,
            None,
            None,
        )
        .await
        .expect("websocket stream failed");

    let mut saw_rate_limits = None;
    let mut saw_models_etag = None;
    let mut saw_reasoning_included = false;

    while let Some(event) = stream.next().await {
        match event.expect("event") {
            ResponseEvent::RateLimits(snapshot) => {
                saw_rate_limits = Some(snapshot);
            }
            ResponseEvent::ModelsEtag(etag) => {
                saw_models_etag = Some(etag);
            }
            ResponseEvent::ServerReasoningIncluded(true) => {
                saw_reasoning_included = true;
            }
            ResponseEvent::Completed { .. } => break,
            _ => {}
        }
    }

    let rate_limits = saw_rate_limits.expect("missing rate limits");
    let primary = rate_limits.primary.expect("missing primary window");
    assert_eq!(primary.used_percent, 42.0);
    assert_eq!(primary.window_minutes, Some(60));
    assert_eq!(primary.resets_at, Some(1_700_000_000));
    assert_eq!(rate_limits.plan_type, Some(PlanType::Plus));
    let credits = rate_limits.credits.expect("missing credits");
    assert!(credits.has_credits);
    assert!(!credits.unlimited);
    assert_eq!(credits.balance.as_deref(), Some("123"));
    assert_eq!(saw_models_etag.as_deref(), Some("etag-123"));
    assert!(saw_reasoning_included);

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_invalid_request_error_with_status_is_forwarded() {
    skip_if_no_network_unless_localhost!();

    let invalid_request_error = json!({
        "type": "error",
        "status": 400,
        "error": {
            "type": "invalid_request_error",
            "message": "Model does not support image inputs"
        }
    });

    let server = start_websocket_server(vec![vec![vec![invalid_request_error]]]).await;
    let harness = websocket_harness(&server).await;
    let mut client_session = harness.client.new_session();
    let prompt = prompt_with_input(vec![message_item("hello")]);

    let err = stream_until_error(&mut client_session, &harness, &prompt).await;

    match err {
        CodexErr::InvalidRequest(message) => {
            assert!(message.contains("Model does not support image inputs"));
        }
        other => panic!("unexpected websocket error: {other:?}"),
    }

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_connection_limit_error_reconnects_and_completes() {
    skip_if_no_network_unless_localhost!();

    let websocket_connection_limit_error = json!({
        "type": "error",
        "status": 400,
        "error": {
            "type": "invalid_request_error",
            "code": "websocket_connection_limit_reached",
            "message": "Responses websocket connection limit reached (60 minutes). Create a new websocket connection to continue."
        }
    });

    let server = start_websocket_server(vec![
        vec![vec![websocket_connection_limit_error]],
        vec![vec![ev_response_created("resp-1"), ev_completed("resp-1")]],
    ])
    .await;
    let harness = websocket_harness(&server).await;
    let mut client_session = harness.client.new_session();
    let prompt = prompt_with_input(vec![message_item("hello")]);

    let err = stream_until_error(&mut client_session, &harness, &prompt).await;
    match err {
        CodexErr::Stream(message, None) => {
            assert!(message.contains("Responses websocket connection limit reached"));
        }
        other => panic!("unexpected websocket error: {other:?}"),
    }

    stream_until_complete(&mut client_session, &harness, &prompt).await;

    let connections = server.connections();
    assert_eq!(connections.len(), 2);
    assert_eq!(connections.iter().map(Vec::len).sum::<usize>(), 2);

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_uses_incremental_create_on_prefix() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![vec![
        vec![
            ev_response_created("resp-1"),
            ev_assistant_message("msg-1", "assistant output"),
            ev_completed("resp-1"),
        ],
        vec![ev_response_created("resp-2"), ev_completed("resp-2")],
    ]])
    .await;

    let harness = websocket_harness(&server).await;
    let mut client_session = harness.client.new_session();
    let prompt_one =
        prompt_with_input_and_instructions(vec![message_item("hello")], "stable instructions");
    let prompt_two = prompt_with_input_and_instructions(
        vec![
            message_item("hello"),
            assistant_message_item("msg-1", "assistant output"),
            message_item("second"),
        ],
        "stable instructions",
    );

    stream_until_complete(&mut client_session, &harness, &prompt_one).await;
    stream_until_complete(&mut client_session, &harness, &prompt_two).await;

    let connection = server.single_connection();
    assert_eq!(connection.len(), 2);
    let first = connection.first().expect("missing request").body_json();
    let second = connection.get(1).expect("missing request").body_json();

    assert_eq!(first["type"].as_str(), Some("response.create"));
    assert_eq!(first["model"].as_str(), Some(MODEL));
    assert_eq!(first["stream"], serde_json::Value::Bool(true));
    assert_eq!(
        core_test_support::responses::base_instructions_text(&first),
        "stable instructions"
    );
    assert_eq!(first["input"].as_array().map(Vec::len), Some(2));
    assert!(second.get("instructions").is_none());
    assert_eq!(second["type"].as_str(), Some("response.create"));
    assert_eq!(second["previous_response_id"].as_str(), Some("resp-1"));
    assert_eq!(
        second["input"],
        serde_json::to_value(&prompt_two.input[2..]).expect("serialize incremental items")
    );

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_forwards_turn_metadata_on_initial_and_incremental_create() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![vec![
        vec![
            ev_response_created("resp-1"),
            ev_assistant_message("msg-1", "assistant output"),
            ev_completed("resp-1"),
        ],
        vec![ev_response_created("resp-2"), ev_completed("resp-2")],
    ]])
    .await;

    let harness = websocket_harness(&server).await;
    let mut client_session = harness.client.new_session();
    let first_turn_metadata =
        r#"{"turn_id":"turn-123","thread_source":"user","sandbox":"workspace-write"}"#;
    let enriched_turn_metadata = r#"{"turn_id":"turn-123","thread_source":"user","sandbox":"workspace-write","workspaces":[{"root_path":"/tmp/repo","latest_git_commit_hash":"abc123","associated_remote_urls":["git@github.com:openai/codex.git"],"has_changes":true}]}"#;
    let prompt_one = prompt_with_input(vec![message_item("hello")]);
    let prompt_two = prompt_with_input(vec![
        message_item("hello"),
        assistant_message_item("msg-1", "assistant output"),
        message_item("second"),
    ]);

    stream_until_complete_with_turn_metadata(
        &mut client_session,
        &harness,
        &prompt_one,
        Some(first_turn_metadata),
    )
    .await;
    stream_until_complete_with_turn_metadata(
        &mut client_session,
        &harness,
        &prompt_two,
        Some(enriched_turn_metadata),
    )
    .await;

    let connection = server.single_connection();
    assert_eq!(connection.len(), 2);
    let first = connection.first().expect("missing request").body_json();
    let second = connection.get(1).expect("missing request").body_json();

    assert_eq!(first["type"].as_str(), Some("response.create"));
    assert_eq!(
        first["client_metadata"]["x-codex-turn-metadata"].as_str(),
        Some(first_turn_metadata)
    );
    assert_eq!(second["type"].as_str(), Some("response.create"));
    assert_eq!(second["previous_response_id"].as_str(), Some("resp-1"));
    assert_eq!(
        second["client_metadata"]["x-codex-turn-metadata"].as_str(),
        Some(enriched_turn_metadata)
    );

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_forwards_turn_state_from_response_metadata() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![vec![
        vec![
            ev_turn_state_metadata("X-Codex-Turn-State", json!("state-a")),
            ev_response_created("resp-1"),
            ev_completed("resp-1"),
        ],
        vec![
            ev_turn_state_metadata("x-codex-turn-state", json!("state-b")),
            ev_response_created("resp-2"),
            ev_completed("resp-2"),
        ],
        vec![ev_response_created("resp-3"), ev_completed("resp-3")],
    ]])
    .await;

    let harness = websocket_harness(&server).await;
    let mut client_session = harness.client.new_session();
    let prompt_one = prompt_with_input(vec![message_item("hello")]);
    let prompt_two = prompt_with_input(vec![message_item("hello"), message_item("second")]);
    let prompt_three = prompt_with_input(vec![
        message_item("hello"),
        message_item("second"),
        message_item("third"),
    ]);

    stream_until_complete(&mut client_session, &harness, &prompt_one).await;
    stream_until_complete(&mut client_session, &harness, &prompt_two).await;
    stream_until_complete(&mut client_session, &harness, &prompt_three).await;

    let connection = server.single_connection();
    assert_eq!(connection.len(), 3);
    let first = connection
        .first()
        .expect("missing first request")
        .body_json();
    let second = connection
        .get(1)
        .expect("missing second request")
        .body_json();
    let third = connection
        .get(2)
        .expect("missing third request")
        .body_json();

    assert_eq!(
        first
            .get("client_metadata")
            .and_then(|metadata| metadata.get(X_CODEX_TURN_STATE_HEADER)),
        None
    );
    assert_eq!(
        second["client_metadata"][X_CODEX_TURN_STATE_HEADER].as_str(),
        Some("state-a")
    );
    assert_eq!(
        third["client_metadata"][X_CODEX_TURN_STATE_HEADER].as_str(),
        Some("state-a")
    );

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_reuses_completed_chain_across_turns() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![vec![
        vec![
            ev_turn_state_metadata("x-codex-turn-state", json!("state-a")),
            ev_response_created("resp-1"),
            ev_assistant_message("msg-1", "first done"),
            ev_completed("resp-1"),
        ],
        vec![
            ev_turn_state_metadata("x-codex-turn-state", json!("state-b")),
            ev_response_created("resp-2"),
            ev_assistant_message("msg-2", "second done"),
            ev_completed("resp-2"),
        ],
        vec![ev_response_created("resp-3"), ev_completed("resp-3")],
    ]])
    .await;

    let mut builder = test_codex();
    let test = builder
        .build_with_websocket_server(&server)
        .await
        .expect("build websocket codex");

    test.submit_turn("first turn")
        .await
        .expect("first turn should complete");
    test.submit_turn("second turn")
        .await
        .expect("second turn should complete");
    test.submit_turn("third turn")
        .await
        .expect("third turn should complete");

    assert_eq!(server.handshakes().len(), 1);
    let connection = server.single_connection();
    assert_eq!(connection.len(), 3);
    assert_eq!(connection[0].body_json().get("previous_response_id"), None);
    for (index, prior, text) in [(1, "resp-1", "second turn"), (2, "resp-2", "third turn")] {
        let request = connection[index].body_json();
        assert_eq!(request["previous_response_id"], prior);
        assert_eq!(request["input"], json!([message_item(text)]));
        assert_eq!(
            request["client_metadata"].get(X_CODEX_TURN_STATE_HEADER),
            None
        );
    }

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_replays_full_history_when_cross_turn_response_is_missing() {
    skip_if_no_network_unless_localhost!();

    let mut answer = ev_assistant_message("msg-1", "first done");
    answer["item"]["encrypted_content"] = json!("opaque");
    let server = start_websocket_server(vec![
        vec![
            vec![ev_response_created("prior"), answer, ev_completed("prior")],
            vec![json!({
                "type": "error", "status": 400,
                "error": {"code": "previous_response_not_found"}
            })],
        ],
        vec![vec![ev_response_created("fresh"), ev_completed("fresh")]],
    ])
    .await;
    let mut builder = test_codex().with_config(|config| {
        config.features.enable(Feature::OutputTokenReplay);
        config.model_provider.stream_max_retries = Some(1);
    });
    let test = builder.build_with_websocket_server(&server).await.unwrap();
    test.submit_turn("first").await.unwrap();
    test.submit_turn("second").await.unwrap();

    assert_eq!(server.handshakes().len(), 2);
    let connections = server.connections();
    assert_eq!(connections.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1]);
    assert_eq!(
        connections[0][1].body_json()["previous_response_id"],
        "prior"
    );
    let retry = connections[1][0].body_json();
    assert_eq!(retry.get("previous_response_id"), None);
    let input = retry["input"].as_array().unwrap();
    assert_eq!(input.last().unwrap(), &json!(message_item("second")));
    assert!(
        input
            .iter()
            .any(|item| item["encrypted_content"] == "opaque")
    );
    assert_eq!(
        &input[..input.len() - 2],
        connections[0][0].body_json()["input"].as_array().unwrap(),
    );

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_resume_reconstructs_history_without_a_cached_chain()
-> anyhow::Result<()> {
    skip_if_no_network_unless_localhost!(Ok(()));
    let mut answer = ev_assistant_message("assistant", "Prior work");
    answer["item"]["encrypted_content"] = json!("opaque-resume");
    let server = start_websocket_server(vec![
        vec![vec![
            ev_response_created("only-live"),
            answer,
            ev_completed("only-live"),
        ]],
        vec![vec![
            ev_response_created("resumed"),
            ev_completed("resumed"),
        ]],
    ])
    .await;
    let placeholder = core_test_support::responses::start_mock_server().await;
    let base_url = format!("{}/v1", server.uri());
    let builder = || {
        let base_url = base_url.clone();
        test_codex().with_config(move |config| {
            config.model_provider.base_url = Some(base_url);
            config.responses_transport = codex_core::config::types::ResponsesTransport::Auto;
            config.features.enable(Feature::OutputTokenReplay);
        })
    };
    let initial = builder().build(&placeholder).await?;
    initial.submit_turn("First request").await?;
    let rollout = initial.codex.rollout_path().unwrap();
    initial.codex.submit(Op::Shutdown).await?;
    wait_for_event(&initial.codex, |event| {
        matches!(event, EventMsg::ShutdownComplete)
    })
    .await;

    let resumed = builder()
        .resume(&placeholder, Arc::clone(&initial.home), rollout)
        .await?;
    resumed.submit_turn("After restart").await?;
    let requests = server.connections();
    assert_eq!(requests.iter().map(Vec::len).collect::<Vec<_>>(), [1, 1]);
    let first = requests[0][0].body_json();
    let replay = requests[1][0].body_json();
    assert_eq!(replay.get("previous_response_id"), None);
    let input = replay["input"].as_array().unwrap();
    assert_eq!(input[0], first["input"][0]);
    assert!(input.contains(&json!(message_item("First request"))));
    assert!(
        input
            .iter()
            .any(|item| item["encrypted_content"] == "opaque-resume")
    );
    assert_eq!(input.last(), Some(&json!(message_item("After restart"))));
    server.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_completion_review_followup_uses_incremental_create() {
    skip_if_no_network_unless_localhost!();

    let plan = r#"{"plan":[{"step":"Verify the review","status":"completed"}]}"#;
    let with_replay = |mut event: serde_json::Value, opaque: &str| {
        event["item"]["encrypted_content"] = json!(opaque);
        event
    };
    let review = |id, evaluation, fix_actions_advised| {
        vec![
            ev_response_created(id),
            with_replay(
                ev_assistant_message(
                    id,
                    &json!({"evaluation": evaluation, "fix_actions_advised": fix_actions_advised})
                        .to_string(),
                ),
                "review-only",
            ),
            ev_completed(id),
        ]
    };
    let server = start_websocket_server(vec![
        vec![
            vec![
                ev_response_created("initial"),
                with_replay(
                    ev_assistant_message("candidate", "Initial complete answer."),
                    "opaque-initial",
                ),
                ev_completed("initial"),
            ],
            vec![
                ev_response_created("followup-1"),
                ev_reasoning_item("reasoning", &["Check the advisory."], &[]),
                with_replay(
                    ev_function_call("plan-1", "update_plan", plan),
                    "opaque-plan-1",
                ),
                ev_completed("followup-1"),
            ],
            vec![
                ev_response_created("followup-2"),
                with_replay(
                    ev_function_call("plan-2", "update_plan", plan),
                    "opaque-plan-2",
                ),
                ev_completed("followup-2"),
            ],
            vec![
                ev_response_created("replacement"),
                with_replay(
                    ev_assistant_message("replacement-answer", "Complete verified replacement."),
                    "opaque-replacement",
                ),
                ev_completed("replacement"),
            ],
            vec![
                ev_response_created("final-replacement"),
                with_replay(
                    ev_assistant_message("final-answer", "Final checked replacement."),
                    "opaque-final",
                ),
                ev_completed("final-replacement"),
            ],
            vec![ev_response_created("new-scope"), ev_completed("new-scope")],
        ],
        vec![review("review-1", "Verify the correction.", true)],
        vec![review("review-2", "Verify the reported coverage.", true)],
        vec![review("review-3", "No further work.", false)],
    ])
    .await;
    let mut builder = test_codex().with_config(|config| {
        config.responses_transport = codex_core::config::types::ResponsesTransport::Auto;
        config.features.enable(Feature::OutputTokenReplay);
        config
            .features
            .enable(Feature::AutoPostTurnCompletionReview);
    });
    let test = builder.build_with_websocket_server(&server).await.unwrap();
    test.submit_turn("Preserve the exact request and complete answer.")
        .await
        .unwrap();
    wait_for_event(&test.codex, |event| match event {
        EventMsg::Error(event) => panic!("review follow-up failed: {}", event.message),
        EventMsg::TurnComplete(event) => {
            event.last_agent_message.as_deref() == Some("Final checked replacement.")
        }
        _ => false,
    })
    .await;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::ExitedReviewMode(event) if event.post_turn_completion_review_output.as_ref().is_some_and(|result| !result.fix_actions_advised))
    }).await;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(event) if event.last_agent_message.is_none())
    }).await;
    test.submit_turn("A new user scope.").await.unwrap();

    let connections = server.connections();
    assert_eq!(
        connections.iter().map(Vec::len).collect::<Vec<_>>(),
        vec![6, 1, 1, 1]
    );
    let initial = connections[0][0].body_json();
    assert!(
        initial["include"]
            .as_array()
            .unwrap()
            .contains(&json!("output.encrypted_content"))
    );
    let followup = connections[0][1].body_json();
    assert_eq!(followup["previous_response_id"], "initial");
    assert_eq!(followup["prompt_cache_key"], initial["prompt_cache_key"]);
    let input = followup["input"].as_array().unwrap();
    assert_eq!(input.len(), 2, "only the advisory and its frame are new");
    let frames = input
        .iter()
        .filter(|item| {
            item["role"] == "developer"
                && item["content"][0]["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("<completed_turn_review_context>"))
        })
        .collect::<Vec<_>>();
    assert_eq!(frames.len(), 1);
    let frame = frames[0]["content"][0]["text"].as_str().unwrap();
    assert!(frame.contains("Preserve the exact request and complete answer."));
    assert!(frame.contains("Initial complete answer."));
    assert!(frame.contains("self-contained final answer"));

    for (index, response_id, call_id) in [(2, "followup-1", "plan-1"), (3, "followup-2", "plan-2")]
    {
        let request = connections[0][index].body_json();
        assert_eq!(request["previous_response_id"], json!(response_id));
        assert_eq!(
            request["input"],
            json!([{
                "type": "function_call_output",
                "call_id": call_id,
                "output": "Plan updated",
            }])
        );
    }
    let repeated = connections[0][4].body_json();
    assert_eq!(repeated["previous_response_id"], "replacement");
    let repeated_input = repeated["input"].as_array().unwrap();
    assert_eq!(repeated_input.len(), 2);
    assert!(
        repeated_input[1]["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("Complete verified replacement."))
    );
    let new_scope = connections[0][5].body_json();
    assert_eq!(new_scope.get("previous_response_id"), None);
    assert_eq!(new_scope["tools"], initial["tools"]);
    let items = new_scope["input"].as_array().unwrap();
    assert_eq!(items[0], initial["input"][0]);
    // A fresh scope drops review frames, not the sampled work that surrounded them.
    let replay = items
        .iter()
        .filter(|item| item["role"] == "assistant" || item["type"] == "function_call")
        .map(|item| &item["encrypted_content"])
        .collect::<Vec<_>>();
    assert_eq!(
        json!(replay),
        json!([
            "opaque-initial",
            "opaque-plan-1",
            "opaque-plan-2",
            "opaque-replacement",
            "opaque-final"
        ])
    );
    assert_eq!(
        items.last(),
        Some(&json!(message_item("A new user scope.")))
    );
    assert!(items.iter().all(|item| {
        !item["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("<completed_turn_review_context>"))
    }));
    test.codex.submit(Op::Shutdown).await.unwrap();
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::ShutdownComplete)
    })
    .await;
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_reconnects_when_cached_connection_was_closed() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![
        vec![vec![
            ev_response_created("resp-1"),
            ev_assistant_message("msg-1", "first done"),
            ev_completed("resp-1"),
        ]],
        vec![vec![ev_response_created("resp-2"), ev_completed("resp-2")]],
    ])
    .await;

    let mut builder = test_codex();
    let test = builder
        .build_with_websocket_server(&server)
        .await
        .expect("build websocket codex");

    test.submit_turn("first turn")
        .await
        .expect("first turn should complete");
    tokio::time::sleep(Duration::from_millis(50)).await;
    test.submit_turn("second turn")
        .await
        .expect("second turn should reconnect and complete");

    let connections = server.connections();
    assert_eq!(connections.len(), 2);
    assert_eq!(connections[0].len(), 1);
    assert_eq!(connections[1].len(), 1);

    let second = connections[1]
        .first()
        .expect("missing reconnected request")
        .body_json();
    assert_eq!(second["type"].as_str(), Some("response.create"));
    assert_eq!(second.get("previous_response_id"), None);

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_pause_continue_reconnects_after_in_flight_response() {
    skip_if_no_network_unless_localhost!();

    let partial = "partial streamed text that must not continue";
    let server = start_websocket_server_with_headers(vec![
        WebSocketConnectionConfig {
            requests: vec![vec![
                ev_response_created("resp-pause"),
                ev_message_item_added("partial-message", ""),
                ev_output_text_delta(partial),
            ]],
            response_headers: Vec::new(),
            keep_open: true,
        },
        WebSocketConnectionConfig {
            requests: vec![vec![
                ev_response_created("resp-continued"),
                ev_completed("resp-continued"),
            ]],
            response_headers: Vec::new(),
            keep_open: false,
        },
    ])
    .await;

    let mut builder = test_codex();
    let test = builder
        .build_with_websocket_server(&server)
        .await
        .expect("build websocket codex");

    submit_user_input(&test, "start pauseable websocket work").await;

    wait_for_event(&test.codex, |event| matches!(event, EventMsg::AgentMessageContentDelta(delta) if delta.delta == partial)).await;
    test.codex.submit(Op::Pause).await.expect("pause turn");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnPaused(_))
    })
    .await;

    test.codex
        .submit(Op::Continue)
        .await
        .expect("continue turn");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnContinued(_))
    })
    .await;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    wait_for_websocket_request_count(&server, 1, 1).await;
    let handshakes = server.handshakes();
    assert_eq!(handshakes.len(), 2);

    let connections = server.connections();
    assert_eq!(connections.len(), 2);
    assert_eq!(connections[0].len(), 1);
    assert_eq!(connections[1].len(), 1);

    let continued = connections[1]
        .first()
        .expect("missing continued request")
        .body_json();
    assert_eq!(continued["type"].as_str(), Some("response.create"));
    assert_eq!(continued.get("previous_response_id"), None);
    let continued_text = continued.to_string();
    assert!(continued_text.contains("start pauseable websocket work"));
    assert!(!continued_text.contains("resp-pause"));
    assert!(!continued_text.contains(partial));

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_compacted_followup_reuses_connection_with_full_create() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![vec![
        vec![
            ev_response_created("resp-1"),
            ev_assistant_message("msg-1", "first done"),
            ev_completed("resp-1"),
        ],
        vec![
            ev_response_created("resp-compact"),
            ev_assistant_message("msg-compact", "compact summary"),
            ev_completed("resp-compact"),
        ],
        vec![ev_response_created("resp-2"), ev_completed("resp-2")],
    ]])
    .await;

    let harness = websocket_harness(&server).await;
    let first_prompt = prompt_with_input(vec![message_item("first turn")]);
    let compact_prompt = prompt_with_input(vec![message_item("summarize the first turn")]);
    let compacted_summary = "COMPACTED SUMMARY: first turn";
    let followup_prompt = prompt_with_input(vec![
        message_item(compacted_summary),
        message_item("second turn after compact"),
    ]);

    {
        let mut session = harness.client.new_session();
        stream_until_complete(&mut session, &harness, &first_prompt).await;
    }
    {
        let mut session = harness.client.new_session();
        stream_until_complete(&mut session, &harness, &compact_prompt).await;
    }
    {
        let mut session = harness.client.new_session();
        stream_until_complete(&mut session, &harness, &followup_prompt).await;
    }

    let connections = server.connections();
    assert_eq!(connections.len(), 1);
    let connection = connections.first().expect("missing connection");
    assert_eq!(connection.len(), 3);

    let compact = connection
        .get(1)
        .expect("missing compact request")
        .body_json();
    let followup = connection
        .get(2)
        .expect("missing post-compact request")
        .body_json();
    assert_eq!(compact.get("previous_response_id"), None);
    assert_eq!(followup["type"].as_str(), Some("response.create"));
    assert_eq!(followup.get("previous_response_id"), None);
    let followup_text = followup.to_string();
    assert!(followup_text.contains(compacted_summary));
    assert!(followup_text.contains("second turn after compact"));

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_cache_is_scoped_by_provider() {
    skip_if_no_network_unless_localhost!();

    let primary_server = start_websocket_server(vec![
        vec![vec![
            ev_response_created("resp-a1"),
            ev_completed("resp-a1"),
        ]],
        vec![vec![
            ev_response_created("resp-a2"),
            ev_completed("resp-a2"),
        ]],
    ])
    .await;
    let secondary_server = start_websocket_server(vec![vec![vec![
        ev_response_created("resp-b1"),
        ev_completed("resp-b1"),
    ]]])
    .await;

    let harness = websocket_harness(&primary_server).await;
    let prompt = prompt_with_input(vec![message_item("hello")]);

    {
        let mut primary_session = harness.client.new_session();
        stream_until_complete(&mut primary_session, &harness, &prompt).await;
    }

    {
        let mut secondary_session = harness
            .client
            .new_session_with_provider(websocket_provider(&secondary_server));
        stream_until_complete(&mut secondary_session, &harness, &prompt).await;
    }

    {
        let mut primary_session = harness.client.new_session();
        stream_until_complete(&mut primary_session, &harness, &prompt).await;
    }

    let primary_connections = primary_server.connections();
    assert_eq!(primary_connections.len(), 2);
    assert_eq!(primary_connections[0].len(), 1);
    assert_eq!(primary_connections[1].len(), 1);

    let secondary_connections = secondary_server.connections();
    assert_eq!(secondary_connections.len(), 1);
    assert_eq!(secondary_connections[0].len(), 1);

    primary_server.shutdown().await;
    secondary_server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_only_provider_turn_retires_the_ordinary_websocket_chain() -> anyhow::Result<()> {
    skip_if_no_network_unless_localhost!(Ok(()));

    const WS_MODEL: &str = "gpt-6.1-sol";
    const HTTP_MODEL: &str = "http-only-model";
    let reply = |id, text| {
        vec![
            ev_response_created(id),
            ev_assistant_message(id, text),
            ev_completed(id),
        ]
    };
    let ws = start_websocket_server_with_headers(vec![
        WebSocketConnectionConfig {
            requests: vec![reply("a1", "First answer"), reply("stale", "Stale route")],
            response_headers: Vec::new(),
            keep_open: true,
        },
        WebSocketConnectionConfig {
            requests: vec![reply("a2", "Final answer")],
            response_headers: Vec::new(),
            keep_open: false,
        },
    ])
    .await;
    let http = start_mock_server().await;
    let http_request = mount_sse_once(&http, sse(reply("b1", "HTTP answer"))).await;
    let mut builder = test_codex().with_model(WS_MODEL).with_config({
        let base_url = format!("{}/v1", http.uri());
        move |config| {
            let mut provider = config.model_provider.clone();
            provider.base_url = Some(base_url);
            provider.supports_websockets = false;
            config.model_providers.insert("http-only".into(), provider);
            config.model_overlay = Some(ModelOverlay {
                models: vec![ModelOverlayEntry {
                    slug: HTTP_MODEL.into(),
                    model_provider: Some("http-only".into()),
                    patch: Default::default(),
                    final_instruction_override: None,
                }],
                ..Default::default()
            });
        }
    });
    let test = builder.build_with_websocket_server(&ws).await?;
    for (model, text) in [
        (WS_MODEL, "first question"),
        (HTTP_MODEL, "HTTP question"),
        (WS_MODEL, "final question"),
    ] {
        test.codex
            .submit(Op::UserTurn {
                items: vec![UserInput::Text {
                    text: text.into(),
                    text_elements: Vec::new(),
                }],
                final_output_json_schema: None,
                cwd: test.cwd.path().to_path_buf(),
                approval_policy: AskForApproval::Never,
                sandbox_policy: SandboxPolicy::DangerFullAccess,
                model: model.into(),
                effort: None,
                summary: None,
                collaboration_mode: None,
                personality: None,
                service_tier: None,
            })
            .await?;
        wait_for_event(&test.codex, |event| match event {
            EventMsg::Error(error) => panic!("turn for {model} failed: {}", error.message),
            EventMsg::TurnComplete(_) => true,
            _ => false,
        })
        .await;
    }

    assert_eq!(
        http_request.single_request().body_json()["model"],
        HTTP_MODEL
    );
    assert_eq!(ws.handshakes().len(), 2);
    let connections = ws.connections();
    assert_eq!(connections.iter().map(Vec::len).collect::<Vec<_>>(), [1, 1]);
    let replay = connections[1][0].body_json();
    assert_eq!(replay["model"], WS_MODEL);
    assert_eq!(replay.get("previous_response_id"), None);
    let items = replay["input"].as_array().unwrap();
    for question in ["first question", "HTTP question", "final question"] {
        assert!(items.contains(&json!(message_item(question))));
    }
    for answer in ["First answer", "HTTP answer"] {
        assert!(
            items.iter().any(|item| {
                item["role"] == "assistant" && item["content"][0]["text"] == answer
            })
        );
    }
    ws.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_does_not_share_connection_between_live_sessions() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![
        vec![vec![ev_response_created("resp-1"), ev_completed("resp-1")]],
        vec![vec![ev_response_created("resp-2"), ev_completed("resp-2")]],
    ])
    .await;

    let harness = websocket_harness(&server).await;
    let prompt = prompt_with_input(vec![message_item("hello")]);

    let mut first_session = harness.client.new_session();
    stream_until_complete(&mut first_session, &harness, &prompt).await;

    let mut second_session = harness.client.new_session();
    stream_until_complete(&mut second_session, &harness, &prompt).await;

    let connections = server.connections();
    assert_eq!(connections.len(), 2);
    assert_eq!(connections[0].len(), 1);
    assert_eq!(connections[1].len(), 1);

    drop(first_session);
    drop(second_session);
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_creates_on_non_prefix() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![vec![
        vec![ev_response_created("resp-1"), ev_completed("resp-1")],
        vec![ev_response_created("resp-2"), ev_completed("resp-2")],
    ]])
    .await;

    let harness = websocket_harness(&server).await;
    let mut client_session = harness.client.new_session();
    let prompt_one = prompt_with_input(vec![message_item("hello")]);
    let prompt_two = prompt_with_input(vec![message_item("different")]);

    stream_until_complete(&mut client_session, &harness, &prompt_one).await;
    stream_until_complete(&mut client_session, &harness, &prompt_two).await;

    let connection = server.single_connection();
    assert_eq!(connection.len(), 2);
    let second = connection.get(1).expect("missing request").body_json();

    assert_eq!(second["type"].as_str(), Some("response.create"));
    assert_eq!(second["model"].as_str(), Some(MODEL));
    assert_eq!(second["stream"], serde_json::Value::Bool(true));
    assert_eq!(
        second["input"],
        serde_json::to_value(&prompt_two.input).unwrap()
    );

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_v2_creates_with_previous_response_id_on_prefix() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![vec![
        vec![
            ev_response_created("resp-1"),
            ev_assistant_message("msg-1", "assistant output"),
            ev_completed("resp-1"),
        ],
        vec![ev_response_created("resp-2"), ev_completed("resp-2")],
    ]])
    .await;

    let harness = websocket_harness(&server).await;
    let mut client_session = harness.client.new_session();
    let prompt_one = prompt_with_input(vec![message_item("hello")]);
    let prompt_two = prompt_with_input(vec![
        message_item("hello"),
        assistant_message_item("msg-1", "assistant output"),
        message_item("second"),
    ]);

    stream_until_complete(&mut client_session, &harness, &prompt_one).await;
    stream_until_complete(&mut client_session, &harness, &prompt_two).await;

    let connection = server.single_connection();
    assert_eq!(connection.len(), 2);
    let second = connection.get(1).expect("missing request").body_json();

    assert_eq!(second["type"].as_str(), Some("response.create"));
    assert_eq!(second["model"].as_str(), Some(MODEL));
    assert_eq!(second["previous_response_id"].as_str(), Some("resp-1"));
    assert_eq!(
        second["input"],
        serde_json::to_value(&prompt_two.input[2..]).unwrap()
    );

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_v2_creates_without_previous_response_id_when_base_instructions_change()
{
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![vec![
        vec![ev_response_created("resp-1"), ev_completed("resp-1")],
        vec![ev_response_created("resp-2"), ev_completed("resp-2")],
    ]])
    .await;

    let harness = websocket_harness(&server).await;
    let mut client_session = harness.client.new_session();
    let prompt_one =
        prompt_with_input_and_instructions(vec![message_item("hello")], "base instructions one");
    let prompt_two = prompt_with_input_and_instructions(
        vec![message_item("hello"), message_item("second")],
        "base instructions two",
    );

    stream_until_complete(&mut client_session, &harness, &prompt_one).await;
    stream_until_complete(&mut client_session, &harness, &prompt_two).await;

    let connection = server.single_connection();
    assert_eq!(connection.len(), 2);
    let first = connection[0].body_json();
    let second = connection[1].body_json();

    assert_eq!(second["type"].as_str(), Some("response.create"));
    assert_eq!(second["previous_response_id"], serde_json::Value::Null);
    assert_eq!(
        core_test_support::responses::base_instructions_text(&second),
        "base instructions two"
    );
    assert_ne!(first["input"][0]["id"], second["input"][0]["id"]);
    assert_eq!(
        &second["input"].as_array().unwrap()[1..],
        serde_json::to_value(&prompt_two.input)
            .unwrap()
            .as_array()
            .unwrap()
    );

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_v2_after_error_uses_full_create_without_previous_response_id() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![
        vec![
            vec![ev_response_created("resp-1"), ev_completed("resp-1")],
            vec![json!({
                "type": "response.failed",
                "response": {
                    "error": {
                        "code": "invalid_prompt",
                        "message": "synthetic websocket failure"
                    }
                }
            })],
        ],
        vec![vec![ev_response_created("resp-3"), ev_completed("resp-3")]],
    ])
    .await;

    let harness = websocket_harness(&server).await;
    let mut session = harness.client.new_session();
    let prompt_one = prompt_with_input(vec![message_item("hello")]);
    let prompt_two = prompt_with_input(vec![message_item("hello"), message_item("second")]);
    let prompt_three = prompt_with_input(vec![
        message_item("hello"),
        message_item("second"),
        message_item("third"),
    ]);

    stream_until_complete(&mut session, &harness, &prompt_one).await;
    let err = stream_until_error(&mut session, &harness, &prompt_two).await;
    match err {
        CodexErr::InvalidRequest(message) => {
            assert!(message.contains("synthetic websocket failure"));
        }
        other => panic!("unexpected websocket error: {other:?}"),
    }
    stream_until_complete(&mut session, &harness, &prompt_three).await;

    let connections = server.connections();
    assert_eq!(connections.len(), 2);
    let first_connection = connections.first().expect("missing first connection");
    assert_eq!(first_connection.len(), 2);

    let first = first_connection
        .first()
        .expect("missing first request")
        .body_json();
    let second = first_connection
        .get(1)
        .expect("missing second request")
        .body_json();
    let third = connections
        .get(1)
        .and_then(|connection| connection.first())
        .expect("missing third request")
        .body_json();

    assert_eq!(first["type"].as_str(), Some("response.create"));
    assert_eq!(second["type"].as_str(), Some("response.create"));
    assert_eq!(second["previous_response_id"].as_str(), Some("resp-1"));
    assert_eq!(third["type"].as_str(), Some("response.create"));
    assert_eq!(third.get("previous_response_id"), None);
    assert_eq!(
        third["input"],
        serde_json::to_value(&prompt_three.input).unwrap()
    );

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_websocket_v2_sets_openai_beta_header() {
    skip_if_no_network_unless_localhost!();

    let server = start_websocket_server(vec![vec![vec![
        ev_response_created("resp-1"),
        ev_completed("resp-1"),
    ]]])
    .await;

    let harness = websocket_harness(&server).await;
    let mut client_session = harness.client.new_session();
    let prompt = prompt_with_input(vec![message_item("hello")]);

    stream_until_complete(&mut client_session, &harness, &prompt).await;

    let handshake = server.single_handshake();
    assert_eq!(
        handshake.header(OPENAI_BETA_HEADER),
        Some(WS_V2_BETA_HEADER_VALUE.to_string())
    );

    server.shutdown().await;
}

fn message_item(text: &str) -> ResponseItem {
    ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "user".into(),
        content: vec![ContentItem::InputText { text: text.into() }],
        end_turn: None,
        phase: None,
    }
}

fn assistant_message_item(id: &str, text: &str) -> ResponseItem {
    ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: Some(id.to_string()),
        role: "assistant".into(),
        content: vec![ContentItem::OutputText {
            annotations: None,
            logprobs: None,
            text: text.into(),
        }],
        end_turn: None,
        phase: None,
    }
}

fn ev_turn_state_metadata(header_name: &str, value: serde_json::Value) -> serde_json::Value {
    let mut headers = serde_json::Map::new();
    headers.insert(header_name.to_string(), value);
    json!({
        "type": "response.metadata",
        "headers": headers,
    })
}

fn prompt_with_input(input: Vec<ResponseItem>) -> Prompt {
    prompt_with_input_and_instructions(input, "")
}

fn prompt_with_input_and_instructions(input: Vec<ResponseItem>, instructions: &str) -> Prompt {
    let mut prompt = Prompt::default();
    prompt.input = input;
    prompt.base_instructions = BaseInstructions {
        text: instructions.to_owned(),
    };
    prompt
}

async fn submit_user_input(test: &TestCodex, text: &str) {
    test.codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: text.to_string(),
                text_elements: Vec::new(),
            }],
            final_output_json_schema: None,
        })
        .await
        .expect("submit user input");
}

async fn wait_for_websocket_request_count(
    server: &WebSocketTestServer,
    connection_index: usize,
    expected_requests: usize,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let request_count = server
            .connections()
            .get(connection_index)
            .map_or(0, Vec::len);
        if request_count >= expected_requests {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for websocket connection {connection_index} to receive {expected_requests} request(s); saw {request_count}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn websocket_provider(server: &WebSocketTestServer) -> ModelProviderInfo {
    ModelProviderInfo {
        name: "mock-ws".into(),
        base_url: Some(format!("{}/v1", server.uri())),
        env_key: None,
        env_key_instructions: None,
        experimental_bearer_token: None,
        wire_api: WireApi::Responses,
        query_params: None,
        http_headers: None,
        env_http_headers: None,
        request_max_retries: Some(0),
        stream_max_retries: Some(0),
        stream_idle_timeout_ms: Some(5_000),
        requires_openai_auth: false,
        supports_websockets: true,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_switch_discards_active_and_cached_socket_continuations() -> anyhow::Result<()> {
    use base64::Engine as _;
    use codex_core::auth::AuthCredentialsStoreMode;

    skip_if_no_network_unless_localhost!(Ok(()));
    let server = start_websocket_server_with_headers(
        ["a", "b", "c"]
            .map(|id| WebSocketConnectionConfig {
                requests: vec![vec![
                    ev_turn_state_metadata(X_CODEX_TURN_STATE_HEADER, json!(format!("route-{id}"))),
                    ev_response_created(id),
                    ev_completed(id),
                ]],
                response_headers: vec![],
                keep_open: true,
            })
            .into(),
    )
    .await;
    let home = TempDir::new()?;
    let login = |account: &str| -> anyhow::Result<()> {
        let claims = json!({"https://api.openai.com/auth": {"chatgpt_account_id": account}});
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
        let auth = json!({
            "auth_mode": "chatgpt",
            "tokens": {"id_token": format!("e30.{payload}.sig"), "access_token": format!("token-{account}"), "refresh_token": "refresh", "account_id": account},
            "last_refresh": chrono::Utc::now(),
        });
        std::fs::write(home.path().join("auth.json"), serde_json::to_vec(&auth)?)?;
        Ok(())
    };
    login("a")?;
    let manager = AuthManager::shared(home.path().into(), false, AuthCredentialsStoreMode::File);
    let harness = websocket_harness_with_auth(&server, false, Some(manager.clone())).await;
    let mut session = harness.client.new_session();
    let mut input = Vec::new();
    for account in ["a", "b", "c"] {
        if account != "a" {
            login(account)?;
            manager.reload();
        }
        if account == "c" {
            drop(session);
            session = harness.client.new_session();
        }
        input.push(message_item(account));
        tokio::time::timeout(
            Duration::from_secs(5),
            stream_until_complete(&mut session, &harness, &prompt_with_input(input.clone())),
        )
        .await?;
    }
    let handshakes = server.handshakes();
    let connections = server.connections();
    assert_eq!((handshakes.len(), connections.len()), (3, 3));
    for (i, id) in ["a", "b", "c"].into_iter().enumerate() {
        assert_eq!(
            handshakes[i].header("authorization"),
            Some(format!("Bearer token-{id}"))
        );
        assert_eq!(
            handshakes[i].header("chatgpt-account-id").as_deref(),
            Some(id)
        );
        assert_eq!(handshakes[i].header(X_CODEX_TURN_STATE_HEADER), None);
        assert_eq!(connections[i].len(), 1);
        let body = connections[i][0].body_json();
        assert_eq!(body.get("previous_response_id"), None);
        assert_eq!(body["client_metadata"].get(X_CODEX_TURN_STATE_HEADER), None);
        assert_eq!(body["input"].as_array().unwrap().len(), i + 1);
    }
    server.shutdown().await;
    Ok(())
}

async fn websocket_harness(server: &WebSocketTestServer) -> WebsocketTestHarness {
    websocket_harness_with_runtime_metrics(server, false).await
}

async fn websocket_harness_with_runtime_metrics(
    server: &WebSocketTestServer,
    runtime_metrics_enabled: bool,
) -> WebsocketTestHarness {
    websocket_harness_with_auth(server, runtime_metrics_enabled, None).await
}

async fn websocket_harness_with_auth(
    server: &WebSocketTestServer,
    runtime_metrics_enabled: bool,
    request_auth: Option<Arc<AuthManager>>,
) -> WebsocketTestHarness {
    let provider = websocket_provider(server);
    let codex_home = TempDir::new().unwrap();
    let mut config = load_default_config_for_test(&codex_home).await;
    config.model = Some(MODEL.to_string());
    if runtime_metrics_enabled {
        config.features.enable(Feature::RuntimeMetrics);
    }
    let config = Arc::new(config);
    let model_info = ModelsManager::construct_model_info_offline(MODEL, &config);
    let conversation_id = ThreadId::new();
    let auth_manager = AuthManager::from_auth_for_testing(CodexAuth::from_api_key("Test API Key"));
    let exporter = InMemoryMetricExporter::default();
    let metrics = MetricsClient::new(
        MetricsConfig::in_memory("test", "codex-core", codex_core::CODEX_VERSION, exporter)
            .with_runtime_reader(),
    )
    .expect("in-memory metrics client");
    let otel_manager = OtelManager::new(
        conversation_id,
        MODEL,
        model_info.slug.as_str(),
        None,
        Some("test@test.com".to_string()),
        auth_manager.auth_mode().map(TelemetryAuthMode::from),
        false,
        "test".to_string(),
        SessionSource::Exec,
    )
    .with_metrics(metrics);
    let effort = None;
    let summary = Some(ReasoningSummary::Auto);
    let client = ModelClient::new(
        request_auth,
        conversation_id,
        provider.clone(),
        SessionSource::Exec,
        config.model_verbosity,
        codex_core::config::types::ResponsesTransport::Auto,
        false,
        runtime_metrics_enabled,
        None,
        /*output_token_replay_enabled*/ false,
    );

    WebsocketTestHarness {
        _codex_home: codex_home,
        client,
        model_info,
        effort,
        summary,
        otel_manager,
    }
}

async fn stream_until_complete(
    client_session: &mut ModelClientSession,
    harness: &WebsocketTestHarness,
    prompt: &Prompt,
) {
    let mut stream = client_session
        .stream(
            prompt,
            &harness.model_info,
            &harness.otel_manager,
            harness.effort,
            harness.summary,
            None,
            None,
        )
        .await
        .expect("websocket stream failed");

    while let Some(event) = stream.next().await {
        if matches!(event, Ok(ResponseEvent::Completed { .. })) {
            break;
        }
    }
}

async fn stream_until_complete_with_turn_metadata(
    client_session: &mut ModelClientSession,
    harness: &WebsocketTestHarness,
    prompt: &Prompt,
    turn_metadata_header: Option<&str>,
) {
    let mut stream = client_session
        .stream(
            prompt,
            &harness.model_info,
            &harness.otel_manager,
            harness.effort,
            harness.summary,
            None,
            turn_metadata_header,
        )
        .await
        .expect("websocket stream failed");

    while let Some(event) = stream.next().await {
        if matches!(event, Ok(ResponseEvent::Completed { .. })) {
            break;
        }
    }
}

async fn stream_until_error(
    client_session: &mut ModelClientSession,
    harness: &WebsocketTestHarness,
    prompt: &Prompt,
) -> CodexErr {
    let mut stream = client_session
        .stream(
            prompt,
            &harness.model_info,
            &harness.otel_manager,
            harness.effort,
            harness.summary,
            None,
            None,
        )
        .await
        .expect("websocket stream failed");

    while let Some(event) = stream.next().await {
        if let Err(err) = event {
            return err;
        }
    }

    panic!("expected websocket stream error");
}
