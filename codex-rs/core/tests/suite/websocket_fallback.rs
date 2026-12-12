use std::sync::Arc;

use anyhow::Context;
use anyhow::Result;
use codex_core::AuthManager;
use codex_core::CodexAuth;
use codex_core::ThreadManager;
use codex_core::config::types::ResponsesTransport;
use codex_core::features::Feature;
use codex_core::models_manager::overlay::ModelInfoPatch;
use codex_core::models_manager::overlay::ModelOverlay;
use codex_core::models_manager::overlay::ModelOverlayEntry;
use codex_core::protocol::EventMsg;
use codex_core::protocol::Op;
use codex_core::protocol::SessionSource;
use codex_protocol::config_types::WebSearchMode;
use codex_protocol::openai_models::ModelVisibility;
use codex_protocol::user_input::UserInput;
use core_test_support::load_default_config_for_test;
use core_test_support::responses;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_function_call;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::mount_sse_sequence;
use core_test_support::responses::sse;
use core_test_support::responses::start_websocket_server;
use core_test_support::skip_if_no_network_unless_localhost;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use futures::SinkExt;
use futures::StreamExt;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::task::JoinSet;
use tokio_tungstenite::accept_hdr_async_with_config;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::Request;
use tokio_tungstenite::tungstenite::handshake::server::Response;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::http::Method;
use wiremock::matchers::method;
use wiremock::matchers::path_regex;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_fallback_switches_to_http_on_upgrade_required_connect() -> Result<()> {
    skip_if_no_network_unless_localhost!(Ok(()));

    let server = responses::start_mock_server().await;
    Mock::given(method("GET"))
        .and(path_regex(".*/responses$"))
        .respond_with(ResponseTemplate::new(426))
        .mount(&server)
        .await;

    let response_mock = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-1"), ev_completed("resp-1")]),
    )
    .await;

    let mut builder = test_codex().with_config({
        let base_url = format!("{}/v1", server.uri());
        move |config| {
            config.model_provider.base_url = Some(base_url);
            config.model_provider.wire_api = codex_core::WireApi::Responses;
            config.responses_transport = codex_core::config::types::ResponsesTransport::Auto;
            config.model_provider.stream_max_retries = Some(2);
            config.model_provider.request_max_retries = Some(0);
        }
    });
    let test = builder.build(&server).await?;

    test.submit_turn("hello").await?;

    let requests = server.received_requests().await.unwrap_or_default();
    let websocket_attempts = requests
        .iter()
        .filter(|req| req.method == Method::GET && req.url.path().ends_with("/responses"))
        .count();
    let http_attempts = requests
        .iter()
        .filter(|req| req.method == Method::POST && req.url.path().ends_with("/responses"))
        .count();

    assert_eq!(websocket_attempts, 1);
    assert_eq!(http_attempts, 1);
    assert_eq!(response_mock.requests().len(), 1);

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_fallback_switches_to_http_after_retries_exhausted() -> Result<()> {
    skip_if_no_network_unless_localhost!(Ok(()));

    let server = responses::start_mock_server().await;
    let response_mock = mount_sse_once(
        &server,
        sse(vec![ev_response_created("resp-1"), ev_completed("resp-1")]),
    )
    .await;

    let mut builder = test_codex().with_config({
        let base_url = format!("{}/v1", server.uri());
        move |config| {
            config.model_provider.base_url = Some(base_url);
            config.model_provider.wire_api = codex_core::WireApi::Responses;
            config.responses_transport = codex_core::config::types::ResponsesTransport::Auto;
            config.model_provider.stream_max_retries = Some(0);
            config.model_provider.request_max_retries = Some(0);
        }
    });
    let test = builder.build(&server).await?;

    test.submit_turn("hello").await?;

    let requests = server.received_requests().await.unwrap_or_default();
    let websocket_attempts = requests
        .iter()
        .filter(|req| req.method == Method::GET && req.url.path().ends_with("/responses"))
        .count();
    let http_attempts = requests
        .iter()
        .filter(|req| req.method == Method::POST && req.url.path().ends_with("/responses"))
        .count();

    assert_eq!(websocket_attempts, 1);
    assert_eq!(http_attempts, 1);
    assert_eq!(response_mock.requests().len(), 1);

    Ok(())
}

