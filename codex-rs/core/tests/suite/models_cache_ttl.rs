use anyhow::Result;
use chrono::DateTime;
use chrono::Utc;
use codex_core::CodexAuth;
use codex_core::features::Feature;
use codex_core::models_manager::manager::RefreshStrategy;
use codex_core::models_manager::overlay::ModelInfoPatch;
use codex_core::models_manager::overlay::ModelOverlay;
use codex_core::models_manager::overlay::ModelOverlayEntry;
use codex_core::protocol::EventMsg;
use codex_core::protocol::Op;
use codex_protocol::config_types::ReasoningSummary;
use codex_protocol::openai_models::ConfigShellToolType;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ModelVisibility;
use codex_protocol::openai_models::ModelsResponse;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::openai_models::ReasoningEffortPreset;
use codex_protocol::openai_models::TruncationPolicyConfig;
use codex_protocol::openai_models::default_input_modalities;
use codex_protocol::user_input::UserInput;
use core_test_support::responses;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::sse;
use core_test_support::responses::sse_response;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use serde::Deserialize;
use serde::Serialize;
use serde_json::json;
use std::path::Path;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::method;
use wiremock::matchers::path;

const ETAG: &str = "\"models-etag-ttl\"";
const CACHE_FILE: &str = "models_cache.json";
const REMOTE_MODEL: &str = "codex-test-ttl";
const VERSIONED_MODEL: &str = "codex-test-versioned";
const MISSING_VERSION_MODEL: &str = "codex-test-missing-version";
const DIFFERENT_VERSION_MODEL: &str = "codex-test-different-version";

#[derive(Clone, Copy)]
enum EffortSource {
    Fallback,
    OverlayWithoutEffort,
    Cached,
    Overlay,
}

