use super::*;
use crate::CodexAuth;
use crate::config::ConfigBuilder;
use crate::config::test_config;
use crate::exec::ExecToolCallOutput;
use crate::function_tool::FunctionCallError;
use crate::shell::default_user_shell;
use crate::tools::format_exec_output_str;

use codex_protocol::ThreadId;
use codex_protocol::items::TurnItem;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::models::FunctionCallOutputPayload;

use crate::protocol::CompactedItem;
use crate::protocol::CreditsSnapshot;
use crate::protocol::InitialHistory;
use crate::protocol::NonSteerableTurnKind;
use crate::protocol::RateLimitSnapshot;
use crate::protocol::RateLimitWindow;
use crate::protocol::ResumedHistory;
use crate::protocol::TokenCountEvent;
use crate::protocol::TokenUsage;
use crate::protocol::TokenUsageInfo;
use crate::state::PendingContinuationTarget;
use crate::state::TaskKind;
use crate::state::TurnInput;
use crate::tasks::SessionTask;
use crate::tasks::SessionTaskContext;
use crate::tools::ToolRouter;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;
use crate::tools::handlers::ShellHandler;
use crate::tools::handlers::UnifiedExecHandler;
use crate::tools::registry::ToolHandler;
use crate::turn_diff_tracker::TurnDiffTracker;
use codex_app_server_protocol::AppInfo;
use codex_otel::TelemetryAuthMode;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseInputItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::user_input::ByteRange;
use codex_protocol::user_input::TextElement;
use std::path::Path;
use std::time::Duration;
use tokio::time::sleep;

use codex_protocol::mcp::CallToolResult as McpCallToolResult;
use pretty_assertions::assert_eq;

#[path = "compaction_tests.rs"]
mod compaction;
#[path = "completion_review_tests.rs"]
mod completion_review;
pub(super) use completion_review::attach_recorder;
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration as StdDuration;

struct InstructionsTestCase {
    slug: &'static str,
}

fn user_message(text: &str) -> ResponseItem {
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

fn assistant_message(text: &str) -> ResponseItem {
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

#[tokio::test]
async fn request_context_usage_replays_atomic_prefixes_and_duplicate_token_events() {
    let (session, context) = make_session_and_context().await;
    let expected = |info, request_context_tokens, server_reasoning_included| {
        Some(rollout_reconstruction::ReconstructedTokenUsage {
            info,
            source_model: None,
            request_context_tokens,
            server_reasoning_included,
            last_usage_item_count: 0,
            measured_item_tokens: None,
            measured_format_delta: None,
            measured_base_tokens: None,
            helper: None,
            measured_tool_tokens: None,
            measured_surface: None,
            rejected_context: None,
            work_notes_baseline: None,
        })
    };
    let info = TokenUsageInfo::new_or_append(
        &None,
        &Some(TokenUsage {
            input_tokens: 11_200,
            total_tokens: 11_200,
            ..Default::default()
        }),
        Some(24_000),
    )
    .unwrap();
    let event = RolloutItem::EventMsg(EventMsg::TokenCount(TokenCountEvent {
        info: Some(info.clone()),
        rate_limits: None,
    }));
    let records = [
        event.clone(),
        RolloutItem::TokenUsageContext {
            info: info.clone(),
            source_model: None,
            request_context_tokens: 5_000,
            server_reasoning_included: true,
            last_usage_item_count: None,
            measured_item_tokens: None,
            measured_format_delta: None,
            measured_base_tokens: None,
            helper: None,
            measured_tool_tokens: None,
            measured_surface: None,
            rejected_context: None,
        },
        event.clone(),
        event.clone(),
        RolloutItem::TokenUsageContext {
            info: info.clone(),
            source_model: None,
            request_context_tokens: 0,
            server_reasoning_included: false,
            last_usage_item_count: None,
            measured_item_tokens: None,
            measured_format_delta: None,
            measured_base_tokens: None,
            helper: None,
            measured_tool_tokens: None,
            measured_surface: None,
            rejected_context: None,
        },
        event,
    ];
    for (prefix, context_tokens, reasoning_included) in [
        (1, 0, false),
        (2, 5_000, true),
        (3, 5_000, true),
        (4, 5_000, true),
        (5, 0, false),
        (6, 0, false),
    ] {
        assert_eq!(
            session
                .reconstruct_history_from_rollout(&context, &records[..prefix])
                .await
                .token_usage,
            expected(info.clone(), context_tokens, reasoning_included),
            "prefix {prefix}"
        );
    }
    let mut capacity = info.clone();
    capacity.fill_to_context_window(24_000);
    let mut records_with_capacity = records[..2].to_vec();
    for normalized_total in [false, true] {
        if normalized_total {
            capacity.total_token_usage = info.total_token_usage.clone();
        }
        let mut context_record = records[4].clone();
        let RolloutItem::TokenUsageContext { info: stored, .. } = &mut context_record else {
            unreachable!();
        };
        *stored = capacity.clone();
        records_with_capacity.extend([
            context_record,
            RolloutItem::EventMsg(EventMsg::TokenCount(TokenCountEvent {
                info: Some(capacity.clone()),
                rate_limits: None,
            })),
        ]);
        assert_eq!(
            session
                .reconstruct_history_from_rollout(&context, &records_with_capacity)
                .await
                .token_usage,
            expected(info.clone(), 5_000, true),
        );
    }
    let mut legacy = serde_json::to_value(&records[1]).unwrap();
    legacy["payload"]
        .as_object_mut()
        .unwrap()
        .remove("server_reasoning_included");
    let legacy = serde_json::from_value(legacy).unwrap();
    assert_eq!(
        session
            .reconstruct_history_from_rollout(&context, &[legacy])
            .await
            .token_usage,
        expected(info.clone(), 5_000, false)
    );
    let records = [
        records[1].clone(),
        RolloutItem::Compacted(CompactedItem {
            checkpoint: None,
            message: String::new(),
            replacement_history: Some(Vec::new()),
        }),
        records[0].clone(),
    ];
    let mut local = info.clone();
    local.last_token_usage = TokenUsage {
        total_tokens: ContextManager::new()
            .estimate_token_count_with_base_instructions(&session.get_base_instructions().await)
            .unwrap(),
        ..Default::default()
    };
    local.model_context_window = context.model_context_window();
    assert_eq!(
        session
            .reconstruct_history_from_rollout(&context, &records)
            .await
            .token_usage,
        expected(local, 0, true)
    );
    let mut changed = info.clone();
    changed.last_token_usage.total_tokens += 1;
    let records = [
        RolloutItem::TokenUsageContext {
            info,
            source_model: None,
            request_context_tokens: 5_000,
            server_reasoning_included: true,
            last_usage_item_count: None,
            measured_item_tokens: None,
            measured_format_delta: None,
            measured_base_tokens: None,
            helper: None,
            measured_tool_tokens: None,
            measured_surface: None,
            rejected_context: None,
        },
        RolloutItem::EventMsg(EventMsg::TokenCount(TokenCountEvent {
            info: Some(changed.clone()),
            rate_limits: None,
        })),
    ];
    assert_eq!(
        session
            .reconstruct_history_from_rollout(&context, &records)
            .await
            .token_usage,
        expected(changed, 0, false)
    );
}

#[tokio::test]
async fn reasoning_accounting_changes_only_with_a_completed_usage_baseline() {
    let (session, context) = make_session_and_context().await;
    let usage = TokenUsage {
        input_tokens: 11_200,
        total_tokens: 11_200,
        ..Default::default()
    };
    let zero_usage = TokenUsage::default();
    for (reported, frame_tokens, reasoning_included, expected) in [
        (Some(&usage), 5_000, true, (5_000, true)),
        (None, 0, false, (5_000, true)),
        (Some(&zero_usage), 0, false, (5_000, true)),
        (Some(&usage), 0, false, (0, false)),
        (None, 5_000, true, (0, false)),
    ] {
        let before = session.state.lock().await.token_info();
        session
            .update_token_usage_info_with_request_context(
                &context,
                ResponseUsage {
                    tokens: reported,
                    endpoint: context.current_endpoint().as_deref(),
                },
                frame_tokens,
                reasoning_included,
                0,
                &crate::Prompt::default(),
            )
            .await;
        let state = session.state.lock().await;
        assert_eq!(
            (
                state.history.request_context_tokens(),
                state.server_reasoning_included()
            ),
            expected
        );
        if reported.is_none_or(|usage| usage.total_tokens == 0) {
            assert_eq!(state.token_info(), before);
        }
    }
}

#[test_case::test_case(false, false; "legacy token event")]
#[test_case::test_case(true, false; "legacy context")]
#[test_case::test_case(true, true; "explicit empty output boundary")]
#[tokio::test]
async fn usage_boundary_replays_unreported_output(context_record: bool, explicit_boundary: bool) {
    let (session, context) = make_session_and_context().await;
    let info = TokenUsageInfo::new_or_append(
        &None,
        &Some(TokenUsage {
            total_tokens: 100,
            ..Default::default()
        }),
        None,
    )
    .unwrap();
    let history = [
        user_message("first request"),
        assistant_message("covered answer"),
        user_message("input to an empty successful response"),
        ResponseItem::Reasoning {
            id: "unreported".into(),
            summary: vec![],
            content: None,
            encrypted_content: Some("x".repeat(2_000)),
        },
        user_message("later user boundary"),
    ];
    let event = RolloutItem::EventMsg(EventMsg::TokenCount(TokenCountEvent {
        info: Some(info.clone()),
        rate_limits: None,
    }));
    let mut records = history[..3]
        .iter()
        .cloned()
        .map(RolloutItem::ResponseItem)
        .collect::<Vec<_>>();
    if context_record {
        records.push(RolloutItem::TokenUsageContext {
            source_model: None,
            info: info.clone(),
            request_context_tokens: 10,
            server_reasoning_included: true,
            last_usage_item_count: explicit_boundary.then_some(3),
            measured_item_tokens: None,
            measured_format_delta: None,
            measured_base_tokens: None,
            helper: None,
            measured_tool_tokens: None,
            measured_surface: None,
            rejected_context: None,
        });
    }
    records.push(event.clone());
    records.extend(history[3..].iter().cloned().map(RolloutItem::ResponseItem));
    records.push(event);
    let reconstructed = session
        .reconstruct_history_from_rollout(&context, &records)
        .await;
    let covered_item_count = if explicit_boundary { 3 } else { 2 };
    assert_eq!(
        reconstructed.token_usage,
        Some(rollout_reconstruction::ReconstructedTokenUsage {
            info,
            source_model: None,
            request_context_tokens: if context_record { 10 } else { 0 },
            server_reasoning_included: context_record,
            last_usage_item_count: covered_item_count,
            measured_item_tokens: None,
            measured_format_delta: None,
            measured_base_tokens: None,
            helper: None,
            measured_tool_tokens: None,
            measured_surface: None,
            rejected_context: None,
            work_notes_baseline: None,
        })
    );
    session
        .replace_with_reconstructed_rollout(reconstructed)
        .await;
    assert_eq!(
        session.get_total_token_usage().await,
        100 + history[covered_item_count..]
            .iter()
            .map(crate::context_manager::estimate_item_token_count)
            .sum::<i64>()
    );
}

fn review_rollout_user_message(text: &str) -> ResponseItem {
    ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: Some("review_rollout_user".to_string()),
        role: "user".to_string(),
        content: vec![ContentItem::InputText {
            text: text.to_string(),
        }],
        end_turn: None,
        phase: None,
    }
}

fn context_item_with_model(turn_context: &TurnContext, model: &str) -> TurnContextItem {
    let mut item = turn_context.to_turn_context_item();
    item.model = model.to_string();
    item
}

fn developer_texts(items: &[ResponseItem]) -> Vec<&str> {
    items
        .iter()
        .filter_map(|item| match item {
            ResponseItem::Message { role, content, .. } if role == "developer" => {
                let [ContentItem::InputText { text }] = content.as_slice() else {
                    return None;
                };
                Some(text.as_str())
            }
            _ => None,
        })
        .collect()
}

fn make_connector(id: &str, name: &str) -> AppInfo {
    AppInfo {
        id: id.to_string(),
        name: name.to_string(),
        description: None,
        logo_url: None,
        logo_url_dark: None,
        distribution_channel: None,
        install_url: None,
        is_accessible: true,
    }
}

#[tokio::test]
async fn get_base_instructions_no_user_content() {
    let test_cases = vec![
        InstructionsTestCase { slug: "gpt-5.4" },
        InstructionsTestCase {
            slug: "gpt-5.4-mini",
        },
        InstructionsTestCase {
            slug: "gpt-5.3-codex",
        },
        InstructionsTestCase {
            slug: "gpt-5.3-codex-spark",
        },
        InstructionsTestCase { slug: "gpt-5.2" },
        InstructionsTestCase {
            slug: "codex-auto-review",
        },
    ];

    let (session, _turn_context) = make_session_and_context().await;

    for test_case in test_cases {
        let config = test_config();
        let model_info = ModelsManager::construct_model_info_offline(test_case.slug, &config);

        {
            let mut state = session.state.lock().await;
            state.session_configuration.base_instructions = model_info.base_instructions.clone();
        }

        let base_instructions = session.get_base_instructions().await;
        assert_eq!(base_instructions.text, model_info.base_instructions);
    }
}

#[test]
fn session_base_instructions_use_overlay_final_before_history() {
    let config = test_config();
    let model_info = ModelsManager::construct_model_info_offline("gpt-5.4", &config);
    let history = InitialHistory::Forked(vec![RolloutItem::SessionMeta(
        codex_protocol::protocol::SessionMetaLine {
            meta: codex_protocol::protocol::SessionMeta {
                base_instructions: Some(BaseInstructions {
                    text: "history instructions".to_string(),
                }),
                ..Default::default()
            },
            git: None,
        },
    )]);

    let resolved = resolve_session_base_instructions(
        &config,
        &model_info,
        &history,
        Some("overlay final instructions"),
    );

    assert_eq!(resolved, ("overlay final instructions".to_owned(), false));
}

#[test]
fn saved_catalog_base_is_reused_only_for_its_recorded_selection() {
    let mut config = test_config();
    config.base_instructions = None;
    config.personality = Some(Personality::None);
    let model = ModelsManager::construct_model_info_offline("gpt-5.4", &config);
    let catalog_text = model.get_model_instructions(config.personality);
    let origin =
        |model: &str, personality_disabled| codex_protocol::protocol::CatalogInstructionsSource {
            model: model.into(),
            personality_disabled,
        };
    for (source, text, catalog) in [
        (None, "archived base", false),
        (Some(origin(&model.slug, true)), "archived base", true),
        (
            Some(origin(&model.slug, false)),
            catalog_text.as_str(),
            true,
        ),
        (Some(origin("other", true)), catalog_text.as_str(), true),
    ] {
        let history = InitialHistory::Forked(vec![RolloutItem::SessionMeta(
            codex_protocol::protocol::SessionMetaLine {
                meta: codex_protocol::protocol::SessionMeta {
                    base_instructions: Some(BaseInstructions {
                        text: "archived base".into(),
                    }),
                    catalog_instructions_source: source,
                    ..Default::default()
                },
                git: None,
            },
        )]);
        assert_eq!(
            resolve_session_base_instructions(&config, &model, &history, None),
            (text.to_owned(), catalog)
        );
    }
}

#[test]
fn session_base_instructions_keep_config_override_strongest() {
    let mut config = test_config();
    config.base_instructions = Some("config instructions".to_string());
    let model_info = ModelsManager::construct_model_info_offline("gpt-5.4", &config);

    let resolved = resolve_session_base_instructions(
        &config,
        &model_info,
        &InitialHistory::New,
        Some("overlay final instructions"),
    );

    assert_eq!(resolved, ("config instructions".to_owned(), false));
}

#[test]
fn filter_connectors_for_input_skips_duplicate_slug_mentions() {
    let connectors = vec![
        make_connector("one", "Foo Bar"),
        make_connector("two", "Foo-Bar"),
    ];
    let input = vec![user_message("use $foo-bar")];
    let explicit_app_paths = Vec::new();
    let skill_name_counts_lower = HashMap::new();

    let selected = filter_connectors_for_input(
        connectors,
        &input,
        &explicit_app_paths,
        &skill_name_counts_lower,
    );

    assert_eq!(selected, Vec::new());
}

#[test]
fn filter_connectors_for_input_skips_when_skill_name_conflicts() {
    let connectors = vec![make_connector("one", "Todoist")];
    let input = vec![user_message("use $todoist")];
    let explicit_app_paths = Vec::new();
    let skill_name_counts_lower = HashMap::from([("todoist".to_string(), 1)]);

    let selected = filter_connectors_for_input(
        connectors,
        &input,
        &explicit_app_paths,
        &skill_name_counts_lower,
    );

    assert_eq!(selected, Vec::new());
}

#[tokio::test]
async fn reconstruct_history_matches_live_compactions() {
    let (session, turn_context) = make_session_and_context().await;
    let (rollout_items, expected) = sample_rollout(&session, &turn_context).await;

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(expected, reconstructed.history);
}

#[tokio::test]
async fn rollout_reconstruction_restores_reference_context_item_after_regular_turn() {
    let (session, turn_context) = make_session_and_context().await;
    let context_item = turn_context.to_turn_context_item();
    let history = vec![user_message("hello"), assistant_message("hi")];
    let rollout_items = vec![
        RolloutItem::TurnContext(context_item.clone()),
        RolloutItem::ResponseItem(history[0].clone()),
        RolloutItem::ResponseItem(history[1].clone()),
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed,
        ReconstructedRollout {
            token_usage: None,
            completion_review: None,
            history,
            reference_context_item: Some(context_item.clone()),
            previous_turn_settings: Some(PreviousTurnSettings {
                collaboration_mode: context_item.collaboration_mode.clone(),
                model: context_item.model
            }),
            pending_continuation: None,
        }
    );
}

#[tokio::test]
async fn rollout_reconstruction_does_not_commit_bare_context() {
    let (session, turn_context) = make_session_and_context().await;
    let context_item = turn_context.to_turn_context_item();
    let rollout_items = vec![RolloutItem::TurnContext(context_item)];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed,
        ReconstructedRollout {
            token_usage: None,
            completion_review: None,
            history: Vec::new(),
            reference_context_item: None,
            previous_turn_settings: None,
            pending_continuation: None,
        }
    );
}