#[test_case::test_case(426, 1; "upgrade required is permanent")]
#[test_case::test_case(503, 2; "retry exhaustion permits a later probe")]
#[tokio::test]
async fn websocket_fallback_across_turns(status: u16, attempts: usize) -> Result<()> {
    skip_if_no_network_unless_localhost!(Ok(()));

    let server = responses::start_mock_server().await;
    Mock::given(method("GET"))
        .and(path_regex(".*/responses$"))
        .respond_with(ResponseTemplate::new(status))
        .mount(&server)
        .await;
    let response_mock = mount_sse_sequence(
        &server,
        vec![
            sse(vec![ev_response_created("resp-1"), ev_completed("resp-1")]),
            sse(vec![ev_response_created("resp-2"), ev_completed("resp-2")]),
            sse(vec![ev_response_created("resp-3"), ev_completed("resp-3")]),
        ],
    )
    .await;

    let mut builder = test_codex().with_config({
        let base_url = format!("{}/v1", server.uri());
        move |config| {
            config.model_provider.base_url = Some(base_url);
            config.model_provider.wire_api = codex_core::WireApi::Responses;
            config.responses_transport = codex_core::config::types::ResponsesTransport::Auto;
            config.model_provider.stream_max_retries = Some(0);
            config.model_provider.request_max_retries = Some(0);
        }
    });
    let test = builder.build(&server).await?;

    test.submit_turn("first").await?;
    test.submit_turn("second").await?;
    advance_cooldown().await;
    test.submit_turn("third").await?;

    let requests = server.received_requests().await.unwrap_or_default();
    let websocket_attempts = requests
        .iter()
        .filter(|req| req.method == Method::GET && req.url.path().ends_with("/responses"))
        .count();
    let http_attempts = requests
        .iter()
        .filter(|req| req.method == Method::POST && req.url.path().ends_with("/responses"))
        .count();

    assert_eq!(websocket_attempts, attempts);
    assert_eq!(http_attempts, 3);
    assert_eq!(response_mock.requests().len(), 3);

    Ok(())
}

async fn advance_cooldown() {
    // Run real socket I/O with the clock ticking, advancing only at a known request boundary.
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(301)).await;
    tokio::time::resume();
}

