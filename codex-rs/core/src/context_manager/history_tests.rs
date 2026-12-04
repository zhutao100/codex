use super::*;
use crate::context_manager::normalize;
use crate::truncate;
use crate::truncate::TruncationPolicy;
use codex_git::GhostCommit;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::ContentItem;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::LocalShellAction;
use codex_protocol::models::LocalShellExecAction;
use codex_protocol::models::LocalShellStatus;
use codex_protocol::models::ReasoningItemContent;
use codex_protocol::models::ReasoningItemReasoningSummary;
use codex_protocol::openai_models::InputModality;
use pretty_assertions::assert_eq;
use regex_lite::Regex;

const EXEC_FORMAT_MAX_BYTES: usize = 10_000;
const EXEC_FORMAT_MAX_TOKENS: usize = 2_500;

#[test]
fn refusal_preserves_work_and_helper_bills_for_the_next_round() {
    let measured = |n| TokenUsage {
        input_tokens: n,
        total_tokens: n,
        ..Default::default()
    };
    let source = UsageSource {
        model: "model",
        provider: "provider",
        endpoint: None,
    };
    let mut history = ContextManager::new();
    history.update_token_info(&measured(100), Some(1_000), 0);
    history.bill_helper(&measured(40), Some(1_000), source);
    history.mark_rejected(source, 1_000);
    let previous = history.token_info().unwrap();
    assert_eq!(previous.total_token_usage, measured(140));
    assert_eq!(previous.last_token_usage, measured(40));
    assert_eq!(history.work_usage(), Some(&measured(100)));
    assert!(history.rejected_on(source, Some(1_000)));
    history.update_token_info(&measured(20), Some(1_000), 0);
    assert_eq!(
        history.token_info().unwrap().total_token_usage,
        measured(160)
    );
    assert!(!history.rejected_on(source, Some(1_000)));
}

#[test]
fn sampled_output_replay_does_not_double_count_model_tokens() {
    let opaque = "x".repeat(32_000);
    for plain in [
        serde_json::json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"answer"}]}),
        serde_json::json!({"type":"function_call","name":"lookup","arguments":"{}","call_id":"c"}),
        serde_json::json!({"type":"custom_tool_call","name":"patch","input":"change","call_id":"p"}),
        serde_json::json!({"type":"web_search_call","action":{"type":"search","query":"query"}}),
    ] {
        let mut with_replay = plain.clone();
        with_replay["encrypted_content"] = serde_json::json!(opaque);
        if plain["type"] == "message" {
            with_replay["content"][0]["logprobs"] = serde_json::json!([opaque]);
        }
        let estimate = |wire| estimate_item_token_count(&serde_json::from_value(wire).unwrap());
        assert_eq!(estimate(plain), estimate(with_replay));
    }
}

fn assistant_msg(text: &str) -> ResponseItem {
    ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "assistant".to_string(),
        content: vec![ContentItem::OutputText {
            annotations: None,
            logprobs: None,
            text: text.to_string(),
        }],
        end_turn: None,
        phase: None,
    }
}

fn create_history_with_items(items: Vec<ResponseItem>) -> ContextManager {
    let mut h = ContextManager::new();
    // Use a generous but fixed token budget; tests only rely on truncation
    // behavior, not on a specific model's token limit.
    h.record_items(items.iter(), TruncationPolicy::Tokens(10_000));
    assert_token_cache_matches(&h);
    h
}

fn user_msg(text: &str) -> ResponseItem {
    ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "user".to_string(),
        content: vec![ContentItem::OutputText {
            annotations: None,
            logprobs: None,
            text: text.to_string(),
        }],
        end_turn: None,
        phase: None,
    }
}

fn user_input_text_msg(text: &str) -> ResponseItem {
    ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "user".to_string(),
        content: vec![ContentItem::InputText {
            text: text.to_string(),
        }],
        end_turn: None,
        phase: None,
    }
}

fn custom_tool_call_output(call_id: &str, output: &str) -> ResponseItem {
    ResponseItem::CustomToolCallOutput {
        call_id: call_id.to_string(),
        output: output.to_string(),
    }
}

fn reasoning_msg(text: &str) -> ResponseItem {
    ResponseItem::Reasoning {
        id: String::new(),
        summary: vec![ReasoningItemReasoningSummary::SummaryText {
            text: "summary".to_string(),
        }],
        content: Some(vec![ReasoningItemContent::ReasoningText {
            text: text.to_string(),
        }]),
        encrypted_content: None,
    }
}

fn reasoning_with_encrypted_content(len: usize) -> ResponseItem {
    ResponseItem::Reasoning {
        id: String::new(),
        summary: vec![ReasoningItemReasoningSummary::SummaryText {
            text: "summary".to_string(),
        }],
        content: None,
        encrypted_content: Some("a".repeat(len)),
    }
}

fn truncate_exec_output(content: &str) -> String {
    truncate::truncate_text(content, TruncationPolicy::Tokens(EXEC_FORMAT_MAX_TOKENS))
}

fn approx_token_count_for_text(text: &str) -> i64 {
    i64::try_from(text.len().saturating_add(3) / 4).unwrap_or(i64::MAX)
}

fn assert_token_cache_matches(history: &ContextManager) {
    let expected_estimates: Vec<i64> = history
        .raw_items()
        .iter()
        .map(estimate_item_token_count)
        .collect();
    let expected_total = expected_estimates
        .iter()
        .fold(0i64, |acc, estimate| acc.saturating_add(*estimate));

    assert_eq!(
        history
            .item_token_estimates
            .iter()
            .map(|cost| cost.raw)
            .collect::<Vec<_>>(),
        expected_estimates
    );
    assert_eq!(history.total_item_tokens.raw, expected_total);
    let mut text_items = history.raw_items().to_vec();
    super::normalize::strip_images_when_unsupported(&[InputModality::Text], &mut text_items);
    assert_eq!(
        history.total_item_tokens.text,
        text_items
            .iter()
            .map(estimate_item_token_count)
            .sum::<i64>()
    );
}