#[tokio::test]
async fn rollout_reconstruction_does_not_commit_contextual_user_message() {
    let (session, turn_context) = make_session_and_context().await;
    let context_item = turn_context.to_turn_context_item();
    let work_notes = crate::compact::preserved_work_notes_message("notes");
    let rollout_items = vec![
        RolloutItem::TurnContext(context_item),
        RolloutItem::ResponseItem(work_notes.clone()),
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed,
        ReconstructedRollout {
            token_usage: None,
            completion_review: None,
            history: vec![work_notes],
            reference_context_item: None,
            previous_turn_settings: None,
            pending_continuation: None,
        }
    );
}

#[tokio::test]
async fn rollout_reconstruction_review_output_does_not_commit_previous_settings() {
    let (session, turn_context) = make_session_and_context().await;
    let first_context = context_item_with_model(&turn_context, "first-model");
    let review_context = context_item_with_model(&turn_context, "review-model");
    let replacement_history = vec![user_message("summary")];
    let context_items = session.build_initial_context(&turn_context).await;
    let review_user = review_rollout_user_message("User initiated a review task.\nreview result");
    let review_assistant = ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: Some("review_rollout_assistant".to_string()),
        role: "assistant".to_string(),
        content: vec![ContentItem::OutputText {
            annotations: None,
            logprobs: None,
            text: "review result".to_string(),
        }],
        end_turn: None,
        phase: None,
    };
    let mut expected_history = replacement_history.clone();
    expected_history.extend(context_items.clone());
    expected_history.push(review_user.clone());
    expected_history.push(review_assistant.clone());
    let mut rollout_items = vec![
        RolloutItem::TurnContext(first_context.clone()),
        RolloutItem::ResponseItem(user_message("first")),
        RolloutItem::ResponseItem(assistant_message("first reply")),
        RolloutItem::Compacted(CompactedItem {
            checkpoint: None,
            message: "summary".to_string(),
            replacement_history: Some(replacement_history),
        }),
    ];
    rollout_items.extend(context_items.into_iter().map(RolloutItem::ResponseItem));
    rollout_items.extend([
        RolloutItem::TurnContext(review_context.clone()),
        RolloutItem::ResponseItem(review_user),
        RolloutItem::ResponseItem(review_assistant),
    ]);

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed,
        ReconstructedRollout {
            token_usage: None,
            completion_review: None,
            history: expected_history,
            reference_context_item: Some(review_context),
            previous_turn_settings: Some(PreviousTurnSettings {
                collaboration_mode: first_context.collaboration_mode.clone(),
                model: first_context.model,
            }),
            pending_continuation: None,
        }
    );
}

#[tokio::test]
async fn rollout_reconstruction_clears_reference_context_item_after_legacy_compaction() {
    let (session, turn_context) = make_session_and_context().await;
    let context_item = turn_context.to_turn_context_item();
    let rollout_items = vec![
        RolloutItem::TurnContext(context_item.clone()),
        RolloutItem::ResponseItem(user_message("hello")),
        RolloutItem::ResponseItem(assistant_message("hi")),
        RolloutItem::Compacted(CompactedItem {
            checkpoint: None,
            message: "summary".to_string(),
            replacement_history: None,
        }),
    ];
    let expected_history =
        compact::build_compacted_history(Vec::new(), &["hello".to_string()], "summary");

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed,
        ReconstructedRollout {
            token_usage: None,
            completion_review: None,
            history: expected_history,
            reference_context_item: None,
            previous_turn_settings: Some(PreviousTurnSettings {
                collaboration_mode: context_item.collaboration_mode.clone(),
                model: context_item.model,
            }),
            pending_continuation: None,
        }
    );
}

#[tokio::test]
async fn rollout_reconstruction_ignores_adjacent_context_after_legacy_compaction() {
    let (session, turn_context) = make_session_and_context().await;
    let first_context = context_item_with_model(&turn_context, "first-model");
    let legacy_context = context_item_with_model(&turn_context, "legacy-adjacent-model");
    let rollout_items = vec![
        RolloutItem::TurnContext(first_context.clone()),
        RolloutItem::ResponseItem(user_message("hello")),
        RolloutItem::ResponseItem(assistant_message("hi")),
        RolloutItem::Compacted(CompactedItem {
            checkpoint: None,
            message: "summary".to_string(),
            replacement_history: None,
        }),
        RolloutItem::TurnContext(legacy_context),
    ];
    let expected_history =
        compact::build_compacted_history(Vec::new(), &["hello".to_string()], "summary");

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed,
        ReconstructedRollout {
            token_usage: None,
            completion_review: None,
            history: expected_history,
            reference_context_item: None,
            previous_turn_settings: Some(PreviousTurnSettings {
                collaboration_mode: first_context.collaboration_mode.clone(),
                model: first_context.model,
            }),
            pending_continuation: None,
        }
    );
}

#[tokio::test]
async fn rollout_reconstruction_restores_reference_context_item_after_replacement_history() {
    let (session, turn_context) = make_session_and_context().await;
    let previous_context = context_item_with_model(&turn_context, "previous-model");
    let compacted_context = context_item_with_model(&turn_context, "compacted-model");
    let replacement_history = vec![user_message("summary")];
    let rollout_items = vec![
        RolloutItem::TurnContext(previous_context.clone()),
        RolloutItem::ResponseItem(user_message("hello")),
        RolloutItem::ResponseItem(assistant_message("hi")),
        RolloutItem::Compacted(CompactedItem {
            checkpoint: None,
            message: "summary".to_string(),
            replacement_history: Some(replacement_history.clone()),
        }),
        RolloutItem::TurnContext(compacted_context.clone()),
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed,
        ReconstructedRollout {
            token_usage: None,
            completion_review: None,
            history: replacement_history,
            reference_context_item: Some(compacted_context.clone()),
            previous_turn_settings: Some(PreviousTurnSettings {
                collaboration_mode: previous_context.collaboration_mode.clone(),
                model: previous_context.model.clone()
            }),
            pending_continuation: Some(PendingContinuation {
                source: TurnContinuationSource::Interrupted,
                continued_from_turn_id: None,
                model: Some(compacted_context.model),
                pause_reason: None,
                target: PendingContinuationTarget::Regular,
            }),
        }
    );
}

#[tokio::test]
async fn rollout_reconstruction_suppresses_standalone_compaction_continuation() {
    let (session, turn_context) = make_session_and_context().await;
    let context_item = turn_context.to_turn_context_item();
    let replacement_history = vec![user_message("summary")];
    let rollout_items = vec![
        RolloutItem::TurnContext(context_item.clone()),
        RolloutItem::ResponseItem(user_message("hello")),
        RolloutItem::ResponseItem(assistant_message("hi")),
        RolloutItem::Compacted(CompactedItem {
            checkpoint: None,
            message: "summary".to_string(),
            replacement_history: Some(replacement_history.clone()),
        }),
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed,
        ReconstructedRollout {
            token_usage: None,
            completion_review: None,
            history: replacement_history,
            reference_context_item: None,
            previous_turn_settings: Some(PreviousTurnSettings {
                collaboration_mode: context_item.collaboration_mode.clone(),
                model: context_item.model
            }),
            pending_continuation: None,
        }
    );
}

#[tokio::test]
async fn rollout_reconstruction_thread_rollback_recomputes_reference_context_item() {
    let (session, turn_context) = make_session_and_context().await;
    let first_context = turn_context.to_turn_context_item();
    let mut second_context = first_context.clone();
    second_context.model = "next-model".to_string();
    let surviving_history = vec![user_message("first"), assistant_message("first reply")];
    let rollout_items = vec![
        RolloutItem::TurnContext(first_context.clone()),
        RolloutItem::ResponseItem(surviving_history[0].clone()),
        RolloutItem::ResponseItem(surviving_history[1].clone()),
        RolloutItem::TurnContext(second_context),
        RolloutItem::ResponseItem(user_message("second")),
        RolloutItem::ResponseItem(assistant_message("second reply")),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(ThreadRolledBackEvent {
            num_turns: 1,
        })),
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed,
        ReconstructedRollout {
            token_usage: None,
            completion_review: None,
            history: surviving_history,
            reference_context_item: Some(first_context.clone()),
            previous_turn_settings: Some(PreviousTurnSettings {
                collaboration_mode: first_context.collaboration_mode.clone(),
                model: first_context.model
            }),
            pending_continuation: None,
        }
    );
}

#[tokio::test]
async fn rollout_reconstruction_thread_rollback_ignores_bare_context() {
    let (session, turn_context) = make_session_and_context().await;
    let first_context = context_item_with_model(&turn_context, "first-model");
    let bare_context = context_item_with_model(&turn_context, "bare-model");
    let rollout_items = vec![
        RolloutItem::TurnContext(first_context),
        RolloutItem::ResponseItem(user_message("first")),
        RolloutItem::ResponseItem(assistant_message("first reply")),
        RolloutItem::TurnContext(bare_context),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(ThreadRolledBackEvent {
            num_turns: 1,
        })),
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed,
        ReconstructedRollout {
            token_usage: None,
            completion_review: None,
            history: Vec::new(),
            reference_context_item: None,
            previous_turn_settings: None,
            pending_continuation: None,
        }
    );
}

