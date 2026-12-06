use std::sync::Arc;

use anyhow::Context;
use anyhow::Result;
use codex_core::features::Feature;
use core_test_support::responses;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_function_call;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::mount_sse_sequence;
use core_test_support::responses::sse;
use core_test_support::skip_if_no_network_unless_localhost;
use core_test_support::test_codex::test_codex;
use futures::SinkExt;
use futures::StreamExt;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn websocket_fallback_is_sticky_across_turns() -> Result<()> {
    skip_if_no_network_unless_localhost!(Ok(()));

    let server = responses::start_mock_server().await;
    let response_mock = mount_sse_sequence(
        &server,
        vec![
            sse(vec![ev_response_created("resp-1"), ev_completed("resp-1")]),
            sse(vec![ev_response_created("resp-2"), ev_completed("resp-2")]),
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
    assert_eq!(http_attempts, 2);
    assert_eq!(response_mock.requests().len(), 2);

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

    let mut builder = test_codex().with_config(move |config| {
        config.features.enable(Feature::OutputTokenReplay);
        config.model_provider.base_url = Some(base_url);
        config.responses_transport = codex_core::config::types::ResponsesTransport::Auto;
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
        for event in [ev_response_created("ws"), output, ev_completed("ws")] {
            socket.send(Message::text(event.to_string())).await?;
        }
    }
    Ok(())
}