#[test]
fn filters_non_api_messages() {
    let mut h = ContextManager::default();
    let policy = TruncationPolicy::Tokens(10_000);
    // System message is not API messages; Other is ignored.
    let system = ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "system".to_string(),
        content: vec![ContentItem::OutputText {
            annotations: None,
            logprobs: None,
            text: "ignored".to_string(),
        }],
        end_turn: None,
        phase: None,
    };
    let reasoning = reasoning_msg("thinking...");
    h.record_items([&system, &reasoning, &ResponseItem::Other], policy);

    // User and assistant should be retained.
    let u = user_msg("hi");
    let a = assistant_msg("hello");
    h.record_items([&u, &a], policy);

    let items = h.raw_items();
    assert_eq!(
        items,
        vec![
            ResponseItem::Reasoning {
                id: String::new(),
                summary: vec![ReasoningItemReasoningSummary::SummaryText {
                    text: "summary".to_string(),
                }],
                content: Some(vec![ReasoningItemContent::ReasoningText {
                    text: "thinking...".to_string(),
                }]),
                encrypted_content: None,
            },
            ResponseItem::Message {
                encrypted_content: None,
                status: None,
                id: None,
                role: "user".to_string(),
                content: vec![ContentItem::OutputText {
                    annotations: None,
                    logprobs: None,
                    text: "hi".to_string()
                }],
                end_turn: None,
                phase: None,
            },
            ResponseItem::Message {
                encrypted_content: None,
                status: None,
                id: None,
                role: "assistant".to_string(),
                content: vec![ContentItem::OutputText {
                    annotations: None,
                    logprobs: None,
                    text: "hello".to_string()
                }],
                end_turn: None,
                phase: None,
            }
        ]
    );
}

#[test]
fn projected_legacy_shell_keeps_its_real_successful_result_before_and_after_replay() {
    let call: ResponseItem = serde_json::from_value(serde_json::json!({
        "type":"local_shell_call","id":"legacy","status":"completed","encrypted_content":"opaque",
        "action":{"type":"exec","command":["pwd"]}
    }))
    .unwrap();
    let output = ResponseItem::FunctionCallOutput {
        call_id: "legacy".into(),
        output: FunctionCallOutputPayload {
            body: FunctionCallOutputBody::Text("/work".into()),
            success: Some(true),
        },
    };
    let admitted = vec![call, output];
    let wire = serde_json::to_value(&admitted).unwrap();
    assert_eq!(wire[0]["call_id"], "legacy");
    let restored = serde_json::from_value(wire.clone()).unwrap();
    for items in [admitted, restored] {
        let prompt = ContextManager::prepare_items_for_prompt(items);
        assert_eq!(serde_json::to_value(&prompt).unwrap(), wire);
    }
}

#[test]
fn non_last_reasoning_tokens_return_zero_when_no_user_messages() {
    let history = create_history_with_items(vec![reasoning_with_encrypted_content(800)]);

    assert_eq!(history.get_non_last_reasoning_items_tokens(), 0);
}

#[test]
fn non_last_reasoning_tokens_ignore_entries_after_last_user() {
    let mut history = create_history_with_items(vec![
        reasoning_with_encrypted_content(900),
        user_msg("first"),
        reasoning_with_encrypted_content(1_000),
        user_msg("second"),
        reasoning_with_encrypted_content(2_000),
    ]);
    history.last_usage_item_count = history.raw_items().len();
    // first: (900 * 0.75 - 650) / 4 = 6.25 tokens
    // second: (1000 * 0.75 - 650) / 4 = 25 tokens
    // first + second = 62.5
    assert_eq!(history.get_non_last_reasoning_items_tokens(), 32);
}

#[test]
fn headerless_ordinary_work_prices_the_sampled_reasoning_prefix_on_its_own_route() {
    let provider = crate::model_provider_info::ModelProviderInfo::create_openai_provider();
    let endpoint = provider.fingerprint_for_base_url("https://chatgpt.com/backend-api/codex");
    let source = UsageSource {
        model: "gpt-6.1-sol",
        provider: "openai",
        endpoint: endpoint.as_deref(),
    };
    let other = UsageSource {
        endpoint: Some("another-deployment"),
        ..source
    };
    let projection = HelperProjection::plain(true);
    let reasoning = reasoning_with_encrypted_content(100_000);
    let reserve = estimate_item_token_count(&reasoning);
    let result = custom_tool_call_output("read", "tail");
    let tail = estimate_item_token_count(&result);
    let base = BaseInstructions::default();
    let policy = TruncationPolicy::Tokens(10_000);

    for (model, route, catalog, legacy, extra) in [
        (source.model, source, Some(true), false, 0),
        (source.model, source, None, true, 0),
        (source.model, source, Some(false), false, reserve),
        (source.model, other, Some(true), false, reserve),
        ("unknown", source, None, true, reserve),
    ] {
        let source = UsageSource { model, ..route };
        let mut history = create_history_with_items(vec![
            user_msg("first"),
            reasoning.clone(),
            user_msg("second"),
        ]);
        let usage = TokenUsage {
            input_tokens: 357_999 - tail,
            total_tokens: 357_999 - tail,
            ..Default::default()
        };
        history.update_token_info(&usage, Some(364_560), history.raw_items().len());
        history.set_measured_context(0, Some(model.to_owned()));
        history.mark_measured_projection(source, catalog, projection, 0);
        history.measured_base_tokens = Some(approx_token_count(&base.text) as i64);
        history.measured_tool_tokens = Some(0);
        if legacy {
            history
                .measured_surface
                .as_mut()
                .unwrap()
                .measured_reasoning_prefix = None;
        }
        history.record_items([&result], policy);
        let price =
            |h: &ContextManager| h.ordinary_transcript_tokens(source, &base, false, projection);
        assert_eq!(price(&history), Some(357_999 + extra));
        assert_eq!(history.projected_source_work(false), price(&history));
        assert_eq!(history.get_total_token_usage(false), 357_999 + extra);
        history.record_items([&assistant_msg("a")], policy);
        assert_eq!(price(&history), Some(358_000 + extra));
        assert_eq!(history.work_usage(), Some(&usage));
        let rebound = UsageSource {
            endpoint: Some("new"),
            ..source
        };
        assert_eq!(
            history.ordinary_transcript_tokens(rebound, &base, false, projection),
            None
        );
    }
}

#[test_case::test_case(false; "missing usage")]
#[test_case::test_case(true; "zero usage")]
fn usage_without_a_baseline_counts_initial_input(reported_zero: bool) {
    let item = user_msg("initial user message");
    let mut history = create_history_with_items(vec![item.clone()]);
    if reported_zero {
        history.set_token_info(TokenUsageInfo::new_or_append(
            &None,
            &Some(TokenUsage::default()),
            None,
        ));
    }
    assert_eq!(
        history.get_total_token_usage(false),
        estimate_item_token_count(&item)
    );
}

#[test_case::test_case(false; "reasoning excluded")]
#[test_case::test_case(true; "reasoning included")]
fn usage_boundary_keeps_unreported_model_output(includes_reasoning: bool) {
    let mut history = create_history_with_items(vec![assistant_msg("covered")]);
    history.update_token_info(
        &TokenUsage {
            total_tokens: 100,
            ..Default::default()
        },
        None,
        0,
    );
    let tail = vec![
        user_msg("next request"),
        reasoning_with_encrypted_content(2_000),
        user_msg("later boundary"),
    ];
    history.record_items(&tail, TruncationPolicy::Tokens(10_000));
    assert_eq!(
        history.get_total_token_usage(includes_reasoning),
        100 + tail.iter().map(estimate_item_token_count).sum::<i64>()
    );

    // A completed response with no output still covers its submitted input.
    let input_item_count = history.raw_items().len();
    history.update_token_info(
        &TokenUsage {
            total_tokens: 200,
            ..Default::default()
        },
        None,
        input_item_count,
    );
    let earlier_reasoning = if includes_reasoning {
        0
    } else {
        estimate_item_token_count(&tail[1])
    };
    assert_eq!(
        history.get_total_token_usage(includes_reasoning),
        200 + earlier_reasoning
    );
}