#[tokio::test]
async fn rollout_reconstruction_thread_rollback_restores_compaction_epoch_metadata() {
    let (session, turn_context) = make_session_and_context().await;
    let first_context = context_item_with_model(&turn_context, "first-model");
    let second_context = context_item_with_model(&turn_context, "second-model");
    let replacement_history = vec![user_message("summary")];
    let post_compaction_context_items = session.build_initial_context(&turn_context).await;
    let mut rollout_items = vec![
        RolloutItem::TurnContext(first_context.clone()),
        RolloutItem::ResponseItem(user_message("first")),
        RolloutItem::ResponseItem(assistant_message("first reply")),
        RolloutItem::Compacted(CompactedItem {
            checkpoint: None,
            message: "summary".to_string(),
            replacement_history: Some(replacement_history.clone()),
        }),
    ];
    rollout_items.extend(
        post_compaction_context_items
            .into_iter()
            .map(RolloutItem::ResponseItem),
    );
    rollout_items.extend([
        RolloutItem::TurnContext(second_context),
        RolloutItem::ResponseItem(user_message("second")),
        RolloutItem::ResponseItem(assistant_message("second reply")),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(ThreadRolledBackEvent {
            num_turns: 1,
        })),
    ]);

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed,
        ReconstructedRollout {
            token_usage: None,
            completion_review: None,
            history: replacement_history,
            reference_context_item: None,
            previous_turn_settings: Some(PreviousTurnSettings {
                collaboration_mode: first_context.collaboration_mode.clone(),
                model: first_context.model
            }),
            pending_continuation: None,
        }
    );
}

#[tokio::test]
async fn rollout_reconstruction_thread_rollback_crossing_compaction_clears_metadata() {
    let (session, turn_context) = make_session_and_context().await;
    let first_context = context_item_with_model(&turn_context, "first-model");
    let second_context = context_item_with_model(&turn_context, "second-model");
    let replacement_history = vec![user_message("summary")];
    let post_compaction_context_items = session.build_initial_context(&turn_context).await;
    let mut rollout_items = vec![
        RolloutItem::TurnContext(first_context),
        RolloutItem::ResponseItem(user_message("first")),
        RolloutItem::ResponseItem(assistant_message("first reply")),
        RolloutItem::Compacted(CompactedItem {
            checkpoint: None,
            message: "summary".to_string(),
            replacement_history: Some(replacement_history),
        }),
    ];
    rollout_items.extend(
        post_compaction_context_items
            .into_iter()
            .map(RolloutItem::ResponseItem),
    );
    rollout_items.extend([
        RolloutItem::TurnContext(second_context),
        RolloutItem::ResponseItem(user_message("second")),
        RolloutItem::ResponseItem(assistant_message("second reply")),
        RolloutItem::EventMsg(EventMsg::ThreadRolledBack(ThreadRolledBackEvent {
            num_turns: 2,
        })),
    ]);

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        reconstructed,
        ReconstructedRollout {
            token_usage: None,
            completion_review: None,
            history: Vec::new(),
            reference_context_item: None,
            previous_turn_settings: None,
            pending_continuation: None,
        }
    );
}

#[tokio::test]
async fn record_initial_history_reconstructs_resumed_transcript() {
    let (session, turn_context) = make_session_and_context().await;
    let (rollout_items, expected) = sample_rollout(&session, &turn_context).await;

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            conversation_id: ThreadId::default(),
            history: rollout_items,
            rollout_path: PathBuf::from("/tmp/resume.jsonl"),
        }))
        .await;

    let history = session.state.lock().await.clone_history();
    assert_eq!(expected, history.raw_items());
}

pub(crate) async fn replay_rollout_history(history: Vec<RolloutItem>) -> ContextManager {
    let (session, _) = make_session_and_context().await;
    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            conversation_id: session.conversation_id,
            history,
            rollout_path: PathBuf::from("/tmp/replay-test.jsonl"),
        }))
        .await;
    session.clone_history().await
}

#[tokio::test]
async fn record_initial_history_restores_resumed_reference_context_item() {
    let (session, turn_context) = make_session_and_context().await;
    let context_item = turn_context.to_turn_context_item();
    let rollout_items = vec![
        RolloutItem::TurnContext(context_item.clone()),
        RolloutItem::ResponseItem(user_message("hello")),
        RolloutItem::ResponseItem(assistant_message("hi")),
    ];

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            conversation_id: ThreadId::default(),
            history: rollout_items,
            rollout_path: PathBuf::from("/tmp/resume.jsonl"),
        }))
        .await;

    assert_eq!(
        session.reference_context_item().await,
        Some(context_item.clone())
    );
    assert_eq!(
        session.previous_turn_settings().await,
        Some(PreviousTurnSettings {
            collaboration_mode: context_item.collaboration_mode.clone(),
            model: context_item.model
        })
    );
}

#[tokio::test]
async fn rollout_reconstruction_uses_incomplete_history_without_pause_event() {
    let (session, turn_context) = make_session_and_context().await;
    let original_user = user_message("original request");
    let rollout_items = vec![RolloutItem::ResponseItem(original_user.clone())];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(
        Some(PendingContinuation {
            source: TurnContinuationSource::Interrupted,
            continued_from_turn_id: None,
            model: None,
            pause_reason: None,
            target: PendingContinuationTarget::Regular,
        }),
        reconstructed.pending_continuation
    );
    assert_eq!(vec![original_user], reconstructed.history);
}

#[tokio::test]
async fn rollout_reconstruction_ignores_custom_pause_event() {
    let (session, turn_context) = make_session_and_context().await;
    let original_user = user_message("original request");
    let later_user = user_message("new request");
    let later_assistant = assistant_message("new response");
    let rollout_items = vec![
        RolloutItem::ResponseItem(original_user.clone()),
        RolloutItem::EventMsg(EventMsg::TurnPaused(crate::protocol::TurnPausedEvent {
            turn_id: "turn-1".to_string(),
            reason: crate::protocol::TurnPauseReason::UserRequested,
        })),
        RolloutItem::ResponseItem(later_user.clone()),
        RolloutItem::ResponseItem(later_assistant.clone()),
    ];

    let reconstructed = session
        .reconstruct_history_from_rollout(&turn_context, &rollout_items)
        .await;

    assert_eq!(None, reconstructed.pending_continuation);
    assert_eq!(
        vec![original_user, later_user, later_assistant],
        reconstructed.history
    );
}

#[test]
fn history_needs_continuation_after_tool_output_without_final_message() {
    let history = vec![
        user_message("run a tool"),
        assistant_message("I will check."),
        ResponseItem::FunctionCallOutput {
            call_id: "call-1".to_string(),
            output: codex_protocol::models::FunctionCallOutputPayload::from_text(
                "tool result".to_string(),
            ),
        },
    ];

    assert!(history_needs_continuation(&history));
}

#[test]
fn history_needs_continuation_ignores_preserved_work_notes() {
    let history = vec![
        user_message("complete request"),
        assistant_message("done"),
        crate::compact::preserved_work_notes_message("notes"),
    ];

    assert!(!history_needs_continuation(&history));
}

#[test]
fn preserved_work_notes_are_not_user_turn_boundaries() {
    let work_notes = crate::compact::preserved_work_notes_message("notes");

    assert!(!turn::is_user_turn_boundary_response_item(&work_notes));
}

#[test]
fn review_rollout_user_messages_are_detected() {
    let review_user = review_rollout_user_message("review result");

    assert!(turn::is_user_turn_boundary_response_item(&review_user));
    assert!(turn::is_review_rollout_user_message(&review_user));
}

#[test]
fn trims_dangling_tool_call_before_continuation() {
    let mut history = vec![
        user_message("run a tool"),
        assistant_message("I will check."),
        ResponseItem::FunctionCall {
            encrypted_content: None,
            status: None,
            id: None,
            name: "shell".to_string(),
            arguments: "{}".to_string(),
            call_id: "call-1".to_string(),
        },
    ];

    assert!(trim_incomplete_continuation_tail(&mut history));
    assert_eq!(
        history,
        vec![
            user_message("run a tool"),
            assistant_message("I will check.")
        ]
    );
}

#[tokio::test]
async fn resumed_history_seeds_initial_context_on_first_turn_only() {
    let (session, turn_context) = make_session_and_context().await;
    let (session, turn_context) = (Arc::new(session), Arc::new(turn_context));
    let (rollout_items, mut expected) = sample_rollout(&session, &turn_context).await;

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            conversation_id: ThreadId::default(),
            history: rollout_items,
            rollout_path: PathBuf::from("/tmp/resume.jsonl"),
        }))
        .await;

    let history_before_seed = session.state.lock().await.clone_history();
    assert_eq!(expected, history_before_seed.raw_items());

    session
        .seed_initial_context_if_needed(&turn_context)
        .await
        .unwrap();
    expected.extend(session.build_initial_context(&turn_context).await);
    let history_after_seed = session.clone_history().await;
    assert_eq!(expected, history_after_seed.raw_items());

    session
        .seed_initial_context_if_needed(&turn_context)
        .await
        .unwrap();
    let history_after_second_seed = session.clone_history().await;
    assert_eq!(expected, history_after_second_seed.raw_items());
}

#[tokio::test]
async fn record_initial_history_seeds_token_info_from_rollout() {
    let (session, turn_context, events) = make_session_and_context_with_rx().await;
    let (mut rollout_items, _expected) = sample_rollout(&session, &turn_context).await;

    let info1 = TokenUsageInfo {
        total_token_usage: TokenUsage {
            input_tokens: 10,
            cached_input_tokens: 0,
            output_tokens: 20,
            reasoning_output_tokens: 0,
            total_tokens: 30,
        },
        last_token_usage: TokenUsage {
            input_tokens: 3,
            cached_input_tokens: 0,
            output_tokens: 4,
            reasoning_output_tokens: 0,
            total_tokens: 7,
        },
        model_context_window: Some(1_000),
    };
    let info2 = TokenUsageInfo {
        total_token_usage: TokenUsage {
            input_tokens: 100,
            cached_input_tokens: 50,
            output_tokens: 200,
            reasoning_output_tokens: 25,
            total_tokens: 375,
        },
        last_token_usage: TokenUsage {
            input_tokens: 10,
            cached_input_tokens: 0,
            output_tokens: 20,
            reasoning_output_tokens: 5,
            total_tokens: 35,
        },
        model_context_window: Some(2_000),
    };

    rollout_items.push(RolloutItem::EventMsg(EventMsg::TokenCount(
        TokenCountEvent {
            info: Some(info1),
            rate_limits: None,
        },
    )));
    rollout_items.push(RolloutItem::EventMsg(EventMsg::TokenCount(
        TokenCountEvent {
            info: None,
            rate_limits: None,
        },
    )));
    rollout_items.push(RolloutItem::EventMsg(EventMsg::TokenCount(
        TokenCountEvent {
            info: Some(info2.clone()),
            rate_limits: None,
        },
    )));
    rollout_items.push(RolloutItem::EventMsg(EventMsg::TokenCount(
        TokenCountEvent {
            info: None,
            rate_limits: None,
        },
    )));

    session
        .record_initial_history(InitialHistory::Resumed(ResumedHistory {
            conversation_id: ThreadId::default(),
            history: rollout_items,
            rollout_path: PathBuf::from("/tmp/resume.jsonl"),
        }))
        .await;

    let actual = session.state.lock().await.token_info();
    assert_eq!(actual.as_ref(), Some(&info2));
    for expected in [Some(info2.total_token_usage), None] {
        session
            .send_event(
                &turn_context,
                EventMsg::TurnStarted(TurnStartedEvent {
                    model_context_window: None,
                    collaboration_mode_kind: Default::default(),
                    restored_token_usage: None,
                }),
            )
            .await;
        let start = std::iter::from_fn(|| events.try_recv().ok())
            .find_map(|e| match e.msg {
                EventMsg::TurnStarted(start) => Some(start),
                _ => None,
            })
            .unwrap();
        assert_eq!(start.restored_token_usage, expected);
        assert!(
            serde_json::to_value(start)
                .unwrap()
                .get("restored_token_usage")
                .is_none()
        );
    }
}

#[tokio::test]
async fn recompute_token_usage_uses_session_base_instructions() {
    let (session, turn_context) = make_session_and_context().await;

    let override_instructions = "SESSION_OVERRIDE_INSTRUCTIONS_ONLY".repeat(120);
    {
        let mut state = session.state.lock().await;
        state.session_configuration.base_instructions = override_instructions.clone();
    }

    let item = user_message("hello");
    session
        .record_into_history(std::slice::from_ref(&item), &turn_context)
        .await;

    let history = session.clone_history().await;
    let session_base_instructions = BaseInstructions {
        text: override_instructions,
    };
    let expected_tokens = history
        .estimate_token_count_with_base_instructions(&session_base_instructions)
        .expect("estimate with session base instructions");
    let model_estimated_tokens = history
        .estimate_token_count(&turn_context)
        .expect("estimate with model instructions");
    assert_ne!(expected_tokens, model_estimated_tokens);

    session.recompute_token_usage(&turn_context).await;

    let actual_tokens = session
        .state
        .lock()
        .await
        .token_info()
        .expect("token info")
        .last_token_usage
        .total_tokens;
    assert_eq!(actual_tokens, expected_tokens.max(0));
}

#[tokio::test]
async fn record_context_updates_and_set_reference_context_item_injects_full_context_when_baseline_missing()
 {
    let (session, turn_context) = make_session_and_context().await;

    session
        .record_context_updates_and_set_reference_context_item(&turn_context)
        .await;

    let expected_history = session.build_initial_context(&turn_context).await;
    let history = session.clone_history().await;
    assert_eq!(expected_history, history.raw_items());
    assert_eq!(
        session.reference_context_item().await,
        Some(turn_context.to_turn_context_item())
    );
    assert_eq!(session.previous_turn_settings().await, None);
}

#[tokio::test]
async fn record_user_prompt_commits_previous_turn_settings() {
    let (session, turn_context) = make_session_and_context().await;
    session
        .record_context_updates_and_set_reference_context_item(&turn_context)
        .await;

    session
        .record_user_prompt_and_emit_turn_item(
            &turn_context,
            &steer_text_input("hello"),
            user_message("hello"),
            None,
        )
        .await;

    assert_eq!(
        session.previous_turn_settings().await,
        Some(PreviousTurnSettings {
            collaboration_mode: Some(turn_context.collaboration_mode.clone()),
            model: turn_context.model_info.slug.clone()
        })
    );
}