#[test_case::test_case(EffortSource::Fallback, None; "uncatalogued model")]
#[test_case::test_case(EffortSource::OverlayWithoutEffort, None; "overlay without effort metadata")]
#[test_case::test_case(EffortSource::Cached, Some(ReasoningEffort::Medium); "catalog default")]
#[test_case::test_case(EffortSource::Overlay, Some(ReasoningEffort::Low); "overlay default")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_uses_advertised_effort_with_summaries_disabled(
    source: EffortSource,
    effort: Option<ReasoningEffort>,
) -> Result<()> {
    core_test_support::skip_if_no_network_unless_localhost!(Ok(()));

    const MODEL: &str = "fixture-responses-model";
    let server = MockServer::start().await;
    let mut builder = test_codex()
        .with_model(MODEL)
        .with_auth(CodexAuth::from_api_key("fixture"))
        .with_config(move |config| {
            config.model_supports_reasoning_summaries = Some(false);
            config.model_reasoning_effort = None;
            if matches!(
                source,
                EffortSource::Overlay | EffortSource::OverlayWithoutEffort
            ) {
                config.model_overlay = Some(ModelOverlay {
                    models: vec![ModelOverlayEntry {
                        slug: MODEL.into(),
                        model_provider: None,
                        patch: ModelInfoPatch {
                            display_name: Some("Fixture model".into()),
                            default_reasoning_level: effort.map(Some),
                            ..Default::default()
                        },
                        final_instruction_override: None,
                    }],
                    ..Default::default()
                });
            }
        });
    if matches!(source, EffortSource::Cached) {
        builder = builder.with_pre_build_hook(|home| {
            let cache = ModelsCache {
                fetched_at: Utc::now(),
                etag: None,
                client_version: Some(codex_core::models_manager::client_version_to_whole()),
                models: vec![test_remote_model(MODEL, 1)],
            };
            if let Err(err) = write_cache_sync(&home.join(CACHE_FILE), &cache) {
                panic!("write fixture cache: {err}");
            }
        });
    }
    let test = builder.build(&server).await?;
    let response = responses::mount_sse_once(
        &server,
        sse(vec![ev_response_created("r1"), ev_completed("r1")]),
    )
    .await;
    test.submit_turn("Use the fixture model").await?;

    let body = response.single_request().body_json();
    assert_eq!(body["model"], MODEL);
    assert_eq!(
        body["reasoning"],
        effort.map_or(serde_json::Value::Null, |effort| json!({"effort": effort}))
    );
    let include = if effort.is_some() {
        json!(["reasoning.encrypted_content"])
    } else {
        json!([])
    };
    assert_eq!(body["include"], include);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsupported_catalog_default_and_failed_refresh_preserve_explicit_effort() -> Result<()> {
    core_test_support::skip_if_no_network_unless_localhost!(Ok(()));

    let server = MockServer::start().await;
    let mut model = test_remote_model(REMOTE_MODEL, 1);
    model.default_reasoning_level = None;
    let mut wire = serde_json::to_value(&model)?;
    wire["default_reasoning_level"] = json!("persistent");
    wire["supported_reasoning_levels"]
        .as_array_mut()
        .unwrap()
        .push(json!({"effort": "persistent", "description": "long-running"}));
    for invalid in [false, true] {
        if invalid {
            wire["supported_reasoning_levels"][0]["effort"] = json!(false);
        }
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"models": [wire]})))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
    }
    let test = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| {
            config.model = Some(REMOTE_MODEL.into());
            config.model_reasoning_effort = Some(ReasoningEffort::Low);
        })
        .build(&server)
        .await?;
    let path = test.config.codex_home.join(CACHE_FILE);
    let cached = tokio::fs::read(&path).await?;
    assert_eq!(read_cache(&path).await?.models, vec![model.clone()]);
    let presets = test
        .thread_manager
        .list_models(&test.config, RefreshStrategy::Online)
        .await;
    let preset = presets
        .iter()
        .find(|preset| preset.model == REMOTE_MODEL)
        .unwrap();
    assert_eq!(
        preset.supported_reasoning_efforts,
        model.supported_reasoning_levels
    );
    assert_eq!(tokio::fs::read(path).await?, cached);

    let sample = responses::mount_sse_once(
        &server,
        sse(vec![
            ev_response_created("explicit"),
            ev_completed("explicit"),
        ]),
    )
    .await;
    // A full UserTurn with effort: None would explicitly clear the configured override.
    test.codex
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "use the selected effort".into(),
                text_elements: vec![],
            }],
            final_output_json_schema: None,
        })
        .await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    assert_eq!(
        sample.single_request().body_json()["reasoning"],
        json!({"effort":"low"})
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refresh_resolves_model_reasoning_summary_without_dropping_effort() -> Result<()> {
    core_test_support::skip_if_no_network_unless_localhost!(Ok(()));

    let server = MockServer::start().await;
    let mut model = test_remote_model(REMOTE_MODEL, 1);
    model.supports_reasoning_summary_parameter = Some(true);
    model.default_reasoning_summary = ReasoningSummary::Concise;
    responses::mount_models_once(
        &server,
        ModelsResponse {
            models: vec![model.clone()],
        },
    )
    .await;
    let mut test = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| config.model = Some(REMOTE_MODEL.to_owned()))
        .build(&server)
        .await?;

    let mut body = None;
    for (case, summary, supported, expected) in [
        (
            "initial",
            None,
            true,
            json!({"effort":"medium","summary":"concise"}),
        ),
        ("refreshed", None, true, json!({"effort":"medium"})),
        (
            "explicit",
            Some(ReasoningSummary::Detailed),
            true,
            json!({"effort":"medium","summary":"detailed"}),
        ),
        ("cleared", None, true, json!({"effort":"medium"})),
        (
            "unsupported",
            Some(ReasoningSummary::Detailed),
            false,
            json!({"effort":"medium"}),
        ),
    ] {
        if matches!(case, "refreshed" | "unsupported") {
            model.default_reasoning_summary = ReasoningSummary::None;
            model.supports_reasoning_summary_parameter = (!supported).then_some(false);
            let mut wire = serde_json::to_value(&model)?;
            // The modern /models serializer doesn't emit the legacy flag, and
            // omits a true summary-parameter capability.
            wire.as_object_mut()
                .unwrap()
                .remove("supports_reasoning_summaries");
            Mock::given(method("GET"))
                .and(path("/v1/models"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"models": [wire]})))
                .up_to_n_times(1)
                .expect(1)
                .mount(&server)
                .await;
            test.thread_manager
                .list_models(&test.config, RefreshStrategy::Online)
                .await;
        }
        let sample = responses::mount_sse_once(
            &server,
            sse(vec![
                ev_response_created(case),
                ev_assistant_message(case, "done"),
                ev_completed(case),
            ]),
        )
        .await;
        test.config.model_reasoning_summary = summary;
        test.submit_turn(case).await?;
        let request = sample.single_request().body_json();
        assert_eq!(request["reasoning"], expected, "{case}");
        assert_eq!(request["include"], json!(["reasoning.encrypted_content"]));
        if let Some(first) = &body {
            assert_eq!(
                responses::base_instructions_text(first),
                responses::base_instructions_text(&request)
            );
        } else {
            body = Some(request);
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn renews_cache_ttl_on_matching_models_etag_only_after_half_ttl() -> Result<()> {
    core_test_support::skip_if_no_network_unless_localhost!(Ok(()));

    let server = MockServer::start().await;

    let remote_model = test_remote_model(REMOTE_MODEL, 1);
    let models_mock = responses::mount_models_once_with_etag(
        &server,
        ModelsResponse {
            models: vec![remote_model.clone()],
        },
        ETAG,
    )
    .await;

    let mut builder = test_codex().with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing());
    builder = builder.with_config(|config| {
        config.model = Some("gpt-5".to_string());
        config.features.enable(Feature::OutputTokenReplay);
        config.model_provider.request_max_retries = Some(0);
        config.model_provider.stream_max_retries = Some(1);
    });

    let test = builder.build(&server).await?;
    let config = test.config.clone();

    // Populate cache via initial refresh.
    let models_manager = test.thread_manager.get_models_manager();
    let _ = models_manager
        .list_models(&config, RefreshStrategy::OnlineIfUncached)
        .await;

    let cache_path = config.codex_home.join(CACHE_FILE);
    let client_version = codex_core::models_manager::client_version_to_whole();
    assert_eq!(
        read_cache(&cache_path).await?.client_version,
        Some(client_version.clone())
    );
    assert_eq!(
        models_mock
            .requests()
            .iter()
            .map(|request| request.url.query_pairs().into_owned().collect::<Vec<_>>())
            .collect::<Vec<_>>(),
        vec![vec![("client_version".to_string(), client_version)]]
    );
    let untouched_cache = tokio::fs::read(&cache_path).await?;
    let mut answer = ev_assistant_message("msg-1", "done");
    answer["item"]["encrypted_content"] = json!("encoded-answer");
    let recent_response = sse(vec![
        ev_response_created("resp-1"),
        answer,
        ev_completed("resp-1"),
    ]);
    let recent_request = responses::mount_response_once(
        &server,
        sse_response(recent_response).insert_header("X-Models-Etag", ETAG),
    )
    .await;
    test.submit_turn("hi").await?;
    assert_eq!(tokio::fs::read(&cache_path).await?, untouched_cache);

    let older_time = Utc::now() - chrono::Duration::seconds(210);
    rewrite_cache_timestamp(&cache_path, older_time).await?;
    let older_response = sse(vec![
        ev_response_created("resp-2"),
        ev_assistant_message("msg-2", "done again"),
        ev_completed("resp-2"),
    ]);
    let older_request = responses::mount_response_once(
        &server,
        sse_response(older_response).insert_header("X-Models-Etag", ETAG),
    )
    .await;
    test.submit_turn("continue").await?;

    let refreshed_cache = read_cache(&cache_path).await?;
    assert!(
        refreshed_cache.fetched_at > older_time,
        "cache TTL should be renewed"
    );
    assert_eq!(
        (refreshed_cache.etag.as_deref(), refreshed_cache.models),
        (Some(ETAG), vec![remote_model])
    );
    assert_eq!(
        models_mock.requests().len(),
        1,
        "/models should not refetch on matching etag"
    );

    let first = recent_request.single_request().body_json();
    let next = older_request.single_request().body_json();
    assert_eq!(
        (&next["input"][0], &next["tools"]),
        (&first["input"][0], &first["tools"])
    );
    assert!(
        next["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["encrypted_content"] == "encoded-answer")
    );

    // Cached models remain usable offline.
    let offline_models = test
        .thread_manager
        .list_models(&config, RefreshStrategy::Offline)
        .await;
    assert!(
        offline_models
            .iter()
            .any(|preset| preset.model == REMOTE_MODEL),
        "offline listing should use renewed cache"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uses_cache_when_version_matches() -> Result<()> {
    let server = MockServer::start().await;
    let cached_model = test_remote_model(VERSIONED_MODEL, 1);
    let models_mock = responses::mount_models_once(
        &server,
        ModelsResponse {
            models: vec![test_remote_model("remote", 2)],
        },
    )
    .await;

    let mut builder = test_codex().with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing());
    builder = builder
        .with_pre_build_hook(move |home| {
            let cache = ModelsCache {
                fetched_at: Utc::now(),
                etag: None,
                client_version: Some(codex_core::models_manager::client_version_to_whole()),
                models: vec![cached_model],
            };
            let cache_path = home.join(CACHE_FILE);
            write_cache_sync(&cache_path, &cache).expect("write cache");
        })
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
        });

    let test = builder.build(&server).await?;
    let models_manager = test.thread_manager.get_models_manager();
    let models = models_manager
        .list_models(&test.config, RefreshStrategy::OnlineIfUncached)
        .await;

    assert!(
        models.iter().any(|preset| preset.model == VERSIONED_MODEL),
        "expected cached model"
    );
    assert_eq!(
        models_mock.requests().len(),
        0,
        "/models should not be called when cache version matches"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refreshes_when_cache_version_missing() -> Result<()> {
    let server = MockServer::start().await;
    let cached_model = test_remote_model(MISSING_VERSION_MODEL, 1);
    let models_mock = responses::mount_models_once(
        &server,
        ModelsResponse {
            models: vec![test_remote_model("remote-missing", 2)],
        },
    )
    .await;

    let mut builder = test_codex().with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing());
    builder = builder
        .with_pre_build_hook(move |home| {
            let cache = ModelsCache {
                fetched_at: Utc::now(),
                etag: None,
                client_version: None,
                models: vec![cached_model],
            };
            let cache_path = home.join(CACHE_FILE);
            write_cache_sync(&cache_path, &cache).expect("write cache");
        })
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
        });

    let test = builder.build(&server).await?;
    let models_manager = test.thread_manager.get_models_manager();
    let models = models_manager
        .list_models(&test.config, RefreshStrategy::OnlineIfUncached)
        .await;

    assert!(
        models.iter().any(|preset| preset.model == "remote-missing"),
        "expected refreshed models"
    );
    assert_eq!(
        models_mock.requests().len(),
        1,
        "/models should be called when cache version is missing"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refreshes_when_cache_version_differs() -> Result<()> {
    let server = MockServer::start().await;
    let cached_model = test_remote_model(DIFFERENT_VERSION_MODEL, 1);
    let models_mock = responses::mount_models_once(
        &server,
        ModelsResponse {
            models: vec![test_remote_model("remote-different", 2)],
        },
    )
    .await;

    let mut builder = test_codex().with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing());
    builder = builder
        .with_pre_build_hook(move |home| {
            let client_version = codex_core::models_manager::client_version_to_whole();
            let cache = ModelsCache {
                fetched_at: Utc::now(),
                etag: None,
                client_version: Some(format!("{client_version}-diff")),
                models: vec![cached_model],
            };
            let cache_path = home.join(CACHE_FILE);
            write_cache_sync(&cache_path, &cache).expect("write cache");
        })
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
        });

    let test = builder.build(&server).await?;
    let models_manager = test.thread_manager.get_models_manager();
    let models = models_manager
        .list_models(&test.config, RefreshStrategy::OnlineIfUncached)
        .await;

    assert!(
        models
            .iter()
            .any(|preset| preset.model == "remote-different"),
        "expected refreshed models"
    );
    assert_eq!(
        models_mock.requests().len(),
        1,
        "/models should be called when cache version differs"
    );

    Ok(())
}