#[test]
fn helper_fit_uses_measured_work_only_for_a_known_unchanged_user_boundary() {
    let source = UsageSource {
        model: "source",
        provider: "one",
        endpoint: Some("route-a"),
    };
    let projection = HelperProjection::plain(true);
    let reasoning = reasoning_with_encrypted_content(64_000);
    let reserve = estimate_item_token_count(&reasoning);
    let mut history =
        create_history_with_items(vec![user_msg("first"), reasoning, user_msg("second")]);
    assert_eq!(
        history.helper_tokens_from_usage(source, false, projection),
        None
    );
    history.update_token_info(
        &TokenUsage {
            input_tokens: 700,
            output_tokens: 100,
            total_tokens: 800,
            ..Default::default()
        },
        None,
        history.raw_items().len(),
    );
    history.set_measured_context(40, None);
    let tool = custom_tool_call_output("tail", "new result");
    let policy = TruncationPolicy::Tokens(10_000);
    history.record_items([&tool], policy);
    let work = 800 - 40 + estimate_item_token_count(&tool);
    assert_eq!(
        history.helper_tokens_from_usage(source, false, projection),
        None
    );
    assert_eq!(history.work_usage_without_frames(false), work + reserve);

    let marker: ResponseItem = codex_protocol::models::DeveloperInstructions::new(
        crate::compact::AUTO_COMPACT_WORK_NOTES_REQUEST_TAG.to_owned(),
    )
    .into();
    for (model, expected) in [(None, None), (Some("source"), Some(work))] {
        let mut captured = history.clone();
        captured.set_measured_context(40, model.map(str::to_owned));
        captured.mark_measured_projection(source, None, projection, 0);
        let start = captured.raw_items().len();
        captured.record_session_item(&marker, policy, false);
        assert_eq!(
            captured
                .work_notes_baseline_at(start, source)
                .map(|b| b.work_tokens(
                    &BaseInstructions::default(),
                    crate::context_manager::HelperProjection::plain(true)
                )),
            expected
        );
        for other in [
            UsageSource {
                model: "other",
                ..source
            },
            UsageSource {
                provider: "two",
                ..source
            },
            UsageSource {
                endpoint: Some("route-b"),
                ..source
            },
            UsageSource {
                endpoint: None,
                ..source
            },
        ] {
            assert!(captured.work_notes_baseline_at(start, other).is_none());
        }
    }
    history.set_measured_context(40, Some("source".into()));
    assert_eq!(
        history.helper_tokens_from_usage(source, false, projection),
        None
    );
    history.mark_measured_projection(source, None, projection, 0);
    history.record_items([&user_msg("not yet measured")], policy);
    let conservative = history.work_usage_without_frames(false);
    assert_eq!(
        history.helper_tokens_from_usage(source, false, projection),
        Some(conservative)
    );
    let start = history.raw_items().len();
    history.record_session_item(&marker, policy, false);
    assert_eq!(
        history
            .work_notes_baseline_at(start, source)
            .map(|b| b.work_tokens(
                &BaseInstructions::default(),
                crate::context_manager::HelperProjection::plain(true)
            )),
        Some(conservative)
    );
}

#[test]
fn total_token_usage_includes_all_items_after_last_model_generated_item() {
    let assistant = assistant_msg("assistant boundary");
    let trailing_user = user_msg("tail user message");
    let trailing_output = custom_tool_call_output("tool-tail", "trailing output");
    let mut history = create_history_with_items(vec![
        user_msg("previous boundary"),
        assistant,
        trailing_user.clone(),
        trailing_output.clone(),
    ]);
    history.update_token_info(
        &TokenUsage {
            total_tokens: 100,
            ..Default::default()
        },
        None,
        2,
    );

    assert_eq!(
        history.get_total_token_usage(true),
        100 + estimate_item_token_count(&trailing_user)
            + estimate_item_token_count(&trailing_output)
    );
}

#[test]
fn continuation_cleanup_preserves_usage_boundary_before_unreported_reasoning() {
    let covered = assistant_msg("covered");
    let mut history = create_history_with_items(vec![covered.clone()]);
    history.update_token_info(
        &TokenUsage {
            total_tokens: 100,
            ..Default::default()
        },
        None,
        0,
    );
    let reasoning = reasoning_with_encrypted_content(2_000);
    let dangling = ResponseItem::FunctionCall {
        encrypted_content: None,
        status: None,
        id: None,
        name: "tool".into(),
        arguments: "{}".into(),
        call_id: "unfinished".into(),
    };
    history.record_items([&reasoning, &dangling], TruncationPolicy::Tokens(10_000));
    history.replace_for_continuation(vec![covered, reasoning.clone()]);
    assert_eq!(
        history.get_total_token_usage(true),
        100 + estimate_item_token_count(&reasoning)
    );
    history.remove_first_item();
    assert_eq!(
        history.get_total_token_usage(true),
        100 + estimate_item_token_count(&reasoning)
    );
}

#[test]
fn get_history_for_prompt_drops_ghost_commits() {
    let items = vec![ResponseItem::GhostSnapshot {
        ghost_commit: GhostCommit::new("ghost-1".to_string(), None, Vec::new(), Vec::new()),
    }];
    let history = create_history_with_items(items);
    let filtered = history.for_prompt();
    assert_eq!(filtered, vec![]);
}