#[tokio::test]
async fn record_context_updates_and_set_reference_context_item_persists_baseline_without_diff_items()
 {
    let (session, turn_context) = make_session_and_context().await;
    session
        .record_context_updates_and_set_reference_context_item(&turn_context)
        .await;
    let history_after_first = session.clone_history().await;

    session
        .record_context_updates_and_set_reference_context_item(&turn_context)
        .await;

    let history_after_second = session.clone_history().await;
    assert_eq!(
        history_after_first.raw_items(),
        history_after_second.raw_items()
    );
    assert_eq!(
        session.reference_context_item().await,
        Some(turn_context.to_turn_context_item())
    );
}

#[tokio::test]
async fn record_context_updates_keeps_model_switch_when_legacy_baseline_needs_full_context() {
    let (session, turn_context) = make_session_and_context().await;
    let mut previous = turn_context.to_turn_context_item();
    previous.model = "previous-model".to_string();
    previous.collaboration_mode = None;

    {
        let mut state = session.state.lock().await;
        state
            .history
            .set_reference_context_item(Some(previous.clone()));
        state.previous_turn_settings = Some(PreviousTurnSettings {
            collaboration_mode: previous.collaboration_mode.clone(),
            model: previous.model.clone(),
        });
        state.initial_context_seeded = true;
    }

    session
        .record_context_updates_and_set_reference_context_item(&turn_context)
        .await;

    let history = session.clone_history().await;
    let developer_texts = developer_texts(history.raw_items());
    let model_switch_count = developer_texts
        .iter()
        .filter(|text| text.contains("<model_switch>"))
        .count();
    assert_eq!(model_switch_count, 1);
    assert!(developer_texts[0].starts_with("<model_switch>"));
    assert!(
        developer_texts
            .iter()
            .any(|text| text.starts_with("<permissions instructions>")),
        "expected full context permissions message, got {developer_texts:?}"
    );
}

#[tokio::test]
async fn build_settings_update_items_emits_model_switch_before_other_developer_diffs() {
    use crate::protocol::AskForApproval;

    let (session, turn_context) = make_session_and_context().await;
    let mut previous = turn_context.to_turn_context_item();
    previous.model = "gpt-5.4-mini".to_string();
    previous.approval_policy = match turn_context.approval_policy {
        AskForApproval::Never => AskForApproval::OnRequest,
        AskForApproval::UnlessTrusted | AskForApproval::OnFailure | AskForApproval::OnRequest => {
            AskForApproval::Never
        }
    };
    let previous_settings = PreviousTurnSettings {
        collaboration_mode: previous.collaboration_mode.clone(),
        model: previous.model.clone(),
    };

    let update_items = session.build_settings_update_items(
        &previous,
        Some(&previous_settings),
        &turn_context,
        &[],
    );
    let developer_texts = developer_texts(&update_items);

    assert!(
        developer_texts.len() >= 2,
        "expected model-switch and permissions developer updates"
    );
    assert!(developer_texts[0].starts_with("<model_switch>"));
    assert!(developer_texts[1].starts_with("<permissions instructions>"));
}

#[tokio::test]
async fn record_initial_history_reconstructs_forked_transcript() {
    let (session, turn_context) = make_session_and_context().await;
    let (rollout_items, expected) = sample_rollout(&session, &turn_context).await;

    session
        .record_initial_history(InitialHistory::Forked(rollout_items))
        .await;

    let history = session.state.lock().await.clone_history();
    assert_eq!(expected, history.raw_items());
}

#[tokio::test]
async fn replace_compacted_history_sets_reference_context_item() {
    let (session, turn_context) = make_session_and_context().await;
    let reference_context_item = turn_context.to_turn_context_item();
    let previous_turn_settings = PreviousTurnSettings {
        collaboration_mode: None,
        model: "previous-model".to_string(),
    };
    session
        .set_previous_turn_settings(Some(previous_turn_settings.clone()))
        .await;
    let replacement_history = vec![user_message("summary")];
    session
        .replace_compacted_history(
            &turn_context,
            replacement_history.clone(),
            Some(reference_context_item.clone()),
            "summary".into(),
        )
        .await;

    let history = session.clone_history().await;
    assert_eq!(replacement_history.as_slice(), history.raw_items());
    assert_eq!(
        session.reference_context_item().await,
        Some(reference_context_item.clone())
    );
    assert_eq!(
        session.previous_turn_settings().await,
        Some(previous_turn_settings)
    );
}

#[tokio::test]
async fn replace_compacted_history_clears_reference_context_item() {
    let (session, turn_context) = make_session_and_context().await;
    let previous_turn_settings = PreviousTurnSettings {
        collaboration_mode: Some(turn_context.collaboration_mode.clone()),
        model: turn_context.model_info.slug.clone(),
    };
    session
        .set_previous_turn_settings(Some(previous_turn_settings.clone()))
        .await;
    session
        .record_context_updates_and_set_reference_context_item(&turn_context)
        .await;
    let replacement_history = vec![user_message("summary")];
    session
        .replace_compacted_history(&turn_context, replacement_history, None, "summary".into())
        .await;

    assert_eq!(session.reference_context_item().await, None);
    assert_eq!(
        session.previous_turn_settings().await,
        Some(previous_turn_settings)
    );
}

#[tokio::test]
async fn thread_rollback_drops_last_turn_from_history() {
    let (sess, tc, rx) = make_session_and_context_with_rx().await;

    let initial_context = sess.build_initial_context(tc.as_ref()).await;
    sess.record_into_history(&initial_context, tc.as_ref())
        .await;

    let turn_1 = vec![
        ResponseItem::Message {
            encrypted_content: None,
            status: None,
            id: None,
            role: "user".to_string(),
            content: vec![ContentItem::InputText {
                text: "turn 1 user".to_string(),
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
                text: "turn 1 assistant".to_string(),
            }],
            end_turn: None,
            phase: None,
        },
    ];
    sess.record_into_history(&turn_1, tc.as_ref()).await;

    let turn_2 = vec![
        ResponseItem::Message {
            encrypted_content: None,
            status: None,
            id: None,
            role: "user".to_string(),
            content: vec![ContentItem::InputText {
                text: "turn 2 user".to_string(),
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
                text: "turn 2 assistant".to_string(),
            }],
            end_turn: None,
            phase: None,
        },
    ];
    sess.record_into_history(&turn_2, tc.as_ref()).await;

    handlers::thread_rollback(&sess, "sub-1".to_string(), 1).await;

    let rollback_event = wait_for_thread_rolled_back(&rx).await;
    assert_eq!(rollback_event.num_turns, 1);

    let mut expected = Vec::new();
    expected.extend(initial_context);
    expected.extend(turn_1);

    let history = sess.clone_history().await;
    assert_eq!(expected, history.raw_items());
}

#[tokio::test]
async fn thread_rollback_clears_reference_context_item_when_rollback_crosses_baseline() {
    let (sess, tc, rx) = make_session_and_context_with_rx().await;
    let context_item = tc.to_turn_context_item();

    {
        let mut state = sess.state.lock().await;
        state
            .history
            .set_reference_context_item(Some(context_item.clone()));
        state.previous_turn_settings = Some(PreviousTurnSettings {
            collaboration_mode: context_item.collaboration_mode.clone(),
            model: context_item.model,
        });
        state.initial_context_seeded = true;
    }

    let turn = vec![
        user_message("turn user"),
        assistant_message("turn assistant"),
    ];
    sess.record_into_history(&turn, tc.as_ref()).await;

    handlers::thread_rollback(&sess, "sub-1".to_string(), 1).await;

    let rollback_event = wait_for_thread_rolled_back(&rx).await;
    assert_eq!(rollback_event.num_turns, 1);
    assert_eq!(sess.reference_context_item().await, None);
    assert_eq!(sess.previous_turn_settings().await, None);
}

#[tokio::test]
async fn thread_rollback_clears_history_when_num_turns_exceeds_existing_turns() {
    let (sess, tc, rx) = make_session_and_context_with_rx().await;

    let initial_context = sess.build_initial_context(tc.as_ref()).await;
    sess.record_into_history(&initial_context, tc.as_ref())
        .await;

    let turn_1 = vec![ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "user".to_string(),
        content: vec![ContentItem::InputText {
            text: "turn 1 user".to_string(),
        }],
        end_turn: None,
        phase: None,
    }];
    sess.record_into_history(&turn_1, tc.as_ref()).await;

    handlers::thread_rollback(&sess, "sub-1".to_string(), 99).await;

    let rollback_event = wait_for_thread_rolled_back(&rx).await;
    assert_eq!(rollback_event.num_turns, 99);

    let history = sess.clone_history().await;
    assert_eq!(initial_context, history.raw_items());
}

#[tokio::test]
async fn thread_rollback_fails_when_turn_in_progress() {
    let (sess, tc, rx) = make_session_and_context_with_rx().await;

    let initial_context = sess.build_initial_context(tc.as_ref()).await;
    sess.record_into_history(&initial_context, tc.as_ref())
        .await;

    *sess.active_turn.lock().await = Some(crate::state::ActiveTurn::default());
    handlers::thread_rollback(&sess, "sub-1".to_string(), 1).await;

    let error_event = wait_for_thread_rollback_failed(&rx).await;
    assert_eq!(
        error_event.codex_error_info,
        Some(CodexErrorInfo::ThreadRollbackFailed)
    );

    let history = sess.clone_history().await;
    assert_eq!(initial_context, history.raw_items());
}

#[tokio::test]
async fn thread_rollback_fails_when_num_turns_is_zero() {
    let (sess, tc, rx) = make_session_and_context_with_rx().await;

    let initial_context = sess.build_initial_context(tc.as_ref()).await;
    sess.record_into_history(&initial_context, tc.as_ref())
        .await;

    handlers::thread_rollback(&sess, "sub-1".to_string(), 0).await;

    let error_event = wait_for_thread_rollback_failed(&rx).await;
    assert_eq!(error_event.message, "num_turns must be >= 1");
    assert_eq!(
        error_event.codex_error_info,
        Some(CodexErrorInfo::ThreadRollbackFailed)
    );

    let history = sess.clone_history().await;
    assert_eq!(initial_context, history.raw_items());
}

#[tokio::test]
async fn set_rate_limits_retains_previous_credits() {
    let codex_home = tempfile::tempdir().expect("create temp dir");
    let config = build_test_config(codex_home.path()).await;
    let config = Arc::new(config);
    let model = ModelsManager::get_model_offline(config.model.as_deref());
    let model_info = ModelsManager::construct_model_info_offline(model.as_str(), &config);
    let reasoning_effort = config.model_reasoning_effort;
    let collaboration_mode = CollaborationMode {
        mode: ModeKind::Default,
        settings: Settings {
            model,
            reasoning_effort,
            developer_instructions: None,
        },
    };
    let session_configuration = SessionConfiguration {
        provider_id: config.model_provider_id.clone(),
        provider: config.model_provider.clone(),
        collaboration_mode,
        model_reasoning_summary: config.model_reasoning_summary,
        service_tier: config.service_tier.clone(),
        developer_instructions: config.developer_instructions.clone(),
        user_instructions: config.user_instructions.clone(),
        personality: config.personality,
        uses_catalog_base_instructions: config.base_instructions.is_none(),
        base_instructions: config
            .base_instructions
            .clone()
            .unwrap_or_else(|| model_info.get_model_instructions(config.personality)),
        compact_prompt: config.compact_prompt.clone(),
        approval_policy: config.approval_policy.clone(),
        sandbox_policy: config.sandbox_policy.clone(),
        sandbox_policy_with_temp: None,
        read_only_temp_roots: None,
        windows_sandbox_level: WindowsSandboxLevel::from_config(&config),
        cwd: config.cwd.clone(),
        codex_home: config.codex_home.clone(),
        thread_name: None,
        original_config_do_not_use: Arc::clone(&config),
        session_source: SessionSource::Exec,
        dynamic_tools: Vec::new(),
    };

    let mut state = SessionState::new(session_configuration);
    let initial = RateLimitSnapshot {
        primary: Some(RateLimitWindow {
            used_percent: 10.0,
            window_minutes: Some(15),
            resets_at: Some(1_700),
        }),
        secondary: None,
        credits: Some(CreditsSnapshot {
            has_credits: true,
            unlimited: false,
            balance: Some("10.00".to_string()),
        }),
        plan_type: Some(codex_protocol::account::PlanType::Plus),
    };
    state.set_rate_limits(initial.clone());

    let update = RateLimitSnapshot {
        primary: Some(RateLimitWindow {
            used_percent: 40.0,
            window_minutes: Some(30),
            resets_at: Some(1_800),
        }),
        secondary: Some(RateLimitWindow {
            used_percent: 5.0,
            window_minutes: Some(60),
            resets_at: Some(1_900),
        }),
        credits: None,
        plan_type: None,
    };
    state.set_rate_limits(update.clone());

    assert_eq!(
        state.latest_rate_limits,
        Some(RateLimitSnapshot {
            primary: update.primary.clone(),
            secondary: update.secondary,
            credits: initial.credits,
            plan_type: initial.plan_type,
        })
    );
}