#[tokio::test]
async fn http_retry_crossing_cooldown_recovers_full_history_then_suffix() -> Result<()> {
    skip_if_no_network_unless_localhost!(Ok(()));

    let http = responses::start_mock_server().await;
    let posts = mount_sse_sequence(
        &http,
        vec![
            sse(vec![ev_response_created("interrupted")]),
            sse(vec![
                ev_response_created("http"),
                ev_assistant_message("result", "HTTP answer"),
                ev_completed("http"),
            ]),
        ],
    )
    .await;
    let SizeFixture {
        base_url,
        uploads,
        mut server,
    } = start_size_fixture(&http, WireCase::RejectToolRound).await?;
    let test = test_codex()
        .with_config(move |config| {
            config.features.enable(Feature::OutputTokenReplay);
            config.web_search_mode = Some(WebSearchMode::Live);
            config.model_provider.base_url = Some(base_url);
            config.responses_transport = ResponsesTransport::Auto;
            config.model_provider.supports_websockets = true;
            config.model_provider.stream_max_retries = Some(1);
            config.model_provider.request_max_retries = Some(0);
        })
        .build(&http)
        .await?;
    test.codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "first".into(),
                text_elements: vec![],
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::StreamError(_))
    })
    .await;
    advance_cooldown().await;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    let posts = posts.requests();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].input(), posts[1].input());
    test.submit_turn("second").await?;
    test.submit_turn("third").await?;

    let uploads = uploads.lock().await;
    assert_eq!(uploads.len(), 4);
    assert_eq!(uploads[1]["previous_response_id"], "ws-1");
    let recovered = &uploads[2];
    assert!(recovered.get("previous_response_id").is_none());
    let input = recovered["input"].as_array().context("full replay")?;
    assert!(input.starts_with(&posts[1].input()));
    assert!(
        input
            .iter()
            .any(|item| item["encrypted_content"] == "encoded-call")
    );
    assert!(
        input
            .iter()
            .any(|item| item["content"][0]["text"] == "HTTP answer")
    );
    assert_eq!(input.last().unwrap()["content"][0]["text"], "second");
    assert_eq!(uploads[3]["previous_response_id"], "ws-3");
    let suffix = uploads[3]["input"].as_array().context("suffix")?;
    assert_eq!(suffix.len(), 1);
    assert_eq!(suffix[0]["content"][0]["text"], "third");
    for request in &uploads[2..] {
        assert_eq!(request["tools"], uploads[0]["tools"]);
        assert_eq!(request["reasoning"], uploads[0]["reasoning"]);
    }
    drop(uploads);
    server.shutdown().await;
    Ok(())
}