async fn rewrite_cache_timestamp(path: &Path, fetched_at: DateTime<Utc>) -> Result<()> {
    let mut cache = read_cache(path).await?;
    cache.fetched_at = fetched_at;
    write_cache(path, &cache).await?;
    Ok(())
}

async fn read_cache(path: &Path) -> Result<ModelsCache> {
    let contents = tokio::fs::read(path).await?;
    let cache = serde_json::from_slice(&contents)?;
    Ok(cache)
}

async fn write_cache(path: &Path, cache: &ModelsCache) -> Result<()> {
    let contents = serde_json::to_vec_pretty(cache)?;
    tokio::fs::write(path, contents).await?;
    Ok(())
}

fn write_cache_sync(path: &Path, cache: &ModelsCache) -> Result<()> {
    let contents = serde_json::to_vec_pretty(cache)?;
    std::fs::write(path, contents)?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ModelsCache {
    fetched_at: DateTime<Utc>,
    #[serde(default)]
    etag: Option<String>,
    #[serde(default)]
    client_version: Option<String>,
    models: Vec<ModelInfo>,
}

fn test_remote_model(slug: &str, priority: i32) -> ModelInfo {
    ModelInfo {
        slug: slug.to_string(),
        display_name: "Remote Test".to_string(),
        description: Some("remote model".to_string()),
        default_reasoning_level: Some(ReasoningEffort::Medium),
        supported_reasoning_levels: vec![
            ReasoningEffortPreset {
                effort: ReasoningEffort::Low,
                description: "low".to_string(),
            },
            ReasoningEffortPreset {
                effort: ReasoningEffort::Medium,
                description: "medium".to_string(),
            },
        ],
        shell_type: ConfigShellToolType::ShellCommand,
        visibility: ModelVisibility::List,
        supported_in_api: true,
        priority,
        upgrade: None,
        base_instructions: "base instructions".to_string(),
        model_messages: None,
        supports_reasoning_summaries: false,
        supports_reasoning_summary_parameter: None,
        default_reasoning_summary: Default::default(),
        support_verbosity: false,
        default_verbosity: None,
        apply_patch_tool_type: None,
        truncation_policy: TruncationPolicyConfig::bytes(10_000),
        supports_parallel_tool_calls: false,
        context_window: Some(272_000),
        max_context_window: None,
        auto_compact_token_limit: None,
        effective_context_window_percent: 95,
        use_responses_lite: None,
        experimental_supported_tools: Vec::new(),
        input_modalities: default_input_modalities(),
    }
}