#[tokio::test]
async fn set_rate_limits_updates_plan_type_when_present() {
    let codex_home = tempfile::tempdir().expect("create temp dir");
    let config = build_test_config(codex_home.path()).await;
    let config = Arc::new(config);
    let model = ModelsManager::get_model_offline(config.model.as_deref());
    let model_info = ModelsManager::construct_model_info_offline(model.as_str(), &config);
    let reasoning_effort = config.model_reasoning_effort;
    let collaboration_mode = CollaborationMode {
        mode: ModeKind::Default,
        settings: Settings {
            model,
            reasoning_effort,
            developer_instructions: None,
        },
    };
    let session_configuration = SessionConfiguration {
        provider_id: config.model_provider_id.clone(),
        provider: config.model_provider.clone(),
        collaboration_mode,
        model_reasoning_summary: config.model_reasoning_summary,
        service_tier: config.service_tier.clone(),
        developer_instructions: config.developer_instructions.clone(),
        user_instructions: config.user_instructions.clone(),
        personality: config.personality,
        uses_catalog_base_instructions: config.base_instructions.is_none(),
        base_instructions: config
            .base_instructions
            .clone()
            .unwrap_or_else(|| model_info.get_model_instructions(config.personality)),
        compact_prompt: config.compact_prompt.clone(),
        approval_policy: config.approval_policy.clone(),
        sandbox_policy: config.sandbox_policy.clone(),
        sandbox_policy_with_temp: None,
        read_only_temp_roots: None,
        windows_sandbox_level: WindowsSandboxLevel::from_config(&config),
        cwd: config.cwd.clone(),
        codex_home: config.codex_home.clone(),
        thread_name: None,
        original_config_do_not_use: Arc::clone(&config),
        session_source: SessionSource::Exec,
        dynamic_tools: Vec::new(),
    };

    let mut state = SessionState::new(session_configuration);
    let initial = RateLimitSnapshot {
        primary: Some(RateLimitWindow {
            used_percent: 15.0,
            window_minutes: Some(20),
            resets_at: Some(1_600),
        }),
        secondary: Some(RateLimitWindow {
            used_percent: 5.0,
            window_minutes: Some(45),
            resets_at: Some(1_650),
        }),
        credits: Some(CreditsSnapshot {
            has_credits: true,
            unlimited: false,
            balance: Some("15.00".to_string()),
        }),
        plan_type: Some(codex_protocol::account::PlanType::Plus),
    };
    state.set_rate_limits(initial.clone());

    let update = RateLimitSnapshot {
        primary: Some(RateLimitWindow {
            used_percent: 35.0,
            window_minutes: Some(25),
            resets_at: Some(1_700),
        }),
        secondary: None,
        credits: None,
        plan_type: Some(codex_protocol::account::PlanType::Pro),
    };
    state.set_rate_limits(update.clone());

    assert_eq!(
        state.latest_rate_limits,
        Some(RateLimitSnapshot {
            primary: update.primary,
            secondary: update.secondary,
            credits: initial.credits,
            plan_type: update.plan_type,
        })
    );
}

#[test]
fn prefers_structured_content_when_present() {
    let ctr = McpCallToolResult {
        // Content present but should be ignored because structured_content is set.
        content: vec![text_block("ignored")],
        is_error: None,
        structured_content: Some(json!({
            "ok": true,
            "value": 42
        })),
        meta: None,
    };

    let got = FunctionCallOutputPayload::from(&ctr);
    let expected = FunctionCallOutputPayload {
        body: FunctionCallOutputBody::Text(
            serde_json::to_string(&json!({
                "ok": true,
                "value": 42
            }))
            .unwrap(),
        ),
        success: Some(true),
    };

    assert_eq!(expected, got);
}

#[tokio::test]
async fn includes_timed_out_message() {
    let exec = ExecToolCallOutput {
        exit_code: 0,
        stdout: StreamOutput::new(String::new()),
        stderr: StreamOutput::new(String::new()),
        aggregated_output: StreamOutput::new("Command output".to_string()),
        duration: StdDuration::from_secs(1),
        timed_out: true,
    };
    let (_, turn_context) = make_session_and_context().await;

    let out = format_exec_output_str(&exec, turn_context.truncation_policy);

    assert_eq!(
        out,
        "command timed out after 1000 milliseconds\nCommand output"
    );
}

#[test]
fn falls_back_to_content_when_structured_is_null() {
    let ctr = McpCallToolResult {
        content: vec![text_block("hello"), text_block("world")],
        is_error: None,
        structured_content: Some(serde_json::Value::Null),
        meta: None,
    };

    let got = FunctionCallOutputPayload::from(&ctr);
    let expected = FunctionCallOutputPayload {
        body: FunctionCallOutputBody::Text(
            serde_json::to_string(&vec![text_block("hello"), text_block("world")]).unwrap(),
        ),
        success: Some(true),
    };

    assert_eq!(expected, got);
}

#[test]
fn success_flag_reflects_is_error_true() {
    let ctr = McpCallToolResult {
        content: vec![text_block("unused")],
        is_error: Some(true),
        structured_content: Some(json!({ "message": "bad" })),
        meta: None,
    };

    let got = FunctionCallOutputPayload::from(&ctr);
    let expected = FunctionCallOutputPayload {
        body: FunctionCallOutputBody::Text(
            serde_json::to_string(&json!({ "message": "bad" })).unwrap(),
        ),
        success: Some(false),
    };

    assert_eq!(expected, got);
}

#[test]
fn success_flag_true_with_no_error_and_content_used() {
    let ctr = McpCallToolResult {
        content: vec![text_block("alpha")],
        is_error: Some(false),
        structured_content: None,
        meta: None,
    };

    let got = FunctionCallOutputPayload::from(&ctr);
    let expected = FunctionCallOutputPayload {
        body: FunctionCallOutputBody::Text(
            serde_json::to_string(&vec![text_block("alpha")]).unwrap(),
        ),
        success: Some(true),
    };

    assert_eq!(expected, got);
}

async fn wait_for_thread_rolled_back(
    rx: &async_channel::Receiver<Event>,
) -> crate::protocol::ThreadRolledBackEvent {
    let deadline = StdDuration::from_secs(2);
    let start = std::time::Instant::now();
    loop {
        let remaining = deadline.saturating_sub(start.elapsed());
        let evt = tokio::time::timeout(remaining, rx.recv())
            .await
            .expect("timeout waiting for event")
            .expect("event");
        match evt.msg {
            EventMsg::ThreadRolledBack(payload) => return payload,
            _ => continue,
        }
    }
}

async fn wait_for_thread_rollback_failed(rx: &async_channel::Receiver<Event>) -> ErrorEvent {
    let deadline = StdDuration::from_secs(2);
    let start = std::time::Instant::now();
    loop {
        let remaining = deadline.saturating_sub(start.elapsed());
        let evt = tokio::time::timeout(remaining, rx.recv())
            .await
            .expect("timeout waiting for event")
            .expect("event");
        match evt.msg {
            EventMsg::Error(payload)
                if payload.codex_error_info == Some(CodexErrorInfo::ThreadRollbackFailed) =>
            {
                return payload;
            }
            _ => continue,
        }
    }
}

fn text_block(s: &str) -> serde_json::Value {
    json!({
        "type": "text",
        "text": s,
    })
}

async fn build_test_config(codex_home: &Path) -> Config {
    let mut config = ConfigBuilder::default()
        .codex_home(codex_home.to_path_buf())
        .build()
        .await
        .expect("load default test config");
    config.responses_transport = crate::config::types::ResponsesTransport::Http;
    config
}

fn otel_manager(
    conversation_id: ThreadId,
    config: &Config,
    model_info: &ModelInfo,
    session_source: SessionSource,
) -> OtelManager {
    OtelManager::new(
        conversation_id,
        ModelsManager::get_model_offline(config.model.as_deref()).as_str(),
        model_info.slug.as_str(),
        None,
        Some("test@test.com".to_string()),
        Some(TelemetryAuthMode::Chatgpt),
        false,
        "test".to_string(),
        session_source,
    )
}

pub(crate) async fn make_session_and_context() -> (Session, TurnContext) {
    let (tx_event, _rx_event) = async_channel::unbounded();
    let codex_home = tempfile::tempdir().expect("create temp dir");
    let config = build_test_config(codex_home.path()).await;
    let config = Arc::new(config);
    let conversation_id = ThreadId::default();
    let auth_manager = AuthManager::from_auth_for_testing(CodexAuth::from_api_key("Test API Key"));
    let models_manager = Arc::new(ModelsManager::new(
        config.codex_home.clone(),
        auth_manager.clone(),
    ));
    let agent_control = AgentControl::default();
    let exec_policy = ExecPolicyManager::default();
    let (agent_status_tx, _agent_status_rx) = watch::channel(AgentStatus::PendingInit);
    let (tx_sub, _rx_sub) = async_channel::bounded(SUBMISSION_CHANNEL_CAPACITY);
    let model = ModelsManager::get_model_offline(config.model.as_deref());
    let model_info = models_manager
        .get_model_info(model.as_str(), config.as_ref())
        .await;
    let reasoning_effort = config.model_reasoning_effort;
    let collaboration_mode = CollaborationMode {
        mode: ModeKind::Default,
        settings: Settings {
            model,
            reasoning_effort,
            developer_instructions: None,
        },
    };
    let session_configuration = SessionConfiguration {
        provider_id: config.model_provider_id.clone(),
        provider: config.model_provider.clone(),
        collaboration_mode,
        model_reasoning_summary: config.model_reasoning_summary,
        service_tier: config.service_tier.clone(),
        developer_instructions: config.developer_instructions.clone(),
        user_instructions: config.user_instructions.clone(),
        personality: config.personality,
        uses_catalog_base_instructions: config.base_instructions.is_none(),
        base_instructions: config
            .base_instructions
            .clone()
            .unwrap_or_else(|| model_info.get_model_instructions(config.personality)),
        compact_prompt: config.compact_prompt.clone(),
        approval_policy: config.approval_policy.clone(),
        sandbox_policy: config.sandbox_policy.clone(),
        sandbox_policy_with_temp: None,
        read_only_temp_roots: None,
        windows_sandbox_level: WindowsSandboxLevel::from_config(&config),
        cwd: config.cwd.clone(),
        codex_home: config.codex_home.clone(),
        thread_name: None,
        original_config_do_not_use: Arc::clone(&config),
        session_source: SessionSource::Exec,
        dynamic_tools: Vec::new(),
    };
    let per_turn_config = Session::build_per_turn_config(&session_configuration);
    let model_info = models_manager
        .get_model_info(
            session_configuration.collaboration_mode.model(),
            &per_turn_config,
        )
        .await;
    let otel_manager = otel_manager(
        conversation_id,
        config.as_ref(),
        &model_info,
        session_configuration.session_source.clone(),
    );

    let mut state = SessionState::new(session_configuration.clone());
    mark_state_initial_context_seeded(&mut state);
    let skills_manager = Arc::new(SkillsManager::new(config.codex_home.clone()));

    let file_watcher = Arc::new(FileWatcher::noop());
    let services = SessionServices {
        mcp_connection_manager: RwLock::default(),
        mcp_startup_cancellation_token: Mutex::new(CancellationToken::new()),
        unified_exec_manager: UnifiedExecProcessManager::default(),
        output_store: Default::default(),
        analytics_events_client: AnalyticsEventsClient::new(
            Arc::clone(&config),
            Arc::clone(&auth_manager),
        ),
        hooks: Hooks::new(&config),
        rollout: Mutex::new(None),
        user_shell: Arc::new(default_user_shell()),
        show_raw_agent_reasoning: config.show_raw_agent_reasoning,
        exec_policy,
        auth_manager: auth_manager.clone(),
        otel_manager: otel_manager.clone(),
        models_manager: Arc::clone(&models_manager),
        tool_approvals: Mutex::new(ApprovalStore::default()),
        skills_manager,
        file_watcher,
        agent_control,
        state_db: None,
        model_client: ModelClient::new(
            Some(auth_manager.clone()),
            conversation_id,
            session_configuration.provider.clone(),
            session_configuration.session_source.clone(),
            config.model_verbosity,
            config.responses_transport,
            config.features.enabled(Feature::EnableRequestCompression),
            config.features.enabled(Feature::RuntimeMetrics),
            Session::build_model_client_beta_features_header(config.as_ref()),
            /*output_token_replay_enabled*/ false,
        ),
    };

    let turn_context = Session::make_turn_context(
        Some(Arc::clone(&auth_manager)),
        &otel_manager,
        session_configuration.provider.clone(),
        &session_configuration,
        per_turn_config,
        model_info,
        None,
        "turn_id".to_string(),
    );

    let session = Session {
        conversation_id,
        tx_sub,
        tx_event,
        agent_status: agent_status_tx,
        state: Mutex::new(state),
        features: config.features.clone(),
        pending_mcp_server_refresh_config: Mutex::new(None),
        refreshed_mcp_constraints: Default::default(),
        active_turn: Mutex::new(None),
        compaction_installation: Arc::new(Mutex::new(())),
        completion_review_installation: Arc::new(Mutex::new(())),
        task_lifecycle: Mutex::new(()),
        services,
        next_internal_sub_id: AtomicU64::new(0),
        title_publication: Mutex::new(()),
        automatic_title_cancel: CancellationToken::new(),
    };

    (session, turn_context)
}