#[test]
fn for_prompt_strips_images_for_text_only_models() {
    let user_with_image = ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "user".to_string(),
        content: vec![
            ContentItem::InputText {
                text: "inspect this".to_string(),
            },
            ContentItem::InputImage {
                image_url: "data:image/png;base64,AAA".to_string(),
            },
        ],
        end_turn: None,
        phase: None,
    };
    let call = ResponseItem::FunctionCall {
        encrypted_content: None,
        status: None,
        id: None,
        name: "view_image".to_string(),
        arguments: "{}".to_string(),
        call_id: "call-image".to_string(),
    };
    let output_with_image = ResponseItem::FunctionCallOutput {
        call_id: "call-image".to_string(),
        output: FunctionCallOutputPayload {
            body: FunctionCallOutputBody::ContentItems(vec![
                FunctionCallOutputContentItem::InputImage {
                    image_url: "data:image/png;base64,BBB".to_string(),
                },
                FunctionCallOutputContentItem::InputText {
                    text: "visible text".to_string(),
                },
            ]),
            success: Some(true),
        },
    };
    let history = create_history_with_items(vec![user_with_image, call, output_with_image]);

    let filtered = history.for_prompt_with_modalities(&[InputModality::Text]);

    assert_eq!(
        filtered,
        vec![
            ResponseItem::Message {
                encrypted_content: None,
                status: None,
                id: None,
                role: "user".to_string(),
                content: vec![
                    ContentItem::InputText {
                        text: "inspect this".to_string(),
                    },
                    ContentItem::InputText {
                        text: normalize::IMAGE_CONTENT_OMITTED_PLACEHOLDER.to_string(),
                    },
                ],
                end_turn: None,
                phase: None,
            },
            ResponseItem::FunctionCall {
                encrypted_content: None,
                status: None,
                id: None,
                name: "view_image".to_string(),
                arguments: "{}".to_string(),
                call_id: "call-image".to_string(),
            },
            ResponseItem::FunctionCallOutput {
                call_id: "call-image".to_string(),
                output: FunctionCallOutputPayload {
                    body: FunctionCallOutputBody::ContentItems(vec![
                        FunctionCallOutputContentItem::InputText {
                            text: normalize::IMAGE_CONTENT_OMITTED_PLACEHOLDER.to_string(),
                        },
                        FunctionCallOutputContentItem::InputText {
                            text: "visible text".to_string(),
                        },
                    ]),
                    success: Some(true),
                },
            },
        ]
    );
}

#[test]
fn image_data_url_payload_is_discounted_in_token_estimates() {
    let payload = "a".repeat(40_000);
    let image_item = ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "user".to_string(),
        content: vec![ContentItem::InputImage {
            image_url: format!("data:image/png;base64,{payload}"),
        }],
        end_turn: None,
        phase: None,
    };
    let text_item = ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "user".to_string(),
        content: vec![ContentItem::InputText { text: payload }],
        end_turn: None,
        phase: None,
    };

    assert!(estimate_item_token_count(&image_item) < estimate_item_token_count(&text_item) / 2);
}

#[test]
fn estimate_token_count_with_base_instructions_uses_provided_text() {
    let history = create_history_with_items(vec![assistant_msg("hello from history")]);
    let short_base = BaseInstructions {
        text: "short".to_string(),
    };
    let long_base = BaseInstructions {
        text: "x".repeat(1_000),
    };

    let short_estimate = history
        .estimate_token_count_with_base_instructions(&short_base)
        .expect("token estimate");
    let long_estimate = history
        .estimate_token_count_with_base_instructions(&long_base)
        .expect("token estimate");

    let expected_delta = approx_token_count_for_text(&long_base.text)
        - approx_token_count_for_text(&short_base.text);
    assert_eq!(long_estimate - short_estimate, expected_delta);
}

#[test]
fn remove_first_item_removes_matching_output_for_function_call() {
    let items = vec![
        ResponseItem::FunctionCall {
            encrypted_content: None,
            status: None,
            id: None,
            name: "do_it".to_string(),
            arguments: "{}".to_string(),
            call_id: "call-1".to_string(),
        },
        ResponseItem::FunctionCallOutput {
            call_id: "call-1".to_string(),
            output: FunctionCallOutputPayload::from_text("ok".to_string()),
        },
    ];
    let mut h = create_history_with_items(items);
    h.remove_first_item();
    assert_eq!(h.raw_items(), vec![]);
    assert_token_cache_matches(&h);
}

#[test]
fn remove_first_item_removes_matching_call_for_output() {
    let items = vec![
        ResponseItem::FunctionCallOutput {
            call_id: "call-2".to_string(),
            output: FunctionCallOutputPayload::from_text("ok".to_string()),
        },
        ResponseItem::FunctionCall {
            encrypted_content: None,
            status: None,
            id: None,
            name: "do_it".to_string(),
            arguments: "{}".to_string(),
            call_id: "call-2".to_string(),
        },
    ];
    let mut h = create_history_with_items(items);
    h.remove_first_item();
    assert_eq!(h.raw_items(), vec![]);
    assert_token_cache_matches(&h);
}

#[test]
fn remove_last_item_removes_matching_call_for_output() {
    let items = vec![
        user_msg("before tool call"),
        ResponseItem::FunctionCall {
            encrypted_content: None,
            status: None,
            id: None,
            name: "do_it".to_string(),
            arguments: "{}".to_string(),
            call_id: "call-delete-last".to_string(),
        },
        ResponseItem::FunctionCallOutput {
            call_id: "call-delete-last".to_string(),
            output: FunctionCallOutputPayload::from_text("ok".to_string()),
        },
    ];
    let mut h = create_history_with_items(items);

    assert!(h.remove_last_item());
    assert_eq!(h.raw_items(), vec![user_msg("before tool call")]);
    assert_token_cache_matches(&h);
}

#[test]
fn replace_last_turn_images_replaces_tool_output_images() {
    let items = vec![
        user_input_text_msg("hi"),
        ResponseItem::FunctionCallOutput {
            call_id: "call-1".to_string(),
            output: FunctionCallOutputPayload {
                body: FunctionCallOutputBody::ContentItems(vec![
                    FunctionCallOutputContentItem::InputImage {
                        image_url: "data:image/png;base64,AAA".to_string(),
                    },
                ]),
                success: Some(true),
            },
        },
    ];
    let mut history = create_history_with_items(items);

    assert!(history.replace_last_turn_images("Invalid image"));

    assert_eq!(
        history.raw_items(),
        vec![
            user_input_text_msg("hi"),
            ResponseItem::FunctionCallOutput {
                call_id: "call-1".to_string(),
                output: FunctionCallOutputPayload {
                    body: FunctionCallOutputBody::ContentItems(vec![
                        FunctionCallOutputContentItem::InputText {
                            text: "Invalid image".to_string(),
                        },
                    ]),
                    success: Some(true),
                },
            },
        ]
    );
    assert_token_cache_matches(&history);
}

#[test]
fn replace_last_turn_images_ignores_contextual_user_messages() {
    let items = vec![
        user_input_text_msg("hi"),
        ResponseItem::FunctionCallOutput {
            call_id: "call-1".to_string(),
            output: FunctionCallOutputPayload {
                body: FunctionCallOutputBody::ContentItems(vec![
                    FunctionCallOutputContentItem::InputImage {
                        image_url: "data:image/png;base64,AAA".to_string(),
                    },
                ]),
                success: Some(true),
            },
        },
        crate::compact::preserved_work_notes_message("notes"),
    ];
    let mut history = create_history_with_items(items);

    assert!(history.replace_last_turn_images("Invalid image"));

    assert_eq!(
        history.raw_items(),
        vec![
            user_input_text_msg("hi"),
            ResponseItem::FunctionCallOutput {
                call_id: "call-1".to_string(),
                output: FunctionCallOutputPayload {
                    body: FunctionCallOutputBody::ContentItems(vec![
                        FunctionCallOutputContentItem::InputText {
                            text: "Invalid image".to_string(),
                        },
                    ]),
                    success: Some(true),
                },
            },
            crate::compact::preserved_work_notes_message("notes"),
        ]
    );
    assert_token_cache_matches(&history);
}