#[derive(Clone, Copy)]
enum WireCase {
    Reject,
    RejectToolRound,
    Advertised(&'static str),
    Close(CloseCode, Option<&'static str>),
}

#[test_case::test_case(WireCase::Reject, 1, 1; "early size close")]
#[test_case::test_case(WireCase::RejectToolRound, 2, 1; "keeps full history on tool round size close")]
#[test_case::test_case(WireCase::Advertised("1"), 0, 1; "advertised limit before upload")]
#[test_case::test_case(WireCase::Advertised("0"), 1, 0; "zero limit ignored")]
#[test_case::test_case(WireCase::Advertised("invalid"), 1, 0; "malformed limit ignored")]
#[test_case::test_case(WireCase::Close(CloseCode::Away, None), 2, 0; "ordinary early close")]
#[test_case::test_case(WireCase::Close(CloseCode::Size, Some("metadata")), 2, 0; "size close after metadata")]
#[test_case::test_case(WireCase::Close(CloseCode::Size, Some("limits")), 2, 0; "size close after rate limits")]
#[test_case::test_case(WireCase::Close(CloseCode::Size, Some("created")), 2, 0; "size close after response created")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_size_fallback(
    case: WireCase,
    ws_uploads: usize,
    http_posts: usize,
) -> Result<()> {
    skip_if_no_network_unless_localhost!(Ok(()));

    let http = responses::start_mock_server().await;
    let mock = mount_sse_once(
        &http,
        sse(vec![ev_response_created("http"), ev_completed("http")]),
    )
    .await;
    let SizeFixture {
        base_url,
        uploads,
        mut server,
    } = start_size_fixture(&http, case).await?;
    let mut builder = test_codex().with_config(move |config| {
        config.features.enable(Feature::OutputTokenReplay);
        config.model_provider.base_url = Some(base_url);
        config.responses_transport = ResponsesTransport::Auto;
        config.model_provider.supports_websockets = true;
        config.model_provider.stream_max_retries = Some(1);
        config.model_provider.request_max_retries = Some(0);
    });
    let test = builder.build(&http).await?;
    test.submit_turn("first request").await?;
    let requests = mock.requests();
    assert_eq!(requests.len(), http_posts);
    {
        let uploads = uploads.lock().await;
        assert_eq!(uploads.len(), ws_uploads);
        if matches!(case, WireCase::RejectToolRound) {
            let request = requests[0].body_json();
            let first_input = uploads[0]["input"].as_array().context("initial WS input")?;
            let replay = request["input"].as_array().context("HTTP replay input")?;
            assert_eq!(&replay[..first_input.len()], first_input);
            let call = replay
                .iter()
                .find(|item| item["type"] == "function_call")
                .context("replayed function call")?;
            assert_eq!(call["encrypted_content"], "encoded-call");
            assert_eq!(
                requests[0].function_call_output("tool-call"),
                uploads[1]["input"][0]
            );
        }
    }
    server.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automatic_title_retries_early_size_close_without_retiring_main_chain() -> Result<()> {
    skip_if_no_network_unless_localhost!(Ok(()));

    const TITLE_MODEL: &str = "gpt-6-luna";
    let reply = |id, text| {
        vec![
            ev_response_created(id),
            ev_assistant_message(id, text),
            ev_completed(id),
        ]
    };
    let main =
        start_websocket_server(vec![vec![reply("main-1", "Done"), reply("main-2", "Done")]]).await;
    let http = responses::start_mock_server().await;
    let title = mount_sse_once(&http, sse(reply("title", "Conversation title"))).await;
    let SizeFixture {
        base_url,
        uploads,
        mut server,
    } = start_size_fixture(&http, WireCase::Reject).await?;
    let home = TempDir::new()?;
    let mut config = load_default_config_for_test(&home).await;
    config.model = Some("gpt-6.1-sol".into());
    config.model_provider.base_url = Some(format!("{}/v1", main.uri()));
    config.model_provider.supports_websockets = true;
    config.responses_transport = ResponsesTransport::Auto;
    let mut title_provider = config.model_provider.clone();
    title_provider.base_url = Some(base_url);
    config
        .model_providers
        .insert("titles".into(), title_provider);
    config.model_overlay = Some(ModelOverlay {
        models: vec![ModelOverlayEntry {
            slug: TITLE_MODEL.into(),
            model_provider: Some("titles".into()),
            patch: ModelInfoPatch {
                visibility: Some(ModelVisibility::List),
                supported_in_api: Some(true),
                ..Default::default()
            },
            final_instruction_override: None,
        }],
        ..Default::default()
    });
    config.features.enable(Feature::AutoRenameThread);
    let auth = AuthManager::from_auth_for_testing(CodexAuth::from_api_key("fixture"));
    let manager = ThreadManager::new(config.codex_home.clone(), auth, SessionSource::Cli);
    let started = manager.start_thread(config).await?;
    for (text, wait_for_title) in [("first question", true), ("second question", false)] {
        started
            .thread
            .submit(Op::UserInput {
                items: vec![UserInput::Text {
                    text: text.into(),
                    text_elements: Vec::new(),
                }],
                final_output_json_schema: None,
            })
            .await?;
        let mut named = !wait_for_title;
        let mut complete = false;
        wait_for_event(&started.thread, |event| {
            match event {
                EventMsg::ThreadNameUpdated(updated) => {
                    assert_eq!(updated.thread_name.as_deref(), Some("Conversation title"));
                    named = true;
                }
                EventMsg::TurnComplete(_) => complete = true,
                EventMsg::Error(error) => panic!("turn or title failed: {}", error.message),
                _ => {}
            }
            named && complete
        })
        .await;
    }

    {
        let uploads = uploads.lock().await;
        assert_eq!(uploads.len(), 1);
        assert_eq!(uploads[0]["model"], TITLE_MODEL);
        let request = title.single_request();
        assert_eq!(request.body_json()["model"], TITLE_MODEL);
        assert_eq!(request.body_json()["input"], uploads[0]["input"]);
    }
    assert_eq!(main.handshakes().len(), 1);
    let requests = main.single_connection();
    assert_eq!(requests.len(), 2);
    let followup = requests[1].body_json();
    assert_eq!(followup["previous_response_id"], "main-1");
    assert_eq!(followup["input"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        followup["input"][0]["content"][0]["text"],
        "second question"
    );
    started.thread.submit(Op::Shutdown).await?;
    wait_for_event(&started.thread, |event| {
        matches!(event, EventMsg::ShutdownComplete)
    })
    .await;
    main.shutdown().await;
    server.shutdown().await;
    Ok(())
}

struct SizeFixture {
    base_url: String,
    uploads: Arc<Mutex<Vec<Value>>>,
    server: JoinSet<Result<()>>,
}

async fn start_size_fixture(http: &MockServer, case: WireCase) -> Result<SizeFixture> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}/v1", listener.local_addr()?);
    let http_address = *http.address();
    let uploads = Arc::new(Mutex::new(Vec::new()));
    let socket_uploads = Arc::clone(&uploads);
    let mut server = JoinSet::new();
    server.spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                result = listener.accept() => {
                    let (mut stream, _) = match result {
                        Ok(connection) => connection,
                        Err(err) => return Err::<(), anyhow::Error>(err.into()),
                    };
                    let uploads = Arc::clone(&socket_uploads);
                    connections.spawn(async move {
                        let mut method = [0];
                        if stream.peek(&mut method).await? == 0 {
                            return Ok(());
                        }
                        if method == *b"P" {
                            let mut upstream = TcpStream::connect(http_address).await?;
                            tokio::io::copy_bidirectional(&mut stream, &mut upstream).await?;
                        } else {
                            serve_size_fixture(stream, case, uploads).await?;
                        }
                        Ok::<(), anyhow::Error>(())
                    });
                }
                Some(result) = connections.join_next() => {
                    result??;
                }
            }
        }
    });

    Ok(SizeFixture {
        base_url,
        uploads,
        server,
    })
}