// Like make_session_and_context, but returns Arc<Session> and the event receiver
// so tests can assert on emitted events.
pub(crate) async fn make_session_and_context_with_rx() -> (
    Arc<Session>,
    Arc<TurnContext>,
    async_channel::Receiver<Event>,
) {
    let (tx_event, rx_event) = async_channel::unbounded();
    let codex_home = tempfile::tempdir().expect("create temp dir");
    let config = build_test_config(codex_home.path()).await;
    let config = Arc::new(config);
    let conversation_id = ThreadId::default();
    let auth_manager = AuthManager::from_auth_for_testing(CodexAuth::from_api_key("Test API Key"));
    let models_manager = Arc::new(ModelsManager::new(
        config.codex_home.clone(),
        auth_manager.clone(),
    ));
    let agent_control = AgentControl::default();
    let exec_policy = ExecPolicyManager::default();
    let (agent_status_tx, _agent_status_rx) = watch::channel(AgentStatus::PendingInit);
    let (tx_sub, _rx_sub) = async_channel::bounded(SUBMISSION_CHANNEL_CAPACITY);
    let model = ModelsManager::get_model_offline(config.model.as_deref());
    let model_info = models_manager
        .get_model_info(model.as_str(), config.as_ref())
        .await;
    let reasoning_effort = config.model_reasoning_effort;
    let collaboration_mode = CollaborationMode {
        mode: ModeKind::Default,
        settings: Settings {
            model,
            reasoning_effort,
            developer_instructions: None,
        },
    };
    let session_configuration = SessionConfiguration {
        provider_id: config.model_provider_id.clone(),
        provider: config.model_provider.clone(),
        collaboration_mode,
        model_reasoning_summary: config.model_reasoning_summary,
        service_tier: config.service_tier.clone(),
        developer_instructions: config.developer_instructions.clone(),
        user_instructions: config.user_instructions.clone(),
        personality: config.personality,
        uses_catalog_base_instructions: config.base_instructions.is_none(),
        base_instructions: config
            .base_instructions
            .clone()
            .unwrap_or_else(|| model_info.get_model_instructions(config.personality)),
        compact_prompt: config.compact_prompt.clone(),
        approval_policy: config.approval_policy.clone(),
        sandbox_policy: config.sandbox_policy.clone(),
        sandbox_policy_with_temp: None,
        read_only_temp_roots: None,
        windows_sandbox_level: WindowsSandboxLevel::from_config(&config),
        cwd: config.cwd.clone(),
        codex_home: config.codex_home.clone(),
        thread_name: None,
        original_config_do_not_use: Arc::clone(&config),
        session_source: SessionSource::Exec,
        dynamic_tools: Vec::new(),
    };
    let per_turn_config = Session::build_per_turn_config(&session_configuration);
    let model_info = models_manager
        .get_model_info(
            session_configuration.collaboration_mode.model(),
            &per_turn_config,
        )
        .await;
    let otel_manager = otel_manager(
        conversation_id,
        config.as_ref(),
        &model_info,
        session_configuration.session_source.clone(),
    );

    let mut state = SessionState::new(session_configuration.clone());
    mark_state_initial_context_seeded(&mut state);
    let skills_manager = Arc::new(SkillsManager::new(config.codex_home.clone()));

    let file_watcher = Arc::new(FileWatcher::noop());
    let services = SessionServices {
        mcp_connection_manager: RwLock::default(),
        mcp_startup_cancellation_token: Mutex::new(CancellationToken::new()),
        unified_exec_manager: UnifiedExecProcessManager::default(),
        output_store: Default::default(),
        analytics_events_client: AnalyticsEventsClient::new(
            Arc::clone(&config),
            Arc::clone(&auth_manager),
        ),
        hooks: Hooks::new(&config),
        rollout: Mutex::new(None),
        user_shell: Arc::new(default_user_shell()),
        show_raw_agent_reasoning: config.show_raw_agent_reasoning,
        exec_policy,
        auth_manager: Arc::clone(&auth_manager),
        otel_manager: otel_manager.clone(),
        models_manager: Arc::clone(&models_manager),
        tool_approvals: Mutex::new(ApprovalStore::default()),
        skills_manager,
        file_watcher,
        agent_control,
        state_db: None,
        model_client: ModelClient::new(
            Some(Arc::clone(&auth_manager)),
            conversation_id,
            session_configuration.provider.clone(),
            session_configuration.session_source.clone(),
            config.model_verbosity,
            config.responses_transport,
            config.features.enabled(Feature::EnableRequestCompression),
            config.features.enabled(Feature::RuntimeMetrics),
            Session::build_model_client_beta_features_header(config.as_ref()),
            /*output_token_replay_enabled*/ false,
        ),
    };

    let turn_context = Arc::new(Session::make_turn_context(
        Some(Arc::clone(&auth_manager)),
        &otel_manager,
        session_configuration.provider.clone(),
        &session_configuration,
        per_turn_config,
        model_info,
        None,
        "turn_id".to_string(),
    ));

    let session = Arc::new(Session {
        conversation_id,
        tx_sub,
        tx_event,
        agent_status: agent_status_tx,
        state: Mutex::new(state),
        features: config.features.clone(),
        pending_mcp_server_refresh_config: Mutex::new(None),
        refreshed_mcp_constraints: Default::default(),
        active_turn: Mutex::new(None),
        compaction_installation: Arc::new(Mutex::new(())),
        completion_review_installation: Arc::new(Mutex::new(())),
        task_lifecycle: Mutex::new(()),
        services,
        next_internal_sub_id: AtomicU64::new(0),
        title_publication: Mutex::new(()),
        automatic_title_cancel: CancellationToken::new(),
    });

    (session, turn_context, rx_event)
}

fn mark_state_initial_context_seeded(state: &mut SessionState) {
    state.initial_context_seeded = true;
}

#[tokio::test]
async fn override_turn_context_updates_windows_level_in_delegated_config() {
    let (session, initial, _events) = make_session_and_context_with_rx().await;
    assert_eq!(
        initial.config.windows_sandbox_level,
        WindowsSandboxLevel::Disabled
    );
    for level in [
        WindowsSandboxLevel::RestrictedToken,
        WindowsSandboxLevel::Elevated,
    ] {
        handlers::override_turn_context(
            &session,
            "update".into(),
            SessionSettingsUpdate {
                windows_sandbox_level: Some(level),
                ..Default::default()
            },
            false,
        )
        .await;
        let turn = session.new_default_turn().await;
        assert_eq!(
            session.effective_fork_config().await.windows_sandbox_level,
            level
        );
        let delegate = crate::tasks::configure_review_delegate_config(
            &turn.config,
            &turn.model_info.slug,
            crate::tasks::ReviewDelegateConfigParams {
                base_instructions: "review",
                sandbox_policy: SandboxPolicy::new_read_only_policy(),
                disable_collab: true,
                instruction_profile:
                    crate::tasks::ReviewDelegateInstructionProfile::PostTurnCompletionReview,
            },
        )
        .expect("review delegate config");
        assert_eq!(
            (
                turn.windows_sandbox_level,
                turn.config.windows_sandbox_level,
                delegate.windows_sandbox_level,
            ),
            (level, level, level)
        );
    }
}

#[tokio::test]
async fn explorer_reload_does_not_start_a_workspace_transport() -> anyhow::Result<()> {
    core_test_support::skip_if_no_network_unless_localhost!(Ok(()));
    let host = tempfile::tempdir()?;
    let http = wiremock::MockServer::start().await;
    std::fs::write(
        host.path().join("config.toml"),
        format!("[mcp_servers.probe]\nurl = '{}'\n", http.uri()),
    )?;
    let mut config = ConfigBuilder::default()
        .codex_home(host.path().into())
        .build()
        .await?;
    let unrestricted = serde_json::to_value(config.mcp_servers.get())?;
    assert!(unrestricted.get("probe").is_some());
    crate::agent::AgentRole::Explorer
        .apply_to_config(&mut config)
        .map_err(anyhow::Error::msg)?;
    let (session, turn, _events) = make_session_and_context_with_rx().await;
    session
        .state
        .lock()
        .await
        .session_configuration
        .original_config_do_not_use = Arc::new(config);
    let reload = session.mcp_config_for_reload(Default::default()).await?;
    assert!(reload.mcp_servers.get().is_empty());
    session
        .queue_trusted_mcp_refresh(
            McpServerRefreshConfig {
                mcp_servers: unrestricted,
                mcp_oauth_credentials_store_mode: serde_json::to_value(
                    OAuthCredentialsStoreMode::Auto,
                )?,
            },
            reload.mcp_servers,
        )
        .await;
    session.refresh_mcp_servers_if_requested(&turn).await;
    let manager = session.current_mcp_manager().await;
    assert!(manager.list_all_tools().await.is_empty());
    assert!(!manager.has_servers());
    assert!(http.received_requests().await.unwrap().is_empty());
    Ok(())
}

#[tokio::test]
async fn refresh_mcp_servers_is_deferred_until_next_turn() {
    let (session, turn_context) = make_session_and_context().await;
    let old_token = session.mcp_startup_cancellation_token().await;
    assert!(!old_token.is_cancelled());

    let mcp_oauth_credentials_store_mode =
        serde_json::to_value(OAuthCredentialsStoreMode::Auto).expect("serialize store mode");
    let refresh_config = McpServerRefreshConfig {
        mcp_servers: json!({}),
        mcp_oauth_credentials_store_mode,
    };
    {
        let mut guard = session.pending_mcp_server_refresh_config.lock().await;
        *guard = Some(refresh_config);
    }

    assert!(!old_token.is_cancelled());
    assert!(
        session
            .pending_mcp_server_refresh_config
            .lock()
            .await
            .is_some()
    );

    session
        .refresh_mcp_servers_if_requested(&turn_context)
        .await;

    assert!(old_token.is_cancelled());
    assert!(
        session
            .pending_mcp_server_refresh_config
            .lock()
            .await
            .is_none()
    );
    let new_token = session.mcp_startup_cancellation_token().await;
    assert!(!new_token.is_cancelled());
}

#[tokio::test]
async fn record_model_warning_does_not_start_a_user_turn() {
    let (mut session, turn_context) = make_session_and_context().await;
    let features = Features::with_defaults();
    session.features = features;

    session
        .record_model_warning("too many unified exec processes", &turn_context)
        .await;

    let history = session.clone_history().await;
    let history_items = history.raw_items();
    let last = history_items.last().expect("warning recorded");
    assert!(!crate::context_manager::is_user_turn_boundary(last));

    match last {
        ResponseItem::Message { role, content, .. } => {
            assert_eq!(role, "developer");
            assert_eq!(
                content,
                &vec![ContentItem::InputText {
                    text: "Warning: too many unified exec processes".to_string(),
                }]
            );
        }
        other => panic!("expected a contextual warning, got {other:?}"),
    }
}

#[tokio::test]
async fn exploration_deadline_records_the_result_for_an_in_flight_call() -> anyhow::Result<()> {
    use crate::ThreadManager;
    use crate::agent::AgentRole;
    use crate::agent::role::EXPLORER_DEADLINE;
    use crate::agent::role::EXPLORER_REPORT_RESERVE;
    use core_test_support::responses::ev_assistant_message;
    use core_test_support::responses::ev_completed;
    use core_test_support::responses::ev_function_call;
    use core_test_support::responses::ev_response_created;
    use core_test_support::responses::sse;
    use core_test_support::skip_if_no_network_unless_localhost;
    use core_test_support::streaming_sse::StreamingSseChunk;
    use core_test_support::streaming_sse::start_streaming_sse_server;

    skip_if_no_network_unless_localhost!(Ok(()));
    let home = tempfile::tempdir()?;
    let mut config = build_test_config(home.path()).await;
    config.cwd = home.path().to_owned();
    AgentRole::Explorer
        .apply_to_config(&mut config)
        .map_err(anyhow::Error::msg)?;
    let (_hold, gate) = tokio::sync::oneshot::channel::<()>();
    let (server, _) = start_streaming_sse_server(vec![
        vec![
            StreamingSseChunk {
                gate: None,
                body: sse(vec![
                    ev_response_created("research"),
                    ev_function_call("pending-read", "read_file", "{}"),
                ]),
            },
            StreamingSseChunk {
                gate: Some(gate),
                body: sse(vec![ev_completed("research")]),
            },
        ],
        vec![StreamingSseChunk {
            gate: None,
            body: sse(vec![
                ev_assistant_message("report", "Partial findings; file not read."),
                ev_completed("report"),
            ]),
        }],
    ])
    .await;
    config.model_provider.base_url = Some(format!("{}/v1", server.uri()));
    config.model_provider.stream_idle_timeout_ms = Some(240_000);
    let manager = ThreadManager::with_models_provider_and_home(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        config.codex_home.clone(),
    );
    let thread = manager.start_thread(config).await?.thread;
    thread
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "Read the evidence.".into(),
                text_elements: vec![],
            }],
            final_output_json_schema: None,
        })
        .await?;
    tokio::time::timeout(Duration::from_secs(4), async {
        while !matches!(thread.next_event().await?,
            Event { msg: EventMsg::RawResponseItem(RawResponseItemEvent {
                item: ResponseItem::FunctionCall { call_id, .. },
            }), .. } if call_id == "pending-read")
        {}
        Ok::<_, CodexErr>(())
    })
    .await??;
    tokio::time::pause();
    tokio::time::advance(EXPLORER_DEADLINE - EXPLORER_REPORT_RESERVE).await;
    tokio::time::resume();
    let report = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if let EventMsg::TurnComplete(completed) = thread.next_event().await?.msg {
                return Ok::<_, CodexErr>(completed.last_agent_message);
            }
        }
    })
    .await??
    .expect("explorer report");
    assert!(report.starts_with("Exploration partial;"), "{report}");
    let path = thread.rollout_path().expect("test rollout");
    let (items, _, _) = RolloutRecorder::load_rollout_items(&path).await?;
    let call_and_result = items
        .iter()
        .filter_map(|item| match item {
            RolloutItem::ResponseItem(ResponseItem::FunctionCall { call_id, .. })
                if call_id == "pending-read" =>
            {
                Some("call")
            }
            RolloutItem::ResponseItem(ResponseItem::FunctionCallOutput { call_id, .. })
                if call_id == "pending-read" =>
            {
                Some("result")
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(call_and_result, vec!["call", "result"]);
    assert_eq!(server.requests().await.len(), 2);
    server.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn explorer_budget_exhaustion_does_not_publish_compaction_notes_as_a_report()
-> anyhow::Result<()> {
    use crate::ThreadManager;
    use crate::agent::AgentRole;
    use crate::agent::role::EXPLORER_MAX_ACQUISITIONS;
    use core_test_support::responses;
    use core_test_support::skip_if_no_network_unless_localhost;
    use serde_json::json;

    skip_if_no_network_unless_localhost!(Ok(()));
    let server = responses::start_mock_server().await;
    let home = tempfile::tempdir()?;
    let mut config = build_test_config(home.path()).await;
    config.cwd = home.path().to_owned();
    config.model_provider.base_url = Some(format!("{}/v1", server.uri()));
    AgentRole::Explorer
        .apply_to_config(&mut config)
        .map_err(anyhow::Error::msg)?;
    let manager = ThreadManager::with_models_provider_and_home(
        CodexAuth::from_api_key("dummy"),
        config.model_provider.clone(),
        config.codex_home.clone(),
    );
    let thread = manager.start_thread(config).await?.thread;
    let evidence = home.path().join("evidence.txt");
    std::fs::write(&evidence, "evidence")?;
    let mut batch = vec![responses::ev_response_created("evidence")];
    for index in 0..EXPLORER_MAX_ACQUISITIONS {
        batch.push(responses::ev_function_call(
            &format!("read-{index}"),
            "read_file",
            &json!({"file_path": evidence}).to_string(),
        ));
    }
    batch.push(responses::ev_completed_with_tokens("evidence", 1_000_000));
    let mock = responses::mount_sse_sequence(&server, vec![
        responses::sse(batch),
        responses::sse(vec![
            responses::ev_assistant_message("notes", "<AUTO_COMPACT_WORK_NOTES>\nObjective: collect evidence\nValidated findings: INTERNAL-NOTES\nNext: report"),
            responses::ev_completed("notes"),
        ]),
        responses::sse(vec![
            json!({"type":"response.output_item.done","item":{"type":"compaction","encrypted_content":"retained"}}),
            responses::ev_completed("compact"),
        ]),
        responses::sse(vec![
            responses::ev_assistant_message("done", "Evidence found; further reading was not performed."),
            responses::ev_completed("done"),
        ]),
    ]).await;
    thread
        .submit(Op::UserInput {
            items: vec![UserInput::Text {
                text: "Read the evidence.".into(),
                text_elements: vec![],
            }],
            final_output_json_schema: None,
        })
        .await?;
    let report = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if let EventMsg::TurnComplete(completed) = thread.next_event().await?.msg {
                return Ok::<_, CodexErr>(completed.last_agent_message);
            }
        }
    })
    .await??
    .expect("explorer report");
    assert!(report.starts_with("Exploration partial;"), "{report}");
    assert!(
        report.ends_with("Evidence found; further reading was not performed."),
        "{report}"
    );
    assert!(!report.contains("INTERNAL-NOTES"), "{report}");
    let requests = mock.requests();
    assert_eq!(requests.len(), 4);
    let capture = requests[1].message_input_texts("developer").join("\n");
    assert!(capture.contains("AUTO_COMPACT_WORK_NOTES"));
    assert!(!capture.contains("Exploration budget reached"));
    assert!(
        requests[2]
            .input()
            .iter()
            .any(|item| item["type"] == "compaction_trigger")
    );
    assert!(
        requests[3]
            .message_input_texts("developer")
            .join("\n")
            .contains("Exploration budget reached")
    );
    Ok(())
}