#[test]
fn replace_last_turn_images_stops_at_real_user_boundary() {
    let items = vec![
        user_input_text_msg("hi"),
        ResponseItem::FunctionCallOutput {
            call_id: "call-1".to_string(),
            output: FunctionCallOutputPayload {
                body: FunctionCallOutputBody::ContentItems(vec![
                    FunctionCallOutputContentItem::InputImage {
                        image_url: "data:image/png;base64,AAA".to_string(),
                    },
                ]),
                success: Some(true),
            },
        },
        user_input_text_msg("new turn"),
    ];
    let mut history = create_history_with_items(items.clone());

    assert!(!history.replace_last_turn_images("Invalid image"));
    assert_eq!(history.raw_items(), items);
    assert_token_cache_matches(&history);
}

#[test]
fn replace_last_turn_images_does_not_touch_user_images() {
    let items = vec![ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "user".to_string(),
        content: vec![ContentItem::InputImage {
            image_url: "data:image/png;base64,AAA".to_string(),
        }],
        end_turn: None,
        phase: None,
    }];
    let mut history = create_history_with_items(items.clone());

    assert!(!history.replace_last_turn_images("Invalid image"));
    assert_eq!(history.raw_items(), items);
}

#[test]
fn remove_first_item_handles_local_shell_pair() {
    let items = vec![
        ResponseItem::LocalShellCall {
            encrypted_content: None,
            id: None,
            call_id: Some("call-3".to_string()),
            status: LocalShellStatus::Completed,
            action: LocalShellAction::Exec(LocalShellExecAction {
                command: vec!["echo".to_string(), "hi".to_string()],
                timeout_ms: None,
                working_directory: None,
                env: None,
                user: None,
            }),
        },
        ResponseItem::FunctionCallOutput {
            call_id: "call-3".to_string(),
            output: FunctionCallOutputPayload::from_text("ok".to_string()),
        },
    ];
    let mut h = create_history_with_items(items);
    h.remove_first_item();
    assert_eq!(h.raw_items(), vec![]);
    assert_token_cache_matches(&h);
}

#[test]
fn drop_last_n_user_turns_preserves_prefix() {
    let items = vec![
        assistant_msg("session prefix item"),
        user_msg("u1"),
        assistant_msg("a1"),
        user_msg("u2"),
        assistant_msg("a2"),
    ];

    let mut history = create_history_with_items(items);
    history.drop_last_n_user_turns(1);
    assert_eq!(
        history.for_prompt(),
        vec![
            assistant_msg("session prefix item"),
            user_msg("u1"),
            assistant_msg("a1"),
        ]
    );

    let mut history = create_history_with_items(vec![
        assistant_msg("session prefix item"),
        user_msg("u1"),
        assistant_msg("a1"),
        user_msg("u2"),
        assistant_msg("a2"),
    ]);
    history.drop_last_n_user_turns(99);
    assert_eq!(
        history.for_prompt(),
        vec![assistant_msg("session prefix item")]
    );
}

#[test]
fn drop_last_n_user_turns_trims_context_updates_before_rolled_back_turn() {
    let environment_update =
        user_input_text_msg("<environment_context>new cwd</environment_context>");
    let permissions_update = ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "developer".to_string(),
        content: vec![ContentItem::InputText {
            text: "<permissions instructions>\nupdated\n</permissions instructions>".to_string(),
        }],
        end_turn: None,
        phase: None,
    };
    let items = vec![
        user_input_text_msg("<environment_context>initial</environment_context>"),
        user_input_text_msg("turn 1 user"),
        assistant_msg("turn 1 assistant"),
        permissions_update,
        environment_update,
        user_input_text_msg("turn 2 user"),
        assistant_msg("turn 2 assistant"),
    ];

    let mut history = create_history_with_items(items);
    history.drop_last_n_user_turns(1);

    assert_eq!(
        history.for_prompt(),
        vec![
            user_input_text_msg("<environment_context>initial</environment_context>"),
            user_input_text_msg("turn 1 user"),
            assistant_msg("turn 1 assistant"),
        ]
    );
}

#[test]
fn drop_last_n_user_turns_ignores_session_prefix_user_messages() {
    let items = vec![
        user_input_text_msg("<environment_context>ctx</environment_context>"),
        user_input_text_msg("<user_instructions>do the thing</user_instructions>"),
        user_input_text_msg(
            "# AGENTS.md instructions for test_directory\n\n<INSTRUCTIONS>\ntest_text\n</INSTRUCTIONS>",
        ),
        user_input_text_msg(
            "<skill>\n<name>demo</name>\n<path>skills/demo/SKILL.md</path>\nbody\n</skill>",
        ),
        user_input_text_msg("<user_shell_command>echo 42</user_shell_command>"),
        user_input_text_msg("turn 1 user"),
        assistant_msg("turn 1 assistant"),
        user_input_text_msg("turn 2 user"),
        assistant_msg("turn 2 assistant"),
    ];

    let mut history = create_history_with_items(items);
    history.drop_last_n_user_turns(1);

    let expected_prefix_and_first_turn = vec![
        user_input_text_msg("<environment_context>ctx</environment_context>"),
        user_input_text_msg("<user_instructions>do the thing</user_instructions>"),
        user_input_text_msg(
            "# AGENTS.md instructions for test_directory\n\n<INSTRUCTIONS>\ntest_text\n</INSTRUCTIONS>",
        ),
        user_input_text_msg(
            "<skill>\n<name>demo</name>\n<path>skills/demo/SKILL.md</path>\nbody\n</skill>",
        ),
        user_input_text_msg("<user_shell_command>echo 42</user_shell_command>"),
        user_input_text_msg("turn 1 user"),
        assistant_msg("turn 1 assistant"),
    ];

    assert_eq!(history.for_prompt(), expected_prefix_and_first_turn);

    let expected_prefix_only = vec![
        user_input_text_msg("<environment_context>ctx</environment_context>"),
        user_input_text_msg("<user_instructions>do the thing</user_instructions>"),
        user_input_text_msg(
            "# AGENTS.md instructions for test_directory\n\n<INSTRUCTIONS>\ntest_text\n</INSTRUCTIONS>",
        ),
        user_input_text_msg(
            "<skill>\n<name>demo</name>\n<path>skills/demo/SKILL.md</path>\nbody\n</skill>",
        ),
        user_input_text_msg("<user_shell_command>echo 42</user_shell_command>"),
    ];

    let mut history = create_history_with_items(vec![
        user_input_text_msg("<environment_context>ctx</environment_context>"),
        user_input_text_msg("<user_instructions>do the thing</user_instructions>"),
        user_input_text_msg(
            "# AGENTS.md instructions for test_directory\n\n<INSTRUCTIONS>\ntest_text\n</INSTRUCTIONS>",
        ),
        user_input_text_msg(
            "<skill>\n<name>demo</name>\n<path>skills/demo/SKILL.md</path>\nbody\n</skill>",
        ),
        user_input_text_msg("<user_shell_command>echo 42</user_shell_command>"),
        user_input_text_msg("turn 1 user"),
        assistant_msg("turn 1 assistant"),
        user_input_text_msg("turn 2 user"),
        assistant_msg("turn 2 assistant"),
    ]);
    history.drop_last_n_user_turns(2);
    assert_eq!(history.for_prompt(), expected_prefix_only);

    let mut history = create_history_with_items(vec![
        user_input_text_msg("<environment_context>ctx</environment_context>"),
        user_input_text_msg("<user_instructions>do the thing</user_instructions>"),
        user_input_text_msg(
            "# AGENTS.md instructions for test_directory\n\n<INSTRUCTIONS>\ntest_text\n</INSTRUCTIONS>",
        ),
        user_input_text_msg(
            "<skill>\n<name>demo</name>\n<path>skills/demo/SKILL.md</path>\nbody\n</skill>",
        ),
        user_input_text_msg("<user_shell_command>echo 42</user_shell_command>"),
        user_input_text_msg("turn 1 user"),
        assistant_msg("turn 1 assistant"),
        user_input_text_msg("turn 2 user"),
        assistant_msg("turn 2 assistant"),
    ]);
    history.drop_last_n_user_turns(3);
    assert_eq!(history.for_prompt(), expected_prefix_only);
}