async fn serve_size_fixture(
    stream: TcpStream,
    case: WireCase,
    uploads: Arc<Mutex<Vec<Value>>>,
) -> Result<()> {
    let headers = move |_: &Request, mut response: Response| {
        if let WireCase::Advertised(limit) = case {
            response.headers_mut().insert(
                "x-codex-websocket-max-message-bytes",
                http::HeaderValue::from_static(limit),
            );
        }
        Ok(response)
    };
    let mut socket =
        accept_hdr_async_with_config(stream, headers, Some(responses::websocket_accept_config()))
            .await?;
    while let Some(Ok(Message::Text(text))) = socket.next().await {
        let n = {
            let mut uploads = uploads.lock().await;
            uploads.push(serde_json::from_str(&text)?);
            uploads.len()
        };
        let close = match (case, n) {
            (WireCase::Reject, 1) | (WireCase::RejectToolRound, 2) => Some((CloseCode::Size, None)),
            (WireCase::Close(code, preceding), 1) => Some((code, preceding)),
            _ => None,
        };
        if let Some((code, preceding)) = close {
            let preceding = match preceding {
                Some("metadata") => Some(json!({"type":"codex.response.metadata","headers":{}})),
                Some("limits") => Some(
                    json!({"type":"codex.rate_limits","rate_limits":{"primary":{"used_percent":1.0}}}),
                ),
                Some("created") => Some(ev_response_created("started")),
                _ => None,
            };
            if let Some(event) = preceding {
                socket.send(Message::text(event.to_string())).await?;
            }
            socket
                .close(Some(CloseFrame {
                    code,
                    reason: "".into(),
                }))
                .await?;
            return Ok(());
        }

        let mut output = ev_assistant_message("msg-ws", "done");
        if matches!(case, WireCase::RejectToolRound) && n == 1 {
            output = ev_function_call(
                "tool-call",
                "update_plan",
                r#"{"plan":[{"step":"Verify fallback","status":"completed"}]}"#,
            );
            output["item"]["encrypted_content"] = json!("encoded-call");
        }
        let id = format!("ws-{n}");
        for event in [ev_response_created(&id), output, ev_completed(&id)] {
            socket.send(Message::text(event.to_string())).await?;
        }
    }
    Ok(())
}