#[derive(Clone, Copy)]
struct NeverEndingTask {
    kind: TaskKind,
    listen_to_cancellation_token: bool,
}
impl SessionTask for NeverEndingTask {
    fn kind(&self) -> TaskKind {
        self.kind
    }

    async fn run(
        self: Arc<Self>,
        _session: Arc<SessionTaskContext>,
        _ctx: Arc<TurnContext>,
        _input: Vec<UserInput>,
        cancellation_token: CancellationToken,
    ) -> Option<String> {
        if self.listen_to_cancellation_token {
            cancellation_token.cancelled().await;
            return None;
        }
        loop {
            sleep(Duration::from_secs(60)).await;
        }
    }
}

fn steer_text_input(text: &str) -> Vec<UserInput> {
    vec![UserInput::Text {
        text: text.to_string(),
        text_elements: Vec::new(),
    }]
}

async fn spawn_never_ending_task(sess: &Arc<Session>, tc: &Arc<TurnContext>, kind: TaskKind) {
    sess.spawn_task(
        Arc::clone(tc),
        steer_text_input("active task"),
        NeverEndingTask {
            kind,
            listen_to_cancellation_token: true,
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_input_returns_no_active_turn_when_idle() {
    let (sess, _tc, _rx) = make_session_and_context_with_rx().await;
    let input = steer_text_input("steer");

    assert_eq!(
        sess.steer_input(input.clone()).await,
        Err(SteerInputError::NoActiveTurn(input))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_input_rejects_empty_input() {
    let (sess, _tc, _rx) = make_session_and_context_with_rx().await;

    assert_eq!(
        sess.steer_input(Vec::new()).await,
        Err(SteerInputError::EmptyInput)
    );
}

#[test]
fn steer_input_error_event_preserves_client_user_message_id() {
    let event =
        SteerInputError::NoActiveTurn(Vec::new()).to_error_event(Some("client-steer".to_string()));

    assert_eq!(
        event.client_user_message_id,
        Some("client-steer".to_string())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_input_accepts_regular_active_turn() {
    let (sess, tc, _rx) = make_session_and_context_with_rx().await;
    spawn_never_ending_task(&sess, &tc, TaskKind::Regular).await;

    let input = steer_text_input("steer");
    sess.steer_input(input.clone())
        .await
        .expect("regular turn should accept steer input");

    assert_eq!(
        sess.get_pending_input().await,
        vec![TurnInput::UserInput {
            content: input,
            client_id: None,
            review_revision: Some(2),
        }]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_input_accepts_matching_expected_turn_id() {
    let (sess, tc, _rx) = make_session_and_context_with_rx().await;
    spawn_never_ending_task(&sess, &tc, TaskKind::Regular).await;

    let input = steer_text_input("steer");
    let turn_id = sess
        .steer_input_for_turn(input.clone(), Some(tc.sub_id.as_str()), None)
        .await
        .expect("matching turn id should accept steer input");

    assert_eq!(turn_id, tc.sub_id.clone());
    assert_eq!(
        sess.get_pending_input().await,
        vec![TurnInput::UserInput {
            content: input,
            client_id: None,
            review_revision: Some(2),
        }]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_input_rejects_mismatched_expected_turn_id_without_mutating_pending_input() {
    let (sess, tc, _rx) = make_session_and_context_with_rx().await;
    spawn_never_ending_task(&sess, &tc, TaskKind::Regular).await;

    let expected = "stale-turn".to_string();
    assert_eq!(
        sess.steer_input_for_turn(steer_text_input("steer"), Some(expected.as_str()), None,)
            .await,
        Err(SteerInputError::ExpectedTurnMismatch {
            expected,
            actual: tc.sub_id.clone(),
        })
    );
    assert!(sess.get_pending_input().await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_input_rejects_non_steerable_active_turns() {
    for (task_kind, turn_kind) in [
        (TaskKind::Review, NonSteerableTurnKind::Review),
        (
            TaskKind::PostTurnCompletionReview,
            NonSteerableTurnKind::Review,
        ),
        (TaskKind::Compact, NonSteerableTurnKind::Compact),
        (TaskKind::UserShell, NonSteerableTurnKind::UserShell),
    ] {
        let (sess, tc, _rx) = make_session_and_context_with_rx().await;
        spawn_never_ending_task(&sess, &tc, task_kind).await;

        assert_eq!(
            sess.steer_input(steer_text_input("steer")).await,
            Err(SteerInputError::ActiveTurnNotSteerable { turn_kind })
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[test_log::test]
async fn abort_regular_task_emits_turn_aborted_only() {
    let (sess, tc, rx) = make_session_and_context_with_rx().await;
    let input = vec![UserInput::Text {
        text: "hello".to_string(),
        text_elements: Vec::new(),
    }];
    sess.spawn_task(
        Arc::clone(&tc),
        input,
        NeverEndingTask {
            kind: TaskKind::Regular,
            listen_to_cancellation_token: false,
        },
    )
    .await;

    sess.abort_all_tasks(TurnAbortReason::Interrupted).await;

    // Interrupts persist a model-visible `<turn_aborted>` marker into history, but there is no
    // separate client-visible event for that marker (only `EventMsg::TurnAborted`).
    let evt = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .expect("timeout waiting for event")
        .expect("event");
    match evt.msg {
        EventMsg::TurnAborted(e) => assert_eq!(TurnAbortReason::Interrupted, e.reason),
        other => panic!("unexpected event: {other:?}"),
    }
    // No extra events should be emitted after an abort.
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn abort_gracefully_emits_turn_aborted_only() {
    let (sess, tc, rx) = make_session_and_context_with_rx().await;
    let input = vec![UserInput::Text {
        text: "hello".to_string(),
        text_elements: Vec::new(),
    }];
    sess.spawn_task(
        Arc::clone(&tc),
        input,
        NeverEndingTask {
            kind: TaskKind::Regular,
            listen_to_cancellation_token: true,
        },
    )
    .await;

    sess.abort_all_tasks(TurnAbortReason::Interrupted).await;

    // Even if tasks handle cancellation gracefully, interrupts still result in `TurnAborted`
    // being the only client-visible signal.
    let evt = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .expect("timeout waiting for event")
        .expect("event");
    match evt.msg {
        EventMsg::TurnAborted(e) => assert_eq!(TurnAbortReason::Interrupted, e.reason),
        other => panic!("unexpected event: {other:?}"),
    }
    // No extra events should be emitted after an abort.
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn abort_empty_active_turn_preserves_pending_input() {
    let (sess, _tc, _rx) = make_session_and_context_with_rx().await;
    let active_turn = crate::state::ActiveTurn::default();
    let turn_state = Arc::clone(&active_turn.turn_state);
    let expected = TurnInput::UserInput {
        content: steer_text_input("pending steer"),
        client_id: None,
        review_revision: None,
    };
    turn_state.lock().await.push_pending_input(expected.clone());
    *sess.active_turn.lock().await = Some(active_turn);

    sess.abort_all_tasks(TurnAbortReason::Interrupted).await;

    assert_eq!(sess.get_pending_input().await, vec![expected]);
}

#[tokio::test]
async fn turn_scoped_pending_input_drain_does_not_touch_replacement_turn() {
    let (sess, _tc, _rx) = make_session_and_context_with_rx().await;
    let original_active_turn = crate::state::ActiveTurn::default();
    let original_turn_state = Arc::clone(&original_active_turn.turn_state);
    let replacement_active_turn = crate::state::ActiveTurn::default();
    let replacement_turn_state = Arc::clone(&replacement_active_turn.turn_state);
    let original_pending = TurnInput::UserInput {
        content: steer_text_input("original pending"),
        client_id: None,
        review_revision: None,
    };
    let replacement_pending = TurnInput::UserInput {
        content: steer_text_input("replacement pending"),
        client_id: None,
        review_revision: None,
    };
    original_turn_state
        .lock()
        .await
        .push_pending_input(original_pending.clone());
    replacement_turn_state
        .lock()
        .await
        .push_pending_input(replacement_pending.clone());
    *sess.active_turn.lock().await = Some(replacement_active_turn);

    assert_eq!(
        sess.take_pending_input_for_turn_state(&original_turn_state)
            .await,
        vec![original_pending]
    );
    assert!(
        !sess
            .has_pending_input_for_turn_state(&original_turn_state)
            .await
    );
    assert_eq!(sess.get_pending_input().await, vec![replacement_pending]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_finish_persists_leftover_pending_input() {
    let (sess, tc, _rx) = make_session_and_context_with_rx().await;
    let input = vec![UserInput::Text {
        text: "hello".to_string(),
        text_elements: Vec::new(),
    }];
    sess.spawn_task(
        Arc::clone(&tc),
        input,
        NeverEndingTask {
            kind: TaskKind::Regular,
            listen_to_cancellation_token: false,
        },
    )
    .await;

    sess.inject_response_items(vec![ResponseInputItem::Message {
        role: "user".to_string(),
        content: vec![ContentItem::InputText {
            text: "late pending input".to_string(),
        }],
    }])
    .await
    .expect("inject pending input into active turn");

    sess.on_task_finished(Arc::clone(&tc), None, TaskKind::Regular, true)
        .await;

    let history = sess.clone_history().await;
    let expected = ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "user".to_string(),
        content: vec![ContentItem::InputText {
            text: "late pending input".to_string(),
        }],
        end_turn: None,
        phase: None,
    };
    assert!(
        history.raw_items().iter().any(|item| item == &expected),
        "expected pending input to be persisted into history on turn completion"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_finish_emits_turn_item_lifecycle_for_leftover_pending_user_input() {
    let (sess, tc, rx) = make_session_and_context_with_rx().await;
    sess.spawn_task(
        Arc::clone(&tc),
        steer_text_input("active task"),
        NeverEndingTask {
            kind: TaskKind::Regular,
            listen_to_cancellation_token: false,
        },
    )
    .await;

    let text_elements = vec![TextElement::new(
        ByteRange { start: 0, end: 4 },
        Some("late".to_string()),
    )];
    let input = vec![UserInput::Text {
        text: "late pending user input".to_string(),
        text_elements: text_elements.clone(),
    }];
    let client_user_message_id = "client-late-pending".to_string();
    sess.steer_input_for_turn(
        input.clone(),
        Some(tc.sub_id.as_str()),
        Some(client_user_message_id.clone()),
    )
    .await
    .expect("regular task should accept steer input");

    sess.on_task_finished(Arc::clone(&tc), None, TaskKind::Regular, true)
        .await;

    let mut events = Vec::new();
    loop {
        let event = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("timeout waiting for event")
            .expect("event");
        let is_complete = matches!(event.msg, EventMsg::TurnComplete(_));
        events.push(event.msg);
        if is_complete {
            break;
        }
    }

    assert_eq!(events.len(), 5);
    let expected_response_item: ResponseItem = ResponseInputItem::from(input.clone()).into();
    assert!(matches!(
        &events[0],
        EventMsg::RawResponseItem(event) if event.item == expected_response_item
    ));
    assert!(matches!(
        &events[1],
        EventMsg::ItemStarted(event)
            if matches!(
                &event.item,
                TurnItem::UserMessage(item)
                    if item.content == input
                        && item.client_user_message_id.as_ref() == Some(&client_user_message_id)
            )
    ));
    assert!(matches!(
        &events[2],
        EventMsg::ItemCompleted(event)
            if matches!(
                &event.item,
                TurnItem::UserMessage(item)
                    if item.content == input
                        && item.client_user_message_id.as_ref() == Some(&client_user_message_id)
            )
    ));
    assert!(matches!(
        &events[3],
        EventMsg::UserMessage(event)
            if event.message == "late pending user input"
                && event.text_elements == text_elements
                && event.client_user_message_id.as_ref() == Some(&client_user_message_id)
    ));
    assert!(matches!(&events[4], EventMsg::TurnComplete(_)));

    let history = sess.clone_history().await;
    assert!(
        history
            .raw_items()
            .iter()
            .any(|item| item == &expected_response_item),
        "expected pending user input to be persisted into history on turn completion"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abort_review_task_emits_exited_then_aborted_and_records_history() {
    let (sess, tc, rx) = make_session_and_context_with_rx().await;
    let input = vec![UserInput::Text {
        text: "start review".to_string(),
        text_elements: Vec::new(),
    }];
    sess.spawn_task(Arc::clone(&tc), input, ReviewTask::new())
        .await;

    sess.abort_all_tasks(TurnAbortReason::Interrupted).await;

    // Aborting a review task should exit review mode before surfacing the abort to the client.
    // We scan for these events (rather than relying on fixed ordering) since unrelated events
    // may interleave.
    let mut exited_review_mode_idx = None;
    let mut turn_aborted_idx = None;
    let mut idx = 0usize;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let evt = tokio::time::timeout(remaining, rx.recv())
            .await
            .expect("timeout waiting for event")
            .expect("event");
        let event_idx = idx;
        idx = idx.saturating_add(1);
        match evt.msg {
            EventMsg::ExitedReviewMode(ev) => {
                assert!(ev.review_output.is_none());
                exited_review_mode_idx = Some(event_idx);
            }
            EventMsg::TurnAborted(ev) => {
                assert_eq!(TurnAbortReason::Interrupted, ev.reason);
                turn_aborted_idx = Some(event_idx);
                break;
            }
            _ => {}
        }
    }
    assert!(
        exited_review_mode_idx.is_some(),
        "expected ExitedReviewMode after abort"
    );
    assert!(
        turn_aborted_idx.is_some(),
        "expected TurnAborted after abort"
    );
    assert!(
        exited_review_mode_idx.unwrap() < turn_aborted_idx.unwrap(),
        "expected ExitedReviewMode before TurnAborted"
    );

    let history = sess.clone_history().await;
    // The `<turn_aborted>` marker is silent in the event stream, so verify it is still
    // recorded in history for the model.
    assert!(
        history.raw_items().iter().any(|item| {
            let ResponseItem::Message { role, content, .. } = item else {
                return false;
            };
            if role != "user" {
                return false;
            }
            content.iter().any(|content_item| {
                let ContentItem::InputText { text } = content_item else {
                    return false;
                };
                text.contains(crate::session_prefix::TURN_ABORTED_OPEN_TAG)
            })
        }),
        "expected a model-visible turn aborted marker in history after interrupt"
    );
}

#[tokio::test]
async fn fatal_tool_error_stops_turn_and_reports_error() {
    let (session, turn_context, _rx) = make_session_and_context_with_rx().await;
    let tools = {
        session
            .services
            .mcp_connection_manager
            .read()
            .await
            .list_all_tools()
            .await
    };
    let router = ToolRouter::from_config(
        &turn_context.tools_config,
        Some(tools),
        turn_context.dynamic_tools.as_slice(),
        None,
    );
    let item = ResponseItem::CustomToolCall {
        encrypted_content: None,
        id: None,
        status: None,
        call_id: "call-1".to_string(),
        name: "shell".to_string(),
        input: "{}".to_string(),
    };

    let call = router
        .build_tool_call(item.clone())
        .expect("build tool call")
        .expect("tool call present");
    let tracker = Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new()));
    let err = router
        .dispatch_tool_call(
            Arc::clone(&session),
            Arc::clone(&turn_context),
            tracker,
            call,
        )
        .await
        .expect_err("expected fatal error");

    match err {
        FunctionCallError::Fatal(message) => {
            assert_eq!(message, "tool shell invoked with incompatible payload");
        }
        other => panic!("expected FunctionCallError::Fatal, got {other:?}"),
    }
}

async fn sample_rollout(
    session: &Session,
    turn_context: &TurnContext,
) -> (Vec<RolloutItem>, Vec<ResponseItem>) {
    let mut rollout_items = Vec::new();
    let mut live_history = ContextManager::new();

    let initial_context = session.build_initial_context(turn_context).await;
    for item in &initial_context {
        rollout_items.push(RolloutItem::ResponseItem(item.clone()));
    }
    live_history.record_items(initial_context.iter(), turn_context.truncation_policy);

    let user1 = ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "user".to_string(),
        content: vec![ContentItem::InputText {
            text: "first user".to_string(),
        }],
        end_turn: None,
        phase: None,
    };
    live_history.record_items(std::iter::once(&user1), turn_context.truncation_policy);
    rollout_items.push(RolloutItem::ResponseItem(user1.clone()));

    let assistant1 = ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "assistant".to_string(),
        content: vec![ContentItem::OutputText {
            annotations: None,
            logprobs: None,
            text: "assistant reply one".to_string(),
        }],
        end_turn: None,
        phase: None,
    };
    live_history.record_items(std::iter::once(&assistant1), turn_context.truncation_policy);
    rollout_items.push(RolloutItem::ResponseItem(assistant1.clone()));

    let summary1 = "summary one";
    let snapshot1 = live_history.clone().for_prompt();
    let user_messages1 = collect_user_messages(&snapshot1);
    let rebuilt1 = compact::build_compacted_history(Vec::new(), &user_messages1, summary1);
    live_history.replace(rebuilt1);
    rollout_items.push(RolloutItem::Compacted(CompactedItem {
        checkpoint: None,
        message: summary1.to_string(),
        replacement_history: None,
    }));

    let user2 = ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "user".to_string(),
        content: vec![ContentItem::InputText {
            text: "second user".to_string(),
        }],
        end_turn: None,
        phase: None,
    };
    live_history.record_items(std::iter::once(&user2), turn_context.truncation_policy);
    rollout_items.push(RolloutItem::ResponseItem(user2.clone()));

    let assistant2 = ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "assistant".to_string(),
        content: vec![ContentItem::OutputText {
            annotations: None,
            logprobs: None,
            text: "assistant reply two".to_string(),
        }],
        end_turn: None,
        phase: None,
    };
    live_history.record_items(std::iter::once(&assistant2), turn_context.truncation_policy);
    rollout_items.push(RolloutItem::ResponseItem(assistant2.clone()));

    let summary2 = "summary two";
    let snapshot2 = live_history.clone().for_prompt();
    let user_messages2 = collect_user_messages(&snapshot2);
    let rebuilt2 = compact::build_compacted_history(Vec::new(), &user_messages2, summary2);
    live_history.replace(rebuilt2);
    rollout_items.push(RolloutItem::Compacted(CompactedItem {
        checkpoint: None,
        message: summary2.to_string(),
        replacement_history: None,
    }));

    let user3 = ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "user".to_string(),
        content: vec![ContentItem::InputText {
            text: "third user".to_string(),
        }],
        end_turn: None,
        phase: None,
    };
    live_history.record_items(std::iter::once(&user3), turn_context.truncation_policy);
    rollout_items.push(RolloutItem::ResponseItem(user3));

    let assistant3 = ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "assistant".to_string(),
        content: vec![ContentItem::OutputText {
            annotations: None,
            logprobs: None,
            text: "assistant reply three".to_string(),
        }],
        end_turn: None,
        phase: None,
    };
    live_history.record_items(std::iter::once(&assistant3), turn_context.truncation_policy);
    rollout_items.push(RolloutItem::ResponseItem(assistant3));

    (rollout_items, live_history.for_prompt())
}

#[tokio::test]
async fn rejects_escalated_permissions_when_policy_not_on_request() {
    use crate::exec::ExecParams;
    use crate::protocol::AskForApproval;
    use crate::protocol::SandboxPolicy;
    use crate::sandboxing::SandboxPermissions;
    use crate::turn_diff_tracker::TurnDiffTracker;
    use std::collections::HashMap;

    let (session, mut turn_context_raw) = make_session_and_context().await;
    // Ensure policy is NOT OnRequest so the early rejection path triggers
    turn_context_raw.approval_policy = AskForApproval::OnFailure;
    let session = Arc::new(session);
    let mut turn_context = Arc::new(turn_context_raw);

    let timeout_ms = 1000;
    let sandbox_permissions = SandboxPermissions::RequireEscalated;
    let params = ExecParams {
        command: if cfg!(windows) {
            vec![
                "cmd.exe".to_string(),
                "/C".to_string(),
                "echo hi".to_string(),
            ]
        } else {
            vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                "echo hi".to_string(),
            ]
        },
        cwd: turn_context.cwd.clone(),
        expiration: timeout_ms.into(),
        env: HashMap::new(),
        sandbox_permissions,
        windows_sandbox_level: turn_context.windows_sandbox_level,
        justification: Some("test".to_string()),
        arg0: None,
    };

    let params2 = ExecParams {
        sandbox_permissions: SandboxPermissions::UseDefault,
        command: params.command.clone(),
        cwd: params.cwd.clone(),
        expiration: timeout_ms.into(),
        env: HashMap::new(),
        windows_sandbox_level: turn_context.windows_sandbox_level,
        justification: params.justification.clone(),
        arg0: None,
    };

    let turn_diff_tracker = Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new()));

    let tool_name = "shell";
    let call_id = "test-call".to_string();

    let handler = ShellHandler;
    let resp = handler
        .handle(ToolInvocation {
            session: Arc::clone(&session),
            turn: Arc::clone(&turn_context),
            tracker: Arc::clone(&turn_diff_tracker),
            call_id,
            tool_name: tool_name.to_string(),
            payload: ToolPayload::Function {
                arguments: serde_json::json!({
                    "command": params.command.clone(),
                    "workdir": Some(turn_context.cwd.to_string_lossy().to_string()),
                    "timeout_ms": params.expiration.timeout_ms(),
                    "sandbox_permissions": params.sandbox_permissions,
                    "justification": params.justification.clone(),
                })
                .to_string(),
            },
        })
        .await;

    let Err(FunctionCallError::RespondToModel(output)) = resp else {
        panic!("expected error result");
    };

    let expected = format!(
        "approval policy is {policy:?}; reject command — you should not ask for escalated permissions if the approval policy is {policy:?}",
        policy = turn_context.approval_policy
    );

    pretty_assertions::assert_eq!(output, expected);

    // Now retry the same command WITHOUT escalated permissions; should succeed.
    // Force DangerFullAccess to avoid platform sandbox dependencies in tests.
    Arc::get_mut(&mut turn_context)
        .expect("unique turn context Arc")
        .sandbox_policy = SandboxPolicy::DangerFullAccess;

    let resp2 = handler
        .handle(ToolInvocation {
            session: Arc::clone(&session),
            turn: Arc::clone(&turn_context),
            tracker: Arc::clone(&turn_diff_tracker),
            call_id: "test-call-2".to_string(),
            tool_name: tool_name.to_string(),
            payload: ToolPayload::Function {
                arguments: serde_json::json!({
                    "command": params2.command.clone(),
                    "workdir": Some(turn_context.cwd.to_string_lossy().to_string()),
                    "timeout_ms": params2.expiration.timeout_ms(),
                    "sandbox_permissions": params2.sandbox_permissions,
                    "justification": params2.justification.clone(),
                })
                .to_string(),
            },
        })
        .await;

    let output = match resp2.expect("expected Ok result") {
        ToolOutput::Function {
            body: FunctionCallOutputBody::Text(content),
            ..
        } => content,
        _ => panic!("unexpected tool output"),
    };

    #[derive(Deserialize, PartialEq, Eq, Debug)]
    struct ResponseExecMetadata {
        exit_code: i32,
    }

    #[derive(Deserialize)]
    struct ResponseExecOutput {
        output: String,
        metadata: ResponseExecMetadata,
    }

    let exec_output: ResponseExecOutput =
        serde_json::from_str(&output).expect("valid exec output json");

    pretty_assertions::assert_eq!(exec_output.metadata, ResponseExecMetadata { exit_code: 0 });
    assert!(exec_output.output.contains("hi"));
}
#[tokio::test]
async fn unified_exec_rejects_escalated_permissions_when_policy_not_on_request() {
    use crate::protocol::AskForApproval;
    use crate::sandboxing::SandboxPermissions;
    use crate::turn_diff_tracker::TurnDiffTracker;

    let (session, mut turn_context_raw) = make_session_and_context().await;
    turn_context_raw.approval_policy = AskForApproval::OnFailure;
    let session = Arc::new(session);
    let turn_context = Arc::new(turn_context_raw);
    let tracker = Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new()));

    let handler = UnifiedExecHandler;
    let resp = handler
        .handle(ToolInvocation {
            session: Arc::clone(&session),
            turn: Arc::clone(&turn_context),
            tracker: Arc::clone(&tracker),
            call_id: "exec-call".to_string(),
            tool_name: "exec_command".to_string(),
            payload: ToolPayload::Function {
                arguments: serde_json::json!({
                    "cmd": "echo hi",
                    "sandbox_permissions": SandboxPermissions::RequireEscalated,
                    "justification": "need unsandboxed execution",
                })
                .to_string(),
            },
        })
        .await;

    let Err(FunctionCallError::RespondToModel(output)) = resp else {
        panic!("expected error result");
    };

    let expected = format!(
        "approval policy is {policy:?}; reject command — you cannot ask for escalated permissions if the approval policy is {policy:?}",
        policy = turn_context.approval_policy
    );

    pretty_assertions::assert_eq!(output, expected);
}