#[test]
fn drop_last_n_user_turns_skips_preserved_work_notes() {
    let work_notes = crate::compact::preserved_work_notes_message("notes to keep");
    let items = vec![
        user_input_text_msg("turn 1 user"),
        assistant_msg("turn 1 assistant"),
        work_notes,
    ];

    let mut history = create_history_with_items(items);
    history.drop_last_n_user_turns(1);

    assert_eq!(history.for_prompt(), Vec::<ResponseItem>::new());
}

#[test]
fn remove_first_item_handles_custom_tool_pair() {
    let items = vec![
        ResponseItem::CustomToolCall {
            encrypted_content: None,
            id: None,
            status: None,
            call_id: "tool-1".to_string(),
            name: "my_tool".to_string(),
            input: "{}".to_string(),
        },
        ResponseItem::CustomToolCallOutput {
            call_id: "tool-1".to_string(),
            output: "ok".to_string(),
        },
    ];
    let mut h = create_history_with_items(items);
    h.remove_first_item();
    assert_eq!(h.raw_items(), vec![]);
    assert_token_cache_matches(&h);
}

#[test]
fn normalization_retains_local_shell_outputs() {
    let items = vec![
        ResponseItem::LocalShellCall {
            encrypted_content: None,
            id: None,
            call_id: Some("shell-1".to_string()),
            status: LocalShellStatus::Completed,
            action: LocalShellAction::Exec(LocalShellExecAction {
                command: vec!["echo".to_string(), "hi".to_string()],
                timeout_ms: None,
                working_directory: None,
                env: None,
                user: None,
            }),
        },
        ResponseItem::FunctionCallOutput {
            call_id: "shell-1".to_string(),
            output: FunctionCallOutputPayload::from_text("Total output lines: 1\n\nok".to_string()),
        },
    ];

    let history = create_history_with_items(items.clone());
    let normalized = history.for_prompt();
    assert_eq!(normalized, items);
}

#[test]
fn record_items_truncates_function_call_output_content() {
    let mut history = ContextManager::new();
    // Any reasonably small token budget works; the test only cares that
    // truncation happens and the marker is present.
    let policy = TruncationPolicy::Tokens(1_000);
    let long_line = "a very long line to trigger truncation\n";
    let long_output = long_line.repeat(2_500);
    let item = ResponseItem::FunctionCallOutput {
        call_id: "call-100".to_string(),
        output: FunctionCallOutputPayload {
            body: FunctionCallOutputBody::Text(long_output.clone()),
            success: Some(true),
        },
    };

    history.record_items([&item], policy);

    assert_eq!(history.items.len(), 1);
    assert_token_cache_matches(&history);
    match &history.items[0] {
        ResponseItem::FunctionCallOutput { output, .. } => {
            let content = output.text_content().unwrap_or_default();
            assert_ne!(content, long_output);
            assert!(
                content.contains("tokens truncated"),
                "expected token-based truncation marker, got {content}"
            );
            assert!(
                content.contains("tokens truncated"),
                "expected truncation marker, got {content}"
            );
        }
        other => panic!("unexpected history item: {other:?}"),
    }
}

#[test]
fn record_items_truncates_custom_tool_call_output_content() {
    let mut history = ContextManager::new();
    let policy = TruncationPolicy::Tokens(1_000);
    let line = "custom output that is very long\n";
    let long_output = line.repeat(2_500);
    let item = ResponseItem::CustomToolCallOutput {
        call_id: "tool-200".to_string(),
        output: long_output.clone(),
    };

    history.record_items([&item], policy);

    assert_eq!(history.items.len(), 1);
    assert_token_cache_matches(&history);
    match &history.items[0] {
        ResponseItem::CustomToolCallOutput { output, .. } => {
            assert_ne!(output, &long_output);
            assert!(
                output.contains("tokens truncated"),
                "expected token-based truncation marker, got {output}"
            );
            assert!(
                output.contains("tokens truncated") || output.contains("bytes truncated"),
                "expected truncation marker, got {output}"
            );
        }
        other => panic!("unexpected history item: {other:?}"),
    }
}

#[test]
fn record_items_respects_custom_token_limit() {
    let mut history = ContextManager::new();
    let policy = TruncationPolicy::Tokens(10);
    let long_output = "tokenized content repeated many times ".repeat(200);
    let item = ResponseItem::FunctionCallOutput {
        call_id: "call-custom-limit".to_string(),
        output: FunctionCallOutputPayload {
            body: FunctionCallOutputBody::Text(long_output),
            success: Some(true),
        },
    };

    history.record_items([&item], policy);
    assert_token_cache_matches(&history);

    let stored = match &history.items[0] {
        ResponseItem::FunctionCallOutput { output, .. } => output,
        other => panic!("unexpected history item: {other:?}"),
    };
    assert!(
        stored
            .text_content()
            .is_some_and(|content| content.contains("tokens truncated"))
    );
}

fn assert_truncated_message_matches(message: &str, line: &str, expected_removed: usize) {
    let pattern = truncated_message_pattern(line);
    let regex = Regex::new(&pattern).unwrap_or_else(|err| {
        panic!("failed to compile regex {pattern}: {err}");
    });
    let captures = regex
        .captures(message)
        .unwrap_or_else(|| panic!("message failed to match pattern {pattern}: {message}"));
    let body = captures
        .name("body")
        .expect("missing body capture")
        .as_str();
    assert!(
        body.len() <= EXEC_FORMAT_MAX_BYTES,
        "body exceeds byte limit: {} bytes",
        body.len()
    );
    let removed: usize = captures
        .name("removed")
        .expect("missing removed capture")
        .as_str()
        .parse()
        .unwrap_or_else(|err| panic!("invalid removed tokens: {err}"));
    assert_eq!(removed, expected_removed, "mismatched removed token count");
}

fn truncated_message_pattern(line: &str) -> String {
    let escaped_line = regex_lite::escape(line);
    format!(r"(?s)^(?P<body>{escaped_line}.*?)(?:\r?)?…(?P<removed>\d+) tokens truncated…(?:.*)?$")
}

#[test]
fn format_exec_output_truncates_large_error() {
    let line = "very long execution error line that should trigger truncation\n";
    let large_error = line.repeat(2_500); // way beyond both byte and line limits

    let truncated = truncate_exec_output(&large_error);

    assert_truncated_message_matches(&truncated, line, 36250);
    assert_ne!(truncated, large_error);
}

#[test]
fn format_exec_output_marks_byte_truncation_without_omitted_lines() {
    let long_line = "a".repeat(EXEC_FORMAT_MAX_BYTES + 10000);
    let truncated = truncate_exec_output(&long_line);
    assert_ne!(truncated, long_line);
    assert_truncated_message_matches(&truncated, "a", 2500);
    assert!(
        !truncated.contains("omitted"),
        "line omission marker should not appear when no lines were dropped: {truncated}"
    );
}

#[test]
fn format_exec_output_returns_original_when_within_limits() {
    let content = "example output\n".repeat(10);
    assert_eq!(truncate_exec_output(&content), content);
}

#[test]
fn format_exec_output_reports_omitted_lines_and_keeps_head_and_tail() {
    let total_lines = 2_000;
    let filler = "x".repeat(64);
    let content: String = (0..total_lines)
        .map(|idx| format!("line-{idx}-{filler}\n"))
        .collect();

    let truncated = truncate_exec_output(&content);
    assert_truncated_message_matches(&truncated, "line-0-", 34_723);
    assert!(
        truncated.contains("line-0-"),
        "expected head line to remain: {truncated}"
    );

    let last_line = format!("line-{}-", total_lines - 1);
    assert!(
        truncated.contains(&last_line),
        "expected tail line to remain: {truncated}"
    );
}

#[test]
fn format_exec_output_prefers_line_marker_when_both_limits_exceeded() {
    let total_lines = 300;
    let long_line = "x".repeat(256);
    let content: String = (0..total_lines)
        .map(|idx| format!("line-{idx}-{long_line}\n"))
        .collect();

    let truncated = truncate_exec_output(&content);

    assert_truncated_message_matches(&truncated, "line-0-", 17_423);
}

#[cfg(not(debug_assertions))]
#[test]
fn normalize_adds_missing_output_for_function_call() {
    let items = vec![ResponseItem::FunctionCall {
        encrypted_content: None,
        status: None,
        id: None,
        name: "do_it".to_string(),
        arguments: "{}".to_string(),
        call_id: "call-x".to_string(),
    }];
    let mut h = create_history_with_items(items);

    h.normalize_history();
    assert_token_cache_matches(&h);

    assert_eq!(
        h.raw_items(),
        vec![
            ResponseItem::FunctionCall {
                encrypted_content: None,
                status: None,
                id: None,
                name: "do_it".to_string(),
                arguments: "{}".to_string(),
                call_id: "call-x".to_string(),
            },
            ResponseItem::FunctionCallOutput {
                call_id: "call-x".to_string(),
                output: FunctionCallOutputPayload::from_text("aborted".to_string()),
            },
        ]
    );
}

#[cfg(not(debug_assertions))]
#[test]
fn normalize_adds_missing_output_for_custom_tool_call() {
    let items = vec![ResponseItem::CustomToolCall {
        encrypted_content: None,
        id: None,
        status: None,
        call_id: "tool-x".to_string(),
        name: "custom".to_string(),
        input: "{}".to_string(),
    }];
    let mut h = create_history_with_items(items);

    h.normalize_history();

    assert_eq!(
        h.raw_items(),
        vec![
            ResponseItem::CustomToolCall {
                encrypted_content: None,
                id: None,
                status: None,
                call_id: "tool-x".to_string(),
                name: "custom".to_string(),
                input: "{}".to_string(),
            },
            ResponseItem::CustomToolCallOutput {
                call_id: "tool-x".to_string(),
                output: "aborted".to_string(),
            },
        ]
    );
}

#[cfg(not(debug_assertions))]
#[test]
fn normalize_adds_missing_output_for_local_shell_call_with_id() {
    let items = vec![ResponseItem::LocalShellCall {
        encrypted_content: None,
        id: None,
        call_id: Some("shell-1".to_string()),
        status: LocalShellStatus::Completed,
        action: LocalShellAction::Exec(LocalShellExecAction {
            command: vec!["echo".to_string(), "hi".to_string()],
            timeout_ms: None,
            working_directory: None,
            env: None,
            user: None,
        }),
    }];
    let mut h = create_history_with_items(items);

    h.normalize_history();

    assert_eq!(
        h.raw_items(),
        vec![
            ResponseItem::LocalShellCall {
                encrypted_content: None,
                id: None,
                call_id: Some("shell-1".to_string()),
                status: LocalShellStatus::Completed,
                action: LocalShellAction::Exec(LocalShellExecAction {
                    command: vec!["echo".to_string(), "hi".to_string()],
                    timeout_ms: None,
                    working_directory: None,
                    env: None,
                    user: None,
                }),
            },
            ResponseItem::FunctionCallOutput {
                call_id: "shell-1".to_string(),
                output: FunctionCallOutputPayload::from_text("aborted".to_string()),
            },
        ]
    );
}

#[cfg(not(debug_assertions))]
#[test]
fn normalize_removes_orphan_function_call_output() {
    let items = vec![ResponseItem::FunctionCallOutput {
        call_id: "orphan-1".to_string(),
        output: FunctionCallOutputPayload::from_text("ok".to_string()),
    }];
    let mut h = create_history_with_items(items);

    h.normalize_history();

    assert_eq!(h.raw_items(), vec![]);
}

#[cfg(not(debug_assertions))]
#[test]
fn normalize_removes_orphan_custom_tool_call_output() {
    let items = vec![ResponseItem::CustomToolCallOutput {
        call_id: "orphan-2".to_string(),
        output: "ok".to_string(),
    }];
    let mut h = create_history_with_items(items);

    h.normalize_history();

    assert_eq!(h.raw_items(), vec![]);
}

#[cfg(not(debug_assertions))]
#[test]
fn normalize_mixed_inserts_and_removals() {
    let items = vec![
        // Will get an inserted output
        ResponseItem::FunctionCall {
            encrypted_content: None,
            status: None,
            id: None,
            name: "f1".to_string(),
            arguments: "{}".to_string(),
            call_id: "c1".to_string(),
        },
        // Orphan output that should be removed
        ResponseItem::FunctionCallOutput {
            call_id: "c2".to_string(),
            output: FunctionCallOutputPayload::from_text("ok".to_string()),
        },
        // Will get an inserted custom tool output
        ResponseItem::CustomToolCall {
            encrypted_content: None,
            id: None,
            status: None,
            call_id: "t1".to_string(),
            name: "tool".to_string(),
            input: "{}".to_string(),
        },
        // Local shell call also gets an inserted function call output
        ResponseItem::LocalShellCall {
            encrypted_content: None,
            id: None,
            call_id: Some("s1".to_string()),
            status: LocalShellStatus::Completed,
            action: LocalShellAction::Exec(LocalShellExecAction {
                command: vec!["echo".to_string()],
                timeout_ms: None,
                working_directory: None,
                env: None,
                user: None,
            }),
        },
    ];
    let mut h = create_history_with_items(items);

    h.normalize_history();

    assert_eq!(
        h.raw_items(),
        vec![
            ResponseItem::FunctionCall {
                encrypted_content: None,
                status: None,
                id: None,
                name: "f1".to_string(),
                arguments: "{}".to_string(),
                call_id: "c1".to_string(),
            },
            ResponseItem::FunctionCallOutput {
                call_id: "c1".to_string(),
                output: FunctionCallOutputPayload::from_text("aborted".to_string()),
            },
            ResponseItem::CustomToolCall {
                encrypted_content: None,
                id: None,
                status: None,
                call_id: "t1".to_string(),
                name: "tool".to_string(),
                input: "{}".to_string(),
            },
            ResponseItem::CustomToolCallOutput {
                call_id: "t1".to_string(),
                output: "aborted".to_string(),
            },
            ResponseItem::LocalShellCall {
                encrypted_content: None,
                id: None,
                call_id: Some("s1".to_string()),
                status: LocalShellStatus::Completed,
                action: LocalShellAction::Exec(LocalShellExecAction {
                    command: vec!["echo".to_string()],
                    timeout_ms: None,
                    working_directory: None,
                    env: None,
                    user: None,
                }),
            },
            ResponseItem::FunctionCallOutput {
                call_id: "s1".to_string(),
                output: FunctionCallOutputPayload::from_text("aborted".to_string()),
            },
        ]
    );
}

#[test]
fn normalize_adds_missing_output_for_function_call_inserts_output() {
    let items = vec![ResponseItem::FunctionCall {
        encrypted_content: None,
        status: None,
        id: None,
        name: "do_it".to_string(),
        arguments: "{}".to_string(),
        call_id: "call-x".to_string(),
    }];
    let mut h = create_history_with_items(items);
    h.normalize_history();
    assert_eq!(
        h.raw_items(),
        vec![
            ResponseItem::FunctionCall {
                encrypted_content: None,
                status: None,
                id: None,
                name: "do_it".to_string(),
                arguments: "{}".to_string(),
                call_id: "call-x".to_string(),
            },
            ResponseItem::FunctionCallOutput {
                call_id: "call-x".to_string(),
                output: FunctionCallOutputPayload::from_text("aborted".to_string()),
            },
        ]
    );
}

#[cfg(debug_assertions)]
#[test]
#[should_panic]
fn normalize_adds_missing_output_for_custom_tool_call_panics_in_debug() {
    let items = vec![ResponseItem::CustomToolCall {
        encrypted_content: None,
        id: None,
        status: None,
        call_id: "tool-x".to_string(),
        name: "custom".to_string(),
        input: "{}".to_string(),
    }];
    let mut h = create_history_with_items(items);
    h.normalize_history();
}

#[cfg(debug_assertions)]
#[test]
#[should_panic]
fn normalize_adds_missing_output_for_local_shell_call_with_id_panics_in_debug() {
    let items = vec![ResponseItem::LocalShellCall {
        encrypted_content: None,
        id: None,
        call_id: Some("shell-1".to_string()),
        status: LocalShellStatus::Completed,
        action: LocalShellAction::Exec(LocalShellExecAction {
            command: vec!["echo".to_string(), "hi".to_string()],
            timeout_ms: None,
            working_directory: None,
            env: None,
            user: None,
        }),
    }];
    let mut h = create_history_with_items(items);
    h.normalize_history();
}

#[cfg(debug_assertions)]
#[test]
#[should_panic]
fn normalize_removes_orphan_function_call_output_panics_in_debug() {
    let items = vec![ResponseItem::FunctionCallOutput {
        call_id: "orphan-1".to_string(),
        output: FunctionCallOutputPayload::from_text("ok".to_string()),
    }];
    let mut h = create_history_with_items(items);
    h.normalize_history();
}

#[cfg(debug_assertions)]
#[test]
#[should_panic]
fn normalize_removes_orphan_custom_tool_call_output_panics_in_debug() {
    let items = vec![ResponseItem::CustomToolCallOutput {
        call_id: "orphan-2".to_string(),
        output: "ok".to_string(),
    }];
    let mut h = create_history_with_items(items);
    h.normalize_history();
}

#[cfg(debug_assertions)]
#[test]
#[should_panic]
fn normalize_mixed_inserts_and_removals_panics_in_debug() {
    let items = vec![
        ResponseItem::FunctionCall {
            encrypted_content: None,
            status: None,
            id: None,
            name: "f1".to_string(),
            arguments: "{}".to_string(),
            call_id: "c1".to_string(),
        },
        ResponseItem::FunctionCallOutput {
            call_id: "c2".to_string(),
            output: FunctionCallOutputPayload::from_text("ok".to_string()),
        },
        ResponseItem::CustomToolCall {
            encrypted_content: None,
            id: None,
            status: None,
            call_id: "t1".to_string(),
            name: "tool".to_string(),
            input: "{}".to_string(),
        },
        ResponseItem::LocalShellCall {
            encrypted_content: None,
            id: None,
            call_id: Some("s1".to_string()),
            status: LocalShellStatus::Completed,
            action: LocalShellAction::Exec(LocalShellExecAction {
                command: vec!["echo".to_string()],
                timeout_ms: None,
                working_directory: None,
                env: None,
                user: None,
            }),
        },
    ];
    let mut h = create_history_with_items(items);
    h.normalize_history();
}
