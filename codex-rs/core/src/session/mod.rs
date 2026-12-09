use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt::Debug;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::AuthManager;
use crate::CodexAuth;
use crate::SandboxState;
use crate::agent::AgentControl;
use crate::agent::AgentStatus;
use crate::agent::MAX_THREAD_SPAWN_DEPTH;
use crate::agent::agent_status_from_event;
use crate::analytics_client::AnalyticsEventsClient;
use crate::analytics_client::build_track_events_context;
use crate::compact;
use crate::compact::AUTO_COMPACT_WORK_NOTES_REQUEST_TAG;
use crate::compact::AUTO_COMPACT_WORK_NOTES_TAG;
use crate::compact::CompactionImplementation;
use crate::compact::compaction_implementation;
use crate::compact::run_inline_auto_compact_task;
use crate::compact_remote::run_inline_remote_auto_compact_task;
use crate::completion_review::CompletionReviewState;
use crate::completion_review::InputContextProjection;
use crate::connectors;
use crate::exec_policy::ExecPolicyManager;
use crate::features::FEATURES;
use crate::features::Feature;
use crate::features::Features;
use crate::features::maybe_push_unstable_features_warning;
use crate::hooks::HookEvent;
use crate::hooks::HookEventAfterAgent;
use crate::hooks::Hooks;
use crate::models_manager::manager::ModelsManager;
use crate::parse_command::parse_command;
use crate::parse_turn_item;
use crate::rollout::session_index;
use crate::state::TurnInput;
use crate::stream_events_utils::HandleOutputCtx;
use crate::stream_events_utils::handle_non_tool_response_item;
use crate::stream_events_utils::handle_output_item_done;
use crate::stream_events_utils::last_assistant_message_from_item;
use crate::terminal;
use crate::truncate::TruncationPolicy;
use crate::turn_metadata::build_turn_metadata_header;
use crate::util::error_or_panic;
use async_channel::Receiver;
use async_channel::Sender;
use codex_protocol::ThreadId;
use codex_protocol::approvals::ExecPolicyAmendment;
use codex_protocol::config_types::ModeKind;
use codex_protocol::config_types::Settings;
use codex_protocol::config_types::WebSearchMode;
use codex_protocol::dynamic_tools::DynamicToolResponse;
use codex_protocol::dynamic_tools::DynamicToolSpec;
use codex_protocol::items::PlanItem;
use codex_protocol::items::TurnItem;
use codex_protocol::items::UserMessageItem;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::format_allow_prefixes;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::protocol::FileChange;
use codex_protocol::protocol::HasLegacyEvent;
use codex_protocol::protocol::ItemCompletedEvent;
use codex_protocol::protocol::ItemStartedEvent;
use codex_protocol::protocol::ProgressTraceCategory;
use codex_protocol::protocol::ProgressTraceEvent;
use codex_protocol::protocol::ProgressTraceState;
use codex_protocol::protocol::RawResponseItemEvent;
use codex_protocol::protocol::ReviewRequest;
use codex_protocol::protocol::RolloutItem;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::protocol::TurnAbortReason;
use codex_protocol::protocol::TurnContextItem;
use codex_protocol::protocol::TurnStartedEvent;
use codex_protocol::request_user_input::RequestUserInputArgs;
use codex_protocol::request_user_input::RequestUserInputResponse;
use codex_rmcp_client::ElicitationResponse;
use codex_rmcp_client::OAuthCredentialsStoreMode;
use futures::future::BoxFuture;
use futures::prelude::*;
use futures::stream::FuturesOrdered;
use rmcp::model::ListResourceTemplatesResult;
use rmcp::model::ListResourcesResult;
use rmcp::model::PaginatedRequestParam;
use rmcp::model::ReadResourceRequestParam;
use rmcp::model::ReadResourceResult;
use rmcp::model::RequestId;
use serde_json::Value;
use tokio::sync::Mutex;
use tokio::sync::OnceCell;
use tokio::sync::RwLock;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use tracing::debug;
use tracing::error;
use tracing::field;
use tracing::info;
use tracing::info_span;
use tracing::instrument;
use tracing::trace;
use tracing::trace_span;
use tracing::warn;

use crate::ModelProviderInfo;
use crate::client::ModelClient;
use crate::client::ModelClientSession;
use crate::client_common::Prompt;
use crate::client_common::ResponseEvent;
use crate::client_common::ResponseUsage;
use crate::client_common::SampledControls;
use crate::client_common::SampledReasoning;
use crate::client_common::SampledVerbosity;
use crate::client_common::ToolSurface;
use crate::codex_thread::ThreadConfigSnapshot;
use crate::compact::InitialContextInjection;
use crate::compact::collect_user_messages;
use crate::config::Config;
use crate::config::Constrained;
use crate::config::ConstraintResult;
use crate::config::resolve_web_search_mode_for_turn;
use crate::config::types::McpServerConfig;
use crate::config::types::ShellEnvironmentPolicy;
use crate::context_manager::ContextManager;
use crate::environment_context::EnvironmentContext;
use crate::error::CodexErr;
use crate::error::Result as CodexResult;
#[cfg(test)]
use crate::exec::StreamOutput;
use crate::exec_policy::ExecPolicyUpdateError;
use crate::feedback_tags;
use crate::file_watcher::FileWatcher;
use crate::file_watcher::FileWatcherEvent;
use crate::git_info::get_git_repo_root;
use crate::instructions::UserInstructions;
use crate::mcp::CODEX_APPS_MCP_SERVER_NAME;
use crate::mcp::auth::compute_auth_statuses;
use crate::mcp::effective_mcp_servers;
use crate::mcp::maybe_prompt_and_install_mcp_dependencies;
use crate::mcp::with_codex_apps_mcp;
use crate::mcp_connection_manager::McpConnectionManager;
use crate::mentions::build_connector_slug_counts;
use crate::mentions::build_skill_name_counts;
use crate::mentions::collect_explicit_app_paths;
use crate::mentions::collect_tool_mentions_from_messages;
use crate::project_doc::get_user_instructions;
use crate::proposed_plan_parser::ProposedPlanParser;
use crate::proposed_plan_parser::ProposedPlanSegment;
use crate::proposed_plan_parser::extract_proposed_plan_text;
use crate::protocol::AgentMessageContentDeltaEvent;
use crate::protocol::AgentReasoningSectionBreakEvent;
use crate::protocol::ApplyPatchApprovalRequestEvent;
use crate::protocol::AskForApproval;
use crate::protocol::BackgroundEventEvent;
use crate::protocol::DeprecationNoticeEvent;
use crate::protocol::ErrorEvent;
use crate::protocol::Event;
use crate::protocol::EventMsg;
use crate::protocol::ExecApprovalRequestEvent;
use crate::protocol::McpServerRefreshConfig;
use crate::protocol::ModelRerouteEvent;
use crate::protocol::ModelRerouteReason;
use crate::protocol::ModelVerification;
use crate::protocol::ModelVerificationEvent;
use crate::protocol::Op;
use crate::protocol::PlanDeltaEvent;
use crate::protocol::RateLimitSnapshot;
use crate::protocol::ReasoningContentDeltaEvent;
use crate::protocol::ReasoningRawContentDeltaEvent;
use crate::protocol::RequestUserInputEvent;
use crate::protocol::ReviewDecision;
use crate::protocol::SandboxPolicy;
use crate::protocol::SessionConfiguredEvent;
use crate::protocol::SkillDependencies as ProtocolSkillDependencies;
use crate::protocol::SkillErrorInfo;
use crate::protocol::SkillInterface as ProtocolSkillInterface;
use crate::protocol::SkillMetadata as ProtocolSkillMetadata;
use crate::protocol::SkillToolDependency as ProtocolSkillToolDependency;
use crate::protocol::StreamErrorEvent;
use crate::protocol::Submission;
use crate::protocol::ThreadRolledBackEvent;
use crate::protocol::TokenCountEvent;
use crate::protocol::TokenUsageInfo;
use crate::protocol::TurnContinuationSource;
use crate::protocol::TurnContinuedEvent;
use crate::protocol::TurnDiffEvent;
use crate::protocol::TurnPauseReason;
use crate::protocol::WarningEvent;
use crate::rollout::RolloutRecorder;
use crate::rollout::RolloutRecorderParams;
use crate::rollout::map_session_init_error;
use crate::rollout::metadata;
use crate::shell;
use crate::shell_snapshot::ShellSnapshot;
use crate::skills::SkillError;
use crate::skills::SkillInjections;
use crate::skills::SkillMetadata;
use crate::skills::SkillsManager;
use crate::skills::build_skill_injections;
use crate::skills::collect_explicit_skill_mentions;
use crate::skills::injection::ToolMentionKind;
use crate::skills::injection::app_id_from_path;
use crate::skills::injection::tool_kind_for_path;
use crate::state::ActiveTurn;
use crate::state::CompletedTurnForReview;
use crate::state::PendingContinuation;
use crate::state::PendingContinuationTarget;
use crate::state::PreviousTurnSettings;
use crate::state::SessionServices;
use crate::state::SessionState;
use crate::state::TurnState;
use crate::state_db;
use crate::tasks::PostTurnCompletionReviewTask;
use crate::tasks::ReviewDelegateConfigParams;
use crate::tasks::ReviewDelegateInstructionProfile;
use crate::tasks::ReviewTask;
use crate::tasks::configure_review_delegate_config;
use crate::tools::ToolRouter;
use crate::tools::context::SharedTurnDiffTracker;
use crate::tools::parallel::ToolCallExecutionMode;
use crate::tools::parallel::ToolCallRuntime;
use crate::tools::sandboxing::ApprovalStore;
use crate::tools::spec::ToolsConfig;
use crate::tools::spec::ToolsConfigParams;
use crate::turn_diff_tracker::TurnDiffTracker;
use crate::unified_exec::UnifiedExecProcessManager;
use crate::util::backoff;
use crate::windows_sandbox::WindowsSandboxLevelExt;
use codex_async_utils::OrCancelExt;
use codex_otel::OtelManager;
use codex_otel::TelemetryAuthMode;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::config_types::Personality;
use codex_protocol::config_types::ReasoningSummary as ReasoningSummaryConfig;
use codex_protocol::config_types::ServiceTier;
use codex_protocol::config_types::WindowsSandboxLevel;
use codex_protocol::models::ContentItem;
use codex_protocol::models::DeveloperInstructions;
use codex_protocol::models::ResponseInputItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ReasoningEffort as ReasoningEffortConfig;
use codex_protocol::protocol::CodexErrorInfo;
use codex_protocol::protocol::CompactedItem;
use codex_protocol::protocol::CompactionCheckpoint;
use codex_protocol::protocol::InitialHistory;
use codex_protocol::protocol::NonSteerableTurnKind;
use codex_protocol::user_input::UserInput;
use tokio::sync::watch;

mod completion_review;
pub(crate) use completion_review::PreparedReviewFrame;
pub(crate) use completion_review::ReviewFrameProposal;
mod handlers;
mod mcp;
mod read_only_temp;
mod review;
mod rollout_reconstruction;
#[allow(clippy::module_inception)]
pub(crate) mod session;
pub(crate) mod turn;
pub(crate) mod turn_context;

use self::handlers::submission_loop;
use self::rollout_reconstruction::ReconstructedRollout;
pub(crate) use self::session::RegularTaskSettings;
use self::session::Session;
use self::session::SessionConfiguration;
pub(crate) use self::session::SessionSettingsUpdate;
#[cfg(test)]
use self::turn::filter_connectors_for_input;
use self::turn::history_needs_continuation;
use self::turn::is_user_turn_boundary_response_item;
use self::turn::remove_trailing_turn_aborted_marker;
use self::turn::trim_incomplete_continuation_tail;
use self::turn_context::TurnContext;

#[derive(Debug, PartialEq)]
pub enum SteerInputError {
    NoActiveTurn(Vec<UserInput>),
    ExpectedTurnMismatch { expected: String, actual: String },
    ActiveTurnNotSteerable { turn_kind: NonSteerableTurnKind },
    EmptyInput,
}

impl SteerInputError {
    fn to_error_event(&self, client_user_message_id: Option<String>) -> ErrorEvent {
        match self {
            Self::NoActiveTurn(_) => ErrorEvent {
                message: "no active turn to steer".to_string(),
                codex_error_info: Some(CodexErrorInfo::NoActiveTurnToSteer),
                client_user_message_id,
            },
            Self::ExpectedTurnMismatch { expected, actual } => ErrorEvent {
                message: format!("expected active turn id `{expected}` but found `{actual}`"),
                codex_error_info: Some(CodexErrorInfo::ExpectedTurnMismatch {
                    expected: expected.clone(),
                    actual: actual.clone(),
                }),
                client_user_message_id,
            },
            Self::ActiveTurnNotSteerable { turn_kind } => {
                let turn_kind_label = match turn_kind {
                    NonSteerableTurnKind::Review => "review",
                    NonSteerableTurnKind::Compact => "compact",
                    NonSteerableTurnKind::UserShell => "user-shell",
                };
                ErrorEvent {
                    message: format!("cannot steer a {turn_kind_label} turn"),
                    codex_error_info: Some(CodexErrorInfo::ActiveTurnNotSteerable {
                        turn_kind: *turn_kind,
                    }),
                    client_user_message_id,
                }
            }
            Self::EmptyInput => ErrorEvent {
                message: "input must not be empty".to_string(),
                codex_error_info: Some(CodexErrorInfo::BadRequest),
                client_user_message_id,
            },
        }
    }
}

const CYBER_VERIFY_URL: &str = "https://chatgpt.com/cyber";
const CYBER_SAFETY_URL: &str = "https://developers.openai.com/codex/concepts/cyber-safety";

fn server_model_mismatch_warning(requested_model: &str, server_model: &str) -> String {
    format!(
        "The server used a different model than requested (requested: {requested_model}; used: {server_model}). This can happen for several reasons, including automated routing for potentially high-risk cybersecurity activity. The turn has been paused; use `/continue` to resume with {requested_model}. For trusted security work, apply for access: {CYBER_VERIFY_URL}. Learn more: {CYBER_SAFETY_URL}"
    )
}

/// The high-level interface to the Codex system.
/// It operates as a queue pair where you send submissions and receive events.
pub struct Codex {
    pub(crate) next_id: AtomicU64,
    pub(crate) tx_sub: Sender<QueuedSubmission>,
    pub(crate) rx_event: Receiver<Event>,
    // Last known status of the agent.
    pub(crate) agent_status: watch::Receiver<AgentStatus>,
    pub(crate) session: Arc<Session>,
}

/// Admission is a host reply, not part of a protocol submission or the rollout.
pub(crate) struct QueuedSubmission {
    pub(crate) submission: Submission,
    compact_admission: Option<tokio::sync::oneshot::Sender<CodexResult<()>>>,
}

impl From<Submission> for QueuedSubmission {
    fn from(submission: Submission) -> Self {
        Self {
            submission,
            compact_admission: None,
        }
    }
}

/// The spawned [`Codex`] and its thread ID.
pub struct CodexSpawnOk {
    pub codex: Codex,
    pub thread_id: ThreadId,
}

pub(crate) const INITIAL_SUBMIT_ID: &str = "";
pub(crate) const SUBMISSION_CHANNEL_CAPACITY: usize = 64;

impl Codex {
    /// Spawn a new [`Codex`] and initialize the session.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn spawn(
        mut config: Config,
        auth_manager: Arc<AuthManager>,
        models_manager: Arc<ModelsManager>,
        skills_manager: Arc<SkillsManager>,
        file_watcher: Arc<FileWatcher>,
        conversation_history: InitialHistory,
        session_source: SessionSource,
        agent_control: AgentControl,
        dynamic_tools: Vec<DynamicToolSpec>,
    ) -> CodexResult<CodexSpawnOk> {
        let (tx_sub, rx_sub) = async_channel::bounded(SUBMISSION_CHANNEL_CAPACITY);
        let (tx_event, rx_event) = async_channel::unbounded();

        let loaded_skills = skills_manager.skills_for_config(&config);

        for err in &loaded_skills.errors {
            error!(
                "failed to load skill {}: {}",
                err.path.display(),
                err.message
            );
        }

        if let SessionSource::SubAgent(SubAgentSource::ThreadSpawn { depth, .. }) = session_source
            && depth >= MAX_THREAD_SPAWN_DEPTH
        {
            config.features.disable(Feature::Collab);
        }

        let enabled_skills = loaded_skills.enabled_skills();
        let user_instructions = get_user_instructions(&config, Some(&enabled_skills)).await;

        let exec_policy = ExecPolicyManager::load(&config.config_layer_stack)
            .await
            .map_err(|err| CodexErr::Fatal(format!("failed to load rules: {err}")))?;

        let config = Arc::new(config);
        if let Some(model) = config.model.as_deref() {
            models_manager
                .refresh_for_selected_model(model, &config)
                .await;
        }
        let model = models_manager
            .get_default_model(
                &config.model,
                &config,
                crate::models_manager::manager::RefreshStrategy::OnlineIfUncached,
            )
            .await;

        let (model_provider_id, model_provider) =
            config.resolve_model_provider_for_model(model.as_str())?;

        let model_info = models_manager.get_model_info(model.as_str(), &config).await;
        let final_instruction_override = models_manager
            .get_final_instruction_override(model.as_str(), &config)
            .await;
        let (base_instructions, uses_catalog_base_instructions) = resolve_session_base_instructions(
            &config,
            &model_info,
            &conversation_history,
            final_instruction_override.as_deref(),
        );

        // Respect thread-start tools. When missing (resumed/forked threads), read from the db
        // first, then fall back to rollout-file tools.
        let persisted_tools = if dynamic_tools.is_empty() && !config.ephemeral {
            let thread_id = match &conversation_history {
                InitialHistory::Resumed(resumed) => Some(resumed.conversation_id),
                InitialHistory::Forked(_) => conversation_history.forked_from_id(),
                InitialHistory::New => None,
            };
            match thread_id {
                Some(thread_id) => {
                    let state_db_ctx = state_db::open_if_present(
                        config.codex_home.as_path(),
                        config.model_provider_id.as_str(),
                    )
                    .await;
                    state_db::get_dynamic_tools(state_db_ctx.as_deref(), thread_id, "codex_spawn")
                        .await
                }
                None => None,
            }
        } else {
            None
        };
        let dynamic_tools = if dynamic_tools.is_empty() {
            persisted_tools
                .or_else(|| conversation_history.get_dynamic_tools())
                .unwrap_or_default()
        } else {
            dynamic_tools
        };

        // TODO (aibrahim): Consolidate config.model and config.model_reasoning_effort into config.collaboration_mode
        // to avoid extracting these fields separately and constructing CollaborationMode here.
        let collaboration_mode = CollaborationMode {
            mode: ModeKind::Default,
            settings: Settings {
                model: model.clone(),
                reasoning_effort: config.model_reasoning_effort,
                developer_instructions: None,
            },
        };
        let session_configuration = SessionConfiguration {
            provider_id: model_provider_id,
            provider: model_provider,
            collaboration_mode,
            model_reasoning_summary: config.model_reasoning_summary,
            service_tier: config.service_tier.clone(),
            developer_instructions: config.developer_instructions.clone(),
            user_instructions,
            personality: config.personality,
            base_instructions,
            uses_catalog_base_instructions,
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
            session_source,
            dynamic_tools,
        };

        // Generate a unique ID for the lifetime of this Codex session.
        let session_source_clone = session_configuration.session_source.clone();
        let (agent_status_tx, agent_status_rx) = watch::channel(AgentStatus::PendingInit);

        let session_init_span = info_span!("session_init");
        let session = Session::new(
            session_configuration,
            config.clone(),
            config
                .model_reasoning_summary
                .unwrap_or(model_info.default_reasoning_summary),
            auth_manager.clone(),
            models_manager.clone(),
            exec_policy,
            tx_sub.clone(),
            tx_event.clone(),
            agent_status_tx.clone(),
            conversation_history,
            session_source_clone,
            skills_manager,
            file_watcher,
            agent_control,
        )
        .instrument(session_init_span)
        .await
        .map_err(|e| {
            error!("Failed to create session: {e:#}");
            map_session_init_error(&e, &config.codex_home)
        })?;
        let thread_id = session.conversation_id;

        // This task will run until Op::Shutdown is received.
        let session_loop_span = info_span!("session_loop", thread_id = %thread_id);
        tokio::spawn(
            submission_loop(Arc::clone(&session), config, rx_sub).instrument(session_loop_span),
        );
        let codex = Codex {
            next_id: AtomicU64::new(0),
            tx_sub,
            rx_event,
            agent_status: agent_status_rx,
            session,
        };

        Ok(CodexSpawnOk { codex, thread_id })
    }

    fn submission(&self, op: Op) -> Submission {
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            .to_string();
        Submission { id, op }
    }

    /// Submit the `op` wrapped in a `Submission` with a unique ID.
    pub async fn submit(&self, op: Op) -> CodexResult<String> {
        let sub = self.submission(op);
        let id = sub.id.clone();
        self.submit_with_id(sub).await?;
        Ok(id)
    }

    pub(crate) async fn start_compaction(&self) -> CodexResult<()> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.tx_sub
            .send(QueuedSubmission {
                submission: self.submission(Op::Compact),
                compact_admission: Some(reply),
            })
            .await
            .map_err(|_| CodexErr::InternalAgentDied)?;
        tokio::select! {
            biased;
            result = result => result.map_err(|_| CodexErr::InternalAgentDied)?,
            _ = self.tx_sub.closed() => Err(CodexErr::InternalAgentDied),
        }
    }

    /// Use sparingly: prefer `submit()` so Codex is responsible for generating
    /// unique IDs for each submission.
    pub async fn submit_with_id(&self, sub: Submission) -> CodexResult<()> {
        self.tx_sub
            .send(sub.into())
            .await
            .map_err(|_| CodexErr::InternalAgentDied)?;
        Ok(())
    }

    pub async fn next_event(&self) -> CodexResult<Event> {
        let event = self
            .rx_event
            .recv()
            .await
            .map_err(|_| CodexErr::InternalAgentDied)?;
        Ok(event)
    }

    pub(crate) async fn agent_status(&self) -> AgentStatus {
        self.agent_status.borrow().clone()
    }

    pub(crate) async fn active_turn_id(&self) -> Option<String> {
        let active = self.session.active_turn.lock().await;
        active
            .as_ref()
            .and_then(|turn| turn.tasks.first())
            .map(|(sub_id, _task)| sub_id.clone())
    }

    pub(crate) async fn thread_config_snapshot(&self) -> ThreadConfigSnapshot {
        let state = self.session.state.lock().await;
        state.session_configuration.thread_config_snapshot()
    }

    pub(crate) async fn declared_sandbox_policy(&self) -> SandboxPolicy {
        let state = self.session.state.lock().await;
        state.session_configuration.sandbox_policy.get().clone()
    }

    pub(crate) fn state_db(&self) -> Option<state_db::StateDbHandle> {
        self.session.state_db()
    }
}

fn resolve_session_base_instructions(
    config: &Config,
    model_info: &ModelInfo,
    conversation_history: &InitialHistory,
    final_instruction_override: Option<&str>,
) -> (String, bool) {
    // Priority order:
    // 1. config.base_instructions override
    // 2. model_overlay final instruction override
    // 3. conversation history => session_meta.base_instructions
    // 4. base_instructions for current model
    if let Some(text) = config
        .base_instructions
        .as_deref()
        .or(final_instruction_override)
    {
        return (text.to_owned(), false);
    }
    if let Some((saved, origin)) = conversation_history.base_instruction_snapshot() {
        let Some(origin) = origin else {
            return (saved.text.clone(), false);
        };
        if origin.model == model_info.slug
            && origin.personality_disabled == (config.personality == Some(Personality::None))
        {
            return (saved.text.clone(), true);
        }
    }
    (
        ModelsManager::effective_model_instructions(model_info, config.personality, None),
        true,
    )
}

fn resolve_current_base_instructions(
    config: &Config,
    model_info: &ModelInfo,
    final_instruction_override: Option<&str>,
) -> String {
    config.base_instructions.clone().unwrap_or_else(|| {
        ModelsManager::effective_model_instructions(
            model_info,
            config.personality,
            final_instruction_override,
        )
    })
}

fn base_instruction_settings_changed(
    previous: &SessionConfiguration,
    next: &SessionConfiguration,
) -> bool {
    previous.collaboration_mode.model() != next.collaboration_mode.model()
        || (previous.uses_catalog_base_instructions
            && (previous.personality == Some(Personality::None))
                != (next.personality == Some(Personality::None)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThreadNameSource {
    Explicit,
    Automatic,
}

impl SessionState {
    fn has_pending_auto_checkpoint(&self) -> bool {
        let review = &self.completion_review;
        review.pending_compaction.is_some()
            || review.defer_new_prompt_frame
            || self
                .history
                .raw_items()
                .iter()
                .rev()
                .any(compact::is_work_notes_request_item)
    }

    fn regular_continuation_updates(&self, model: Option<String>) -> SessionSettingsUpdate {
        if let Some(settings) = &self.completion_review.recovery_settings {
            return settings.updates(model);
        }
        SessionSettingsUpdate {
            collaboration_mode: Some(self.mode_for_continuation().with_updates(model, None, None)),
            final_output_json_schema: Some(self.completion_review.recovery_output_schema.clone()),
            ..Default::default()
        }
    }

    fn recorded_base_id(&self, text: &str) -> Option<ThreadId> {
        self.recorded_bases
            .iter()
            .find(|(_, saved)| saved == text)
            .map(|(id, _)| *id)
    }

    fn task_settings(&self, context: &TurnContext, base: &BaseInstructions) -> RegularTaskSettings {
        let mut settings = RegularTaskSettings::from_turn(context);
        settings.recorded_base = self.recorded_base_id(&base.text);
        settings
    }

    /// A pre-admission checkpoint can use the last sampler. Once another task's
    /// input is admitted, that sampler no longer owns the whole work prefix.
    fn completed_source_owns_history(&self) -> bool {
        self.completion_review.unsampled_fresh_model.is_none()
            && self.history.rejected_context.is_none()
    }

    fn checkpoint_source_settings(&self, context: &TurnContext) -> RegularTaskSettings {
        let mut settings = self.task_settings(context, &self.base_instructions_for_turn(context));
        if self.completed_source_owns_history()
            && let Some(last) = &self.completion_review.last_work_settings
            && last.sampled_controls.is_some()
        {
            // Compare all task settings, including the recorded base. A login or catalog
            // change is not a new sample of this task's generation controls.
            settings.sampled_controls.clone_from(&last.sampled_controls);
            if &settings == last {
                return settings;
            }
        }
        settings.sampled_controls = context.sampled_controls.clone().or_else(|| {
            context.sampled_controls_at(
                context.current_endpoint().as_deref(),
                context.model_info.supports_parallel_tool_calls,
            )
        });
        settings
    }

    fn check_regular_continuation_directory(&self) -> CodexResult<()> {
        let review = &self.completion_review;
        if !review.replacement_answer_required
            || review
                .episode
                .as_ref()
                .is_some_and(|episode| episode.cwd == self.session_configuration.cwd)
        {
            return Ok(());
        }
        Err(CodexErr::UnsupportedOperation(
            "Cannot continue review-derived main work in a different working directory. Return to the completed task's directory and use /continue, or start a new request for the current directory.".into(),
        ))
    }

    fn base_instructions_for_turn(&self, turn_context: &TurnContext) -> BaseInstructions {
        let selected = &self.session_configuration;
        let text = if let Some(base) = &turn_context.config.base_instructions {
            base.clone()
        } else if selected.collaboration_mode.model() == turn_context.collaboration_mode.model()
            && (selected.personality == turn_context.personality
                || !selected.uses_catalog_base_instructions)
        {
            selected.base_instructions.clone()
        } else {
            resolve_current_base_instructions(
                &turn_context.config,
                &turn_context.model_info,
                turn_context.final_instruction_override.as_deref(),
            )
        };
        BaseInstructions { text }
    }

    /// Preserve the sampled mode and its instructions, not a historical model or effort override.
    fn mode_for_continuation(&self) -> CollaborationMode {
        let mut mode = self.session_configuration.collaboration_mode.clone();
        let saved = self
            .history
            .reference_context_item()
            .and_then(|item| item.collaboration_mode)
            .or_else(|| {
                self.previous_turn_settings
                    .as_ref()
                    .and_then(|settings| settings.collaboration_mode.clone())
            });
        if let Some(saved) = saved {
            mode.mode = saved.mode;
            mode.settings.developer_instructions = saved.settings.developer_instructions;
        }
        mode
    }
}

impl Session {
    /// Builds the `x-codex-beta-features` header value for this session.
    ///
    /// `ModelClient` is session-scoped and intentionally does not depend on the full `Config`, so
    /// we precompute the comma-separated list of enabled experimental feature keys at session
    /// creation time and thread it into the client.
    fn build_model_client_beta_features_header(config: &Config) -> Option<String> {
        let beta_features_header = FEATURES
            .iter()
            .filter_map(|spec| {
                if (spec.stage.experimental_menu_description().is_some()
                    || spec.id == Feature::Collab)
                    && config.features.enabled(spec.id)
                {
                    Some(spec.key)
                } else {
                    None
                }
            })
            .chain(std::iter::once("remote_compaction_v2"))
            .collect::<Vec<_>>()
            .join(",");
        Some(beta_features_header)
    }

    pub(crate) async fn codex_home(&self) -> PathBuf {
        let state = self.state.lock().await;
        state.session_configuration.codex_home().clone()
    }

    fn start_file_watcher_listener(self: &Arc<Self>) {
        let mut rx = self.services.file_watcher.subscribe();
        let weak_sess = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(FileWatcherEvent::SkillsChanged { .. }) => {
                        let Some(sess) = weak_sess.upgrade() else {
                            break;
                        };
                        let event = Event {
                            id: sess.next_internal_sub_id(),
                            msg: EventMsg::SkillsUpdateAvailable,
                        };
                        sess.send_event_raw(event).await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                }
            }
        });
    }
    pub(crate) fn get_tx_event(&self) -> Sender<Event> {
        self.tx_event.clone()
    }

    pub(crate) fn state_db(&self) -> Option<state_db::StateDbHandle> {
        self.services.state_db.clone()
    }

    /// Ensure all rollout writes are durably flushed.
    pub(crate) async fn flush_rollout(&self) -> bool {
        let recorder = {
            let guard = self.services.rollout.lock().await;
            guard.clone()
        };
        if let Some(rec) = recorder
            && let Err(e) = rec.flush().await
        {
            warn!("failed to flush rollout recorder: {e}");
            return false;
        }
        true
    }

    pub(crate) async fn flush_job_ledger(&self) -> bool {
        let recorder = self.services.rollout.lock().await.clone();
        if let Some(recorder) = recorder {
            return recorder.flush().await.is_ok();
        }
        false
    }

    /// Admit contextual job outcomes only after the rollout has acknowledged
    /// them, so replay can distinguish pending delivery from admitted input.
    pub(crate) async fn record_job_outcomes(
        &self,
        turn: &TurnContext,
        items: &[ResponseItem],
    ) -> std::io::Result<()> {
        let recorder = self
            .services
            .rollout
            .lock()
            .await
            .clone()
            .ok_or_else(|| std::io::Error::other("rollout unavailable"))?;
        let rollout_items = items
            .iter()
            .cloned()
            .map(RolloutItem::ResponseItem)
            .collect::<Vec<_>>();
        recorder.record_items(&rollout_items).await?;
        recorder.flush().await?;
        self.record_into_history(items, turn).await;
        Ok(())
    }

    pub(crate) async fn load_current_rollout_items(&self) -> Option<Vec<RolloutItem>> {
        self.flush_rollout().await;
        let rollout_path = {
            let guard = self.services.rollout.lock().await;
            guard
                .as_ref()
                .map(|recorder| recorder.rollout_path().to_path_buf())
        }?;

        match RolloutRecorder::load_rollout_items(&rollout_path).await {
            Ok((items, _thread_id, _parse_errors)) => Some(items),
            Err(err) => {
                warn!(
                    "failed to load rollout for reconstruction from {}: {err}",
                    rollout_path.display()
                );
                None
            }
        }
    }

    pub(crate) async fn reconstruct_for_thread_rollback(
        &self,
        turn_context: &TurnContext,
        rollback: ThreadRolledBackEvent,
    ) -> bool {
        let Some(mut rollout_items) = self.load_current_rollout_items().await else {
            return false;
        };
        rollout_items.push(RolloutItem::EventMsg(EventMsg::ThreadRolledBack(rollback)));
        let reconstructed = self
            .reconstruct_history_from_rollout(turn_context, &rollout_items)
            .await;
        self.replace_with_reconstructed_rollout(reconstructed).await;
        self.invalidate_completion_review_history().await;
        true
    }

    pub(crate) async fn publish_thread_name(
        &self,
        sub_id: &str,
        name: String,
        source: ThreadNameSource,
    ) -> std::io::Result<()> {
        let Some(name) = crate::util::normalize_thread_name(&name) else {
            return Err(std::io::Error::other("thread name cannot be empty"));
        };

        // Serialize the conditional save, index append and notification with explicit renames.
        // The session state lock need not span file or event I/O.
        let _publication = self.title_publication.lock().await;
        if source == ThreadNameSource::Automatic
            && (self.automatic_title_cancel.is_cancelled()
                || self
                    .state
                    .lock()
                    .await
                    .session_configuration
                    .thread_name
                    .is_some())
        {
            return Ok(());
        }
        let persistence_enabled = {
            let rollout = self.services.rollout.lock().await;
            rollout.is_some()
        };
        if !persistence_enabled {
            return Err(std::io::Error::other(
                "session persistence is disabled; cannot rename thread",
            ));
        }

        let codex_home = self.codex_home().await;
        let name = session_index::append_thread_name(
            &codex_home,
            self.conversation_id,
            &name,
            source == ThreadNameSource::Automatic,
        )
        .await?;

        self.state.lock().await.session_configuration.thread_name = Some(name.clone());
        if source == ThreadNameSource::Explicit {
            self.automatic_title_cancel.cancel();
        }
        self.send_event_raw(Event {
            id: sub_id.to_owned(),
            msg: EventMsg::ThreadNameUpdated(crate::protocol::ThreadNameUpdatedEvent {
                thread_id: self.conversation_id,
                thread_name: Some(name),
            }),
        })
        .await;
        Ok(())
    }

    pub(crate) async fn prepare_auto_rename(&self) -> bool {
        let mut state = self.state.lock().await;
        if state.is_forked_session()
            || state.session_configuration.thread_name.is_some()
            || state.auto_rename_attempted()
        {
            return false;
        }
        state.mark_auto_rename_attempted();
        true
    }

    fn next_internal_sub_id(&self) -> String {
        self.next_internal_sub_id_with_prefix("auto-compact")
    }

    pub(crate) fn next_internal_sub_id_with_prefix(&self, prefix: &str) -> String {
        let id = self
            .next_internal_sub_id
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        format!("{prefix}-{id}")
    }

    #[cfg(test)]
    async fn get_total_token_usage(&self) -> i64 {
        let state = self.state.lock().await;
        state.get_total_token_usage(state.server_reasoning_included())
    }

    async fn get_estimated_token_count(&self, turn_context: &TurnContext) -> Option<i64> {
        let state = self.state.lock().await;
        state.history.estimate_token_count(turn_context)
    }

    pub(crate) async fn get_base_instructions(&self) -> BaseInstructions {
        let state = self.state.lock().await;
        BaseInstructions {
            text: state.session_configuration.base_instructions.clone(),
        }
    }

    pub(crate) async fn get_base_instructions_for_turn(
        &self,
        turn_context: &TurnContext,
    ) -> BaseInstructions {
        self.state
            .lock()
            .await
            .base_instructions_for_turn(turn_context)
    }

    async fn record_initial_history(&self, conversation_history: InitialHistory) {
        {
            let items = match &conversation_history {
                InitialHistory::New => &[][..],
                InitialHistory::Forked(items) => items.as_slice(),
                InitialHistory::Resumed(resumed) => &resumed.history,
            };
            let mut state = self.state.lock().await;
            let mut bases: Vec<_> = items
                .iter()
                .filter_map(|item| match item {
                    RolloutItem::SampledInstructions { id, text } => Some((*id, text.clone())),
                    RolloutItem::SessionMeta(line) => Some((
                        line.meta.id,
                        line.meta.base_instructions.as_ref()?.text.clone(),
                    )),
                    _ => None,
                })
                .collect();
            if !matches!(conversation_history, InitialHistory::Resumed(_)) {
                bases.push((
                    self.conversation_id,
                    state.session_configuration.base_instructions.clone(),
                ));
            }
            state.recorded_bases = bases;
        }
        let turn_context = self.new_default_turn().await;
        let restored = !matches!(conversation_history, InitialHistory::New);
        match conversation_history {
            InitialHistory::New => {
                // Initial context is recorded with the first real user turn so the
                // persisted baseline matches a turn boundary.
                self.flush_rollout().await;
            }
            InitialHistory::Resumed(resumed_history) => {
                let rollout_items = resumed_history.history;
                let reconstructed = self
                    .reconstruct_history_from_rollout(&turn_context, &rollout_items)
                    .await;

                // If resuming, warn when the last recorded model differs from the current one.
                let curr = turn_context.model_info.slug.as_str();
                if let Some(prev) = reconstructed
                    .previous_turn_settings
                    .as_ref()
                    .map(|settings| settings.model.as_str())
                    .filter(|prev| *prev != curr)
                {
                    warn!("resuming session with different model: previous={prev}, current={curr}");
                    self.send_event(
                        &turn_context,
                        EventMsg::Warning(WarningEvent {
                            message: format!(
                                "This session was recorded with model `{prev}` but is resuming with `{curr}`. \
                         Consider switching back to `{prev}` as it may affect Codex performance."
                            ),
                        }),
                    )
                    .await;
                }

                self.replace_with_reconstructed_rollout(reconstructed).await;

                // Defer seeding the session's initial context until the first turn starts so
                // turn/start overrides can be merged before we write to the rollout.
                {
                    let mut state = self.state.lock().await;
                    state.session_configuration.collaboration_mode = state.mode_for_continuation();
                }
                self.flush_rollout().await;
            }
            InitialHistory::Forked(rollout_items) => {
                let reconstructed = self
                    .reconstruct_history_from_rollout(&turn_context, &rollout_items)
                    .await;
                self.replace_with_reconstructed_rollout(reconstructed).await;
                {
                    let mut state = self.state.lock().await;
                    let mut fork = completion_review::completion_review_for_fork(&rollout_items)
                        .unwrap_or_else(CompletionReviewState::for_unknown_history);
                    fork.rebranch();
                    // A copied capture is unfinished history, not an inherited review operation.
                    if state
                        .history
                        .raw_items()
                        .iter()
                        .any(compact::is_work_notes_request_item)
                    {
                        fork.pending_compaction = state.completion_review.pending_compaction.take();
                        fork.explicit_app_paths =
                            std::mem::take(&mut state.completion_review.explicit_app_paths);
                    }
                    fork.last_work_settings = state.completion_review.last_work_settings.take();
                    state.completion_review = fork;
                    state.pending_continuation = None;
                }

                // If persisting, persist all rollout items as-is (recorder filters)
                if !rollout_items.is_empty() {
                    self.persist_rollout_items(&rollout_items).await;
                }
                self.persist_completion_review().await;

                // Flush after seeding history and any persisted rollout copy.
                self.flush_rollout().await;
            }
        }
        self.state.lock().await.first_start_after_restore = restored;
        self.recover_completion_review().await;
    }

    async fn replace_with_reconstructed_rollout(&self, reconstructed: ReconstructedRollout) {
        let mut state = self.state.lock().await;
        state.replace_history(reconstructed.history);
        if let Some(usage) = reconstructed.token_usage {
            state
                .history
                .set_token_info_with_boundary(Some(usage.info), usage.last_usage_item_count);
            state
                .history
                .set_measured_context(usage.request_context_tokens, usage.source_model);
            state.history.measured_item_tokens = usage.measured_item_tokens;
            state.history.measured_format_delta = usage.measured_format_delta;
            state.history.measured_base_tokens = usage.measured_base_tokens;
            state.history.measured_tool_tokens = usage.measured_tool_tokens;
            state.history.measured_surface = usage.measured_surface;
            state.history.rejected_context = usage.rejected_context;
            state.history.helper_receipt = usage.helper;
            state.history.work_notes_baseline = usage.work_notes_baseline;
            state.set_server_reasoning_included(usage.server_reasoning_included);
        } else {
            state.history.set_token_info_with_boundary(None, 0);
            state.set_server_reasoning_included(false);
        }
        state
            .history
            .set_reference_context_item(reconstructed.reference_context_item.clone());
        state.previous_turn_settings = reconstructed.previous_turn_settings;
        state.pending_continuation = reconstructed.pending_continuation;
        state.completion_review = reconstructed
            .completion_review
            .unwrap_or_else(CompletionReviewState::for_unknown_history);
        state.initial_context_seeded = reconstructed.reference_context_item.is_some();
    }

    pub(crate) async fn update_settings(
        &self,
        sub_id: &str,
        updates: SessionSettingsUpdate,
    ) -> ConstraintResult<()> {
        self.apply_settings_update(sub_id, updates)
            .await
            .map(|_| ())
    }

    pub(crate) async fn apply_settings_update(
        &self,
        sub_id: &str,
        updates: SessionSettingsUpdate,
    ) -> ConstraintResult<SessionConfiguration> {
        let (mut updated, refresh_base_instructions) = {
            let state = self.state.lock().await;
            let current = state.session_configuration.clone();
            let updated = match current.apply(&updates) {
                Ok(updated) => updated,
                Err(err) => {
                    warn!("rejected session settings update: {err}");
                    return Err(err);
                }
            };
            let refresh_base_instructions = base_instruction_settings_changed(&current, &updated);
            (updated, refresh_base_instructions)
        };

        let read_only_temp_warnings = updated.initialize_read_only_temp_roots();
        if refresh_base_instructions {
            let per_turn_config = Self::build_per_turn_config(&updated);
            let model = updated.collaboration_mode.model().to_string();
            let model_info = self
                .services
                .models_manager
                .get_model_info(model.as_str(), &per_turn_config)
                .await;
            let final_instruction_override = self
                .services
                .models_manager
                .get_final_instruction_override(model.as_str(), &per_turn_config)
                .await;
            updated.base_instructions = resolve_current_base_instructions(
                &per_turn_config,
                &model_info,
                final_instruction_override.as_deref(),
            );
            updated.uses_catalog_base_instructions =
                per_turn_config.base_instructions.is_none() && final_instruction_override.is_none();
        }

        self.state.lock().await.session_configuration = updated.clone();
        for message in read_only_temp_warnings {
            self.send_event_raw(Event {
                id: sub_id.to_owned(),
                msg: EventMsg::Warning(WarningEvent { message }),
            })
            .await;
        }
        Ok(updated)
    }

    async fn get_config(&self) -> std::sync::Arc<Config> {
        let state = self.state.lock().await;
        state
            .session_configuration
            .original_config_do_not_use
            .clone()
    }
    fn build_environment_update_item(
        &self,
        previous: &TurnContextItem,
        next: &TurnContext,
    ) -> Option<ResponseItem> {
        if previous.cwd == next.cwd {
            return None;
        }

        Some(ResponseItem::from(EnvironmentContext::new(
            Some(next.cwd.clone()),
            self.user_shell().as_ref().clone(),
        )))
    }

    fn permissions_settings_changed(previous: &TurnContextItem, next: &TurnContext) -> bool {
        previous.sandbox_policy != next.sandbox_policy
            || previous.approval_policy != next.approval_policy
    }

    fn render_permissions(&self, context: &TurnContext) -> DeveloperInstructions {
        DeveloperInstructions::from_policy_with_read_only_tmpdir(
            &context.sandbox_policy,
            context.approval_policy,
            self.services.exec_policy.current().as_ref(),
            &context.cwd,
            context.implicit_read_only_tmpdir.as_ref(),
        )
    }

    fn build_permissions_update_item(
        &self,
        previous: &TurnContextItem,
        next: &TurnContext,
        history: &[ResponseItem],
    ) -> Option<ResponseItem> {
        // A restored read-only policy can have identical effective roots but different grant origins.
        if !Self::permissions_settings_changed(previous, next)
            && !matches!(&next.sandbox_policy, SandboxPolicy::ReadOnly { temp_writable_roots } if !temp_writable_roots.is_empty())
        {
            return None;
        }
        let next = self.render_permissions(next);
        // Render only the new policy: the old launch environment may no longer exist.
        let previous = history.iter().rev().find_map(|item| {
            let ResponseItem::Message { role, content, .. } = item else {
                return None;
            };
            match content.as_slice() {
                [ContentItem::InputText { text }]
                    if role == "developer" && text.starts_with("<permissions instructions>\n") =>
                {
                    Some(text)
                }
                _ => None,
            }
        });
        let text = next.into_text();
        (previous != Some(&text)).then(|| DeveloperInstructions::new(text).into())
    }

    fn build_developer_instructions_update_item(
        previous: &TurnContextItem,
        next: &TurnContext,
    ) -> Option<ResponseItem> {
        if previous.developer_instructions == next.developer_instructions {
            return None;
        }

        next.developer_instructions
            .as_ref()
            .map(|instructions| DeveloperInstructions::new(instructions.clone()).into())
    }

    fn build_user_instructions_update_item(
        previous: &TurnContextItem,
        next: &TurnContext,
    ) -> Option<ResponseItem> {
        if previous.user_instructions == next.user_instructions {
            return None;
        }

        next.user_instructions.as_ref().map(|instructions| {
            UserInstructions {
                text: instructions.clone(),
                directory: next.cwd.to_string_lossy().into_owned(),
            }
            .into()
        })
    }

    fn build_collaboration_mode_update_item(
        &self,
        previous: &TurnContextItem,
        next: &TurnContext,
    ) -> Option<ResponseItem> {
        let previous_collaboration_mode = previous.collaboration_mode.as_ref()?;
        if previous_collaboration_mode != &next.collaboration_mode {
            // If the next mode has empty developer instructions, this returns None and we emit no
            // update, so prior collaboration instructions remain in the prompt history.
            Some(DeveloperInstructions::from_collaboration_mode(&next.collaboration_mode)?.into())
        } else {
            None
        }
    }

    fn build_model_instructions_update_item(
        &self,
        previous: &TurnContextItem,
        previous_turn_settings: Option<&PreviousTurnSettings>,
        next: &TurnContext,
    ) -> Option<ResponseItem> {
        let previous_model = previous_turn_settings
            .map(|settings| settings.model.as_str())
            .unwrap_or(previous.model.as_str());
        if previous_model == next.model_info.slug {
            return None;
        }

        let model_instructions = next.effective_model_instructions();
        if model_instructions.is_empty() {
            return None;
        }

        Some(DeveloperInstructions::model_switch_message(model_instructions).into())
    }

    fn build_settings_update_items(
        &self,
        previous_context: &TurnContextItem,
        previous_turn_settings: Option<&PreviousTurnSettings>,
        current_context: &TurnContext,
        history: &[ResponseItem],
    ) -> Vec<ResponseItem> {
        let mut update_items = Vec::new();
        if let Some(env_item) =
            self.build_environment_update_item(previous_context, current_context)
        {
            update_items.push(env_item);
        }
        if let Some(model_instructions_item) = self.build_model_instructions_update_item(
            previous_context,
            previous_turn_settings,
            current_context,
        ) {
            update_items.push(model_instructions_item);
        }
        if let Some(permissions_item) =
            self.build_permissions_update_item(previous_context, current_context, history)
        {
            update_items.push(permissions_item);
        }
        if let Some(developer_instructions_item) =
            Self::build_developer_instructions_update_item(previous_context, current_context)
        {
            update_items.push(developer_instructions_item);
        }
        if let Some(collaboration_mode_item) =
            self.build_collaboration_mode_update_item(previous_context, current_context)
        {
            update_items.push(collaboration_mode_item);
        }
        if let Some(user_instructions_item) =
            Self::build_user_instructions_update_item(previous_context, current_context)
        {
            update_items.push(user_instructions_item);
        }
        update_items
    }

    async fn build_full_context_with_model_switch_if_needed(
        &self,
        previous_context: &TurnContextItem,
        previous_turn_settings: Option<&PreviousTurnSettings>,
        current_context: &TurnContext,
    ) -> Vec<ResponseItem> {
        let mut update_items = self.build_initial_context(current_context).await;
        if let Some(model_instructions_item) = self.build_model_instructions_update_item(
            previous_context,
            previous_turn_settings,
            current_context,
        ) {
            update_items.insert(0, model_instructions_item);
        }
        update_items
    }

    /// Persist the event to rollout and send it to clients.
    pub(crate) async fn send_event(&self, turn_context: &TurnContext, mut msg: EventMsg) {
        if let EventMsg::TurnStarted(start) = &mut msg {
            let mut state = self.state.lock().await;
            if std::mem::take(&mut state.first_start_after_restore) {
                start.restored_token_usage = state
                    .history
                    .token_info()
                    .map(|info| info.total_token_usage);
            }
        }
        let show_raw_agent_reasoning = self.show_raw_agent_reasoning();
        let legacy_events = msg.as_legacy_events(show_raw_agent_reasoning);
        let event = Event {
            id: turn_context.sub_id.clone(),
            msg,
        };
        self.send_event_raw(event).await;

        for legacy in legacy_events {
            let legacy_event = Event {
                id: turn_context.sub_id.clone(),
                msg: legacy,
            };
            self.send_event_raw(legacy_event).await;
        }
    }

    /// Send an event to clients without recording it in this session's rollout.
    ///
    /// Use this for events whose canonical persistence belongs to another
    /// session, such as forwarded delegate events.
    pub(crate) async fn send_event_transient(&self, turn_context: &TurnContext, msg: EventMsg) {
        self.send_event_transient_with_id(turn_context.sub_id.clone(), msg)
            .await;
    }

    /// Send an event to clients without recording it in this session's rollout,
    /// preserving the caller-provided event id.
    pub(crate) async fn send_event_transient_with_id(&self, id: String, msg: EventMsg) {
        let show_raw_agent_reasoning = self.show_raw_agent_reasoning();
        let legacy_events = msg.as_legacy_events(show_raw_agent_reasoning);
        let event = Event {
            id: id.clone(),
            msg,
        };
        self.send_event_raw_transient(event).await;

        for legacy in legacy_events {
            let legacy_event = Event {
                id: id.clone(),
                msg: legacy,
            };
            self.send_event_raw_transient(legacy_event).await;
        }
    }

    pub(crate) async fn send_event_raw(&self, event: Event) {
        // Persist the event into rollout (recorder filters as needed)
        let rollout_items = vec![RolloutItem::EventMsg(event.msg.clone())];
        self.persist_rollout_items(&rollout_items).await;
        self.dispatch_event_raw(event).await;
    }

    /// Persist the event to the rollout file, flush it, and only then deliver it to clients.
    ///
    /// Most events can be delivered immediately after queueing the rollout write, but some
    /// clients (e.g. app-server thread/rollback) re-read the rollout file synchronously on
    /// receipt of the event and depend on the marker already being visible on disk.
    pub(crate) async fn send_event_raw_flushed(&self, event: Event) {
        self.persist_rollout_items(&[RolloutItem::EventMsg(event.msg.clone())])
            .await;
        self.flush_rollout().await;
        self.dispatch_event_raw(event).await;
    }

    async fn send_event_raw_transient(&self, event: Event) {
        self.dispatch_event_raw(event).await;
    }

    async fn dispatch_event_raw(&self, event: Event) {
        // Record the last known agent status.
        if let Some(status) = agent_status_from_event(&event.msg) {
            self.agent_status.send_replace(status);
        }
        if let Err(e) = self.tx_event.send(event).await {
            debug!("dropping event because channel is closed: {e}");
        }
    }

    pub(crate) async fn emit_turn_item_started(&self, turn_context: &TurnContext, item: &TurnItem) {
        self.send_event(
            turn_context,
            EventMsg::ItemStarted(ItemStartedEvent {
                thread_id: self.conversation_id,
                turn_id: turn_context.sub_id.clone(),
                item: item.clone(),
            }),
        )
        .await;
    }

    pub(crate) async fn emit_turn_item_completed(
        &self,
        turn_context: &TurnContext,
        item: TurnItem,
    ) {
        self.send_event(
            turn_context,
            EventMsg::ItemCompleted(ItemCompletedEvent {
                thread_id: self.conversation_id,
                turn_id: turn_context.sub_id.clone(),
                item,
            }),
        )
        .await;
    }

    pub(crate) async fn emit_progress_trace(
        &self,
        turn_context: &TurnContext,
        category: ProgressTraceCategory,
        state: ProgressTraceState,
        label: Option<String>,
        source: Option<&str>,
    ) {
        self.send_event(
            turn_context,
            EventMsg::ProgressTrace(ProgressTraceEvent {
                thread_id: self.conversation_id,
                turn_id: turn_context.sub_id.clone(),
                category,
                state,
                label,
                source: source.map(str::to_string),
            }),
        )
        .await;
    }

    /// Adds an execpolicy amendment to both the in-memory and on-disk policies so future
    /// commands can use the newly approved prefix.
    pub(crate) async fn persist_execpolicy_amendment(
        &self,
        amendment: &ExecPolicyAmendment,
    ) -> Result<(), ExecPolicyUpdateError> {
        let codex_home = self
            .state
            .lock()
            .await
            .session_configuration
            .codex_home()
            .clone();

        self.services
            .exec_policy
            .append_amendment_and_update(&codex_home, amendment)
            .await?;

        Ok(())
    }

    async fn turn_context_for_sub_id(&self, sub_id: &str) -> Option<Arc<TurnContext>> {
        let active = self.active_turn.lock().await;
        active
            .as_ref()
            .and_then(|turn| turn.tasks.get(sub_id))
            .map(|task| Arc::clone(&task.turn_context))
    }

    pub(crate) async fn turn_state_for_sub_id(
        &self,
        sub_id: &str,
    ) -> Option<Arc<Mutex<TurnState>>> {
        let active = self.active_turn.lock().await;
        let active_turn = active.as_ref()?;
        if active_turn.tasks.contains_key(sub_id) {
            Some(Arc::clone(&active_turn.turn_state))
        } else {
            None
        }
    }

    async fn active_turn_context_and_cancellation_token(
        &self,
    ) -> Option<(Arc<TurnContext>, CancellationToken)> {
        let active = self.active_turn.lock().await;
        let (_, task) = active.as_ref()?.tasks.first()?;
        Some((
            Arc::clone(&task.turn_context),
            task.cancellation_token.child_token(),
        ))
    }

    pub(crate) async fn record_execpolicy_amendment_message(
        &self,
        sub_id: &str,
        amendment: &ExecPolicyAmendment,
    ) {
        let Some(prefixes) = format_allow_prefixes(vec![amendment.command.clone()]) else {
            warn!("execpolicy amendment for {sub_id} had no command prefix");
            return;
        };
        let text = format!("Approved command prefix saved:\n{prefixes}");
        let message: ResponseItem = DeveloperInstructions::new(text.clone()).into();

        if let Some(turn_context) = self.turn_context_for_sub_id(sub_id).await {
            self.record_conversation_items(&turn_context, std::slice::from_ref(&message))
                .await;
            return;
        }

        if self
            .inject_response_items(vec![ResponseInputItem::Message {
                role: "developer".to_string(),
                content: vec![ContentItem::InputText { text }],
            }])
            .await
            .is_err()
        {
            warn!("no active turn found to record execpolicy amendment message for {sub_id}");
        }
    }

    /// Emit an exec approval request event and await the user's decision.
    ///
    /// The request is keyed by `sub_id`/`call_id` so matching responses are delivered
    /// to the correct in-flight turn. If the task is aborted, this returns the
    /// default `ReviewDecision` (`Denied`).
    #[allow(clippy::too_many_arguments)]
    pub async fn request_command_approval(
        &self,
        turn_context: &TurnContext,
        call_id: String,
        command: Vec<String>,
        cwd: PathBuf,
        reason: Option<String>,
        proposed_execpolicy_amendment: Option<ExecPolicyAmendment>,
    ) -> ReviewDecision {
        let sub_id = turn_context.sub_id.clone();
        // Add the tx_approve callback to the map before sending the request.
        let (tx_approve, rx_approve) = oneshot::channel();
        let event_id = sub_id.clone();
        let prev_entry = {
            let mut active = self.active_turn.lock().await;
            match active.as_mut() {
                Some(at) => {
                    let mut ts = at.turn_state.lock().await;
                    ts.insert_pending_approval(sub_id, tx_approve)
                }
                None => None,
            }
        };
        if prev_entry.is_some() {
            warn!("Overwriting existing pending approval for sub_id: {event_id}");
        }

        let parsed_cmd = parse_command(&command);
        let event = EventMsg::ExecApprovalRequest(ExecApprovalRequestEvent {
            call_id,
            turn_id: turn_context.sub_id.clone(),
            command,
            cwd,
            reason,
            proposed_execpolicy_amendment,
            parsed_cmd,
        });
        self.send_event(turn_context, event).await;
        rx_approve.await.unwrap_or_default()
    }

    pub async fn request_patch_approval(
        &self,
        turn_context: &TurnContext,
        call_id: String,
        changes: HashMap<PathBuf, FileChange>,
        reason: Option<String>,
        grant_root: Option<PathBuf>,
    ) -> oneshot::Receiver<ReviewDecision> {
        let sub_id = turn_context.sub_id.clone();
        // Add the tx_approve callback to the map before sending the request.
        let (tx_approve, rx_approve) = oneshot::channel();
        let event_id = sub_id.clone();
        let prev_entry = {
            let mut active = self.active_turn.lock().await;
            match active.as_mut() {
                Some(at) => {
                    let mut ts = at.turn_state.lock().await;
                    ts.insert_pending_approval(sub_id, tx_approve)
                }
                None => None,
            }
        };
        if prev_entry.is_some() {
            warn!("Overwriting existing pending approval for sub_id: {event_id}");
        }

        let event = EventMsg::ApplyPatchApprovalRequest(ApplyPatchApprovalRequestEvent {
            call_id,
            turn_id: turn_context.sub_id.clone(),
            changes,
            reason,
            grant_root,
        });
        self.send_event(turn_context, event).await;
        rx_approve
    }

    pub async fn request_user_input(
        &self,
        turn_context: &TurnContext,
        call_id: String,
        args: RequestUserInputArgs,
    ) -> Option<RequestUserInputResponse> {
        let sub_id = turn_context.sub_id.clone();
        let (tx_response, rx_response) = oneshot::channel();
        let event_id = sub_id.clone();
        let prev_entry = {
            let mut active = self.active_turn.lock().await;
            match active.as_mut() {
                Some(at) => {
                    let mut ts = at.turn_state.lock().await;
                    ts.insert_pending_user_input(sub_id, tx_response)
                }
                None => None,
            }
        };
        if prev_entry.is_some() {
            warn!("Overwriting existing pending user input for sub_id: {event_id}");
        }

        let event = EventMsg::RequestUserInput(RequestUserInputEvent {
            call_id,
            turn_id: turn_context.sub_id.clone(),
            questions: args.questions,
        });
        self.emit_progress_trace(
            turn_context,
            ProgressTraceCategory::Waiting,
            ProgressTraceState::Started,
            Some("Waiting for user input".to_string()),
            Some("request_user_input"),
        )
        .await;
        self.send_event(turn_context, event).await;
        let response = rx_response.await.ok();
        self.emit_progress_trace(
            turn_context,
            ProgressTraceCategory::Waiting,
            ProgressTraceState::Completed,
            None,
            Some("request_user_input"),
        )
        .await;
        response
    }

    pub async fn notify_user_input_response(
        &self,
        sub_id: &str,
        response: RequestUserInputResponse,
    ) {
        let entry = {
            let mut active = self.active_turn.lock().await;
            match active.as_mut() {
                Some(at) => {
                    let mut ts = at.turn_state.lock().await;
                    ts.remove_pending_user_input(sub_id)
                }
                None => None,
            }
        };
        match entry {
            Some(tx_response) => {
                self.mark_completion_review_clarification_unavailable(sub_id)
                    .await;
                tx_response.send(response).ok();
            }
            None => {
                warn!("No pending user input found for sub_id: {sub_id}");
            }
        }
    }

    pub async fn notify_dynamic_tool_response(&self, call_id: &str, response: DynamicToolResponse) {
        let entry = {
            let mut active = self.active_turn.lock().await;
            match active.as_mut() {
                Some(at) => {
                    let mut ts = at.turn_state.lock().await;
                    ts.remove_pending_dynamic_tool(call_id)
                }
                None => None,
            }
        };
        match entry {
            Some(tx_response) => {
                tx_response.send(response).ok();
            }
            None => {
                warn!("No pending dynamic tool call found for call_id: {call_id}");
            }
        }
    }

    pub async fn notify_approval(&self, sub_id: &str, decision: ReviewDecision) {
        let entry = {
            let mut active = self.active_turn.lock().await;
            match active.as_mut() {
                Some(at) => {
                    let mut ts = at.turn_state.lock().await;
                    ts.remove_pending_approval(sub_id)
                }
                None => None,
            }
        };
        match entry {
            Some(tx_approve) => {
                tx_approve.send(decision).ok();
            }
            None => {
                warn!("No pending approval found for sub_id: {sub_id}");
            }
        }
    }

    /// Records input items: always append to conversation history and
    /// persist these response items to rollout.
    pub(crate) async fn record_conversation_items(
        &self,
        turn_context: &TurnContext,
        items: &[ResponseItem],
    ) {
        self.record_into_history(items, turn_context).await;
        self.persist_rollout_response_items(items, turn_context.truncation_policy)
            .await;
        self.send_raw_response_items(turn_context, items).await;
    }

    /// Append ResponseItems to the in-memory conversation history only.
    pub(crate) async fn record_into_history(
        &self,
        items: &[ResponseItem],
        turn_context: &TurnContext,
    ) {
        let mut state = self.state.lock().await;
        state.record_items(items.iter(), turn_context.truncation_policy);
    }

    pub(crate) async fn maybe_pause_on_server_model_mismatch(
        self: &Arc<Self>,
        turn_context: &Arc<TurnContext>,
        server_model: String,
    ) -> bool {
        let requested_model = turn_context.model_info.slug.clone();
        if server_model.eq_ignore_ascii_case(&requested_model) {
            info!("server reported model {server_model} (matches requested model)");
            return false;
        }

        warn!("server reported model {server_model} while requested model was {requested_model}");

        self.send_event(
            turn_context,
            EventMsg::ModelReroute(ModelRerouteEvent {
                from_model: requested_model.clone(),
                to_model: server_model.clone(),
                reason: ModelRerouteReason::ServerSelectedDifferentModel,
            }),
        )
        .await;

        self.send_event(
            turn_context,
            EventMsg::Warning(WarningEvent {
                message: server_model_mismatch_warning(&requested_model, &server_model),
            }),
        )
        .await;
        self.pause_current_task_from_self(
            turn_context,
            TurnPauseReason::ServerSelectedDifferentModel,
            Some(requested_model),
        )
        .await;
        true
    }

    pub(crate) async fn emit_model_verification(
        self: &Arc<Self>,
        turn_context: &Arc<TurnContext>,
        verifications: Vec<ModelVerification>,
    ) {
        self.send_event(
            turn_context,
            EventMsg::ModelVerification(ModelVerificationEvent { verifications }),
        )
        .await;
    }

    pub(crate) async fn record_model_warning(&self, message: impl Into<String>, ctx: &TurnContext) {
        self.services
            .otel_manager
            .counter("codex.model_warning", 1, &[]);
        let item = ResponseItem::Message {
            encrypted_content: None,
            status: None,
            id: None,
            role: "developer".to_string(),
            content: vec![ContentItem::InputText {
                text: format!("Warning: {}", message.into()),
            }],
            end_turn: None,
            phase: None,
        };

        self.record_conversation_items(ctx, &[item]).await;
    }

    pub(crate) async fn replace_history(&self, items: Vec<ResponseItem>) {
        let mut state = self.state.lock().await;
        state.replace_history(items);
        drop(state);
        self.invalidate_completion_review_history().await;
    }

    pub(crate) async fn replace_compacted_history(
        &self,
        turn_context: &TurnContext,
        items: Vec<ResponseItem>,
        reference_context_item: Option<TurnContextItem>,
        message: String,
    ) {
        let replacement_history = Some(items.clone());
        // Order the new epoch's marker with snapshots that carry old frame anchors.
        let review_installation = self.completion_review_installation.lock().await;
        let checkpoint = {
            let mut state = self.state.lock().await;
            let base = state.base_instructions_for_turn(turn_context);
            state.replace_history(items);
            state
                .history
                .reestimate_usage(&base, turn_context.model_context_window());
            state.set_server_reasoning_included(true);
            state.completion_review.forget_compaction_source();
            state.completion_review.awaiting_compact_followup = true;
            state
                .history
                .set_reference_context_item(reference_context_item.clone());
            state.initial_context_seeded = reference_context_item.is_some();
            state.token_info().map(|usage| {
                Box::new(CompactionCheckpoint {
                    usage,
                    injected_context: reference_context_item.clone(),
                })
            })
        };

        let mut rollout_items = vec![RolloutItem::Compacted(CompactedItem {
            message,
            replacement_history,
            checkpoint,
        })];
        if let Some(reference_context_item) = reference_context_item {
            rollout_items.push(RolloutItem::TurnContext(reference_context_item));
        }
        self.persist_rollout_items(&rollout_items).await;
        drop(review_installation);
        self.services.model_client.mark_cache_trace_compaction();
        self.persist_token_usage_context().await;
        self.send_token_count_event(turn_context).await;
    }

    #[cfg(test)]
    pub(crate) async fn reference_context_item(&self) -> Option<TurnContextItem> {
        let state = self.state.lock().await;
        state.history.reference_context_item()
    }

    #[cfg(test)]
    pub(crate) async fn previous_turn_settings(&self) -> Option<PreviousTurnSettings> {
        let state = self.state.lock().await;
        state.previous_turn_settings.clone()
    }

    pub(crate) async fn set_previous_turn_settings(
        &self,
        previous_turn_settings: Option<PreviousTurnSettings>,
    ) {
        let mut state = self.state.lock().await;
        state.previous_turn_settings = previous_turn_settings;
    }

    pub(crate) async fn clear_reconstructed_turn_metadata(&self) {
        let mut state = self.state.lock().await;
        state.history.set_reference_context_item(None);
        state.previous_turn_settings = None;
        state.pending_continuation = None;
        state.initial_context_seeded = false;
        drop(state);
        self.invalidate_completion_review_history().await;
    }

    pub(crate) async fn record_context_updates_and_set_reference_context_item(
        &self,
        turn_context: &TurnContext,
    ) {
        let context = self.plan_input_context(turn_context).await;
        self.record_input_context(turn_context, context).await;
    }

    async fn plan_input_context(&self, turn_context: &TurnContext) -> InputContextProjection {
        let state = self.state.lock().await;
        // A replacement already contains the installed destination's context. Diff
        // against its reference, not the model of a user input before compaction.
        let previous_turn_settings = if state.completion_review.awaiting_compact_followup {
            None
        } else {
            state.previous_turn_settings.as_ref()
        };

        let update_items = match state.history.reference_context_item() {
            Some(reference) if reference.collaboration_mode.is_some() => self
                .build_settings_update_items(
                    &reference,
                    previous_turn_settings,
                    turn_context,
                    state.history.raw_items(),
                ),
            Some(reference) => {
                let previous_turn_settings = previous_turn_settings.cloned();
                drop(state);
                self.build_full_context_with_model_switch_if_needed(
                    &reference,
                    previous_turn_settings.as_ref(),
                    turn_context,
                )
                .await
            }
            None => {
                drop(state);
                self.build_initial_context(turn_context).await
            }
        };

        InputContextProjection {
            items: update_items,
            reference: turn_context.to_turn_context_item(),
        }
    }

    async fn record_input_context(
        &self,
        turn_context: &TurnContext,
        context: InputContextProjection,
    ) {
        if !context.items.is_empty() {
            self.record_conversation_items(turn_context, &context.items)
                .await;
        }

        self.persist_rollout_items(&[RolloutItem::TurnContext(context.reference.clone())])
            .await;

        let mut state = self.state.lock().await;
        state.initial_context_seeded = true;
        state
            .history
            .set_reference_context_item(Some(context.reference));
    }

    async fn refresh_continuation_permissions(
        self: &Arc<Self>,
        context: &Arc<TurnContext>,
    ) -> CodexResult<()> {
        let context = Arc::clone(context);
        self.completion_review_transaction(move |session| async move {
            let (mut reference, update) = {
                let state = session.state.lock().await;
                let Some(reference) = state.history.reference_context_item() else {
                    return Ok(());
                };
                let update = session.build_permissions_update_item(
                    &reference,
                    &context,
                    state.history.raw_items(),
                );
                if update.is_none() && !Self::permissions_settings_changed(&reference, &context) {
                    return Ok(());
                }
                (reference, update)
            };
            reference.approval_policy = context.approval_policy;
            reference.sandbox_policy.clone_from(&context.sandbox_policy);
            session
                .install_continuation_context(&context, update.into_iter().collect(), reference)
                .await
        })
        .await?
    }

    /// Without a fresh user admission, commit the messages and reference in one recorder line.
    pub(crate) async fn seed_initial_context_if_needed(
        self: &Arc<Self>,
        context: &Arc<TurnContext>,
    ) -> CodexResult<()> {
        if self.state.lock().await.initial_context_seeded {
            return Ok(());
        }
        let context = Arc::clone(context);
        self.completion_review_transaction(move |session| async move {
            if session.state.lock().await.initial_context_seeded {
                return Ok(());
            }
            let items = session.build_initial_context(&context).await;
            let reference = context.to_turn_context_item();
            session
                .install_continuation_context(&context, items, reference)
                .await
        })
        .await?
    }

    async fn install_continuation_context(
        &self,
        context: &TurnContext,
        items: Vec<ResponseItem>,
        reference: TurnContextItem,
    ) -> CodexResult<()> {
        let recorder = self.services.rollout.lock().await.clone();
        if let Some(recorder) = recorder {
            recorder
                .record_items(&[RolloutItem::ContextSeed {
                    items: items.clone(),
                    reference: reference.clone(),
                }])
                .await?;
            recorder.flush().await?;
        }
        let mut state = self.state.lock().await;
        state.record_items(items.iter(), context.truncation_policy);
        state.history.set_reference_context_item(Some(reference));
        state.initial_context_seeded = true;
        drop(state);
        self.send_raw_response_items(context, &items).await;
        Ok(())
    }

    async fn persist_rollout_response_items(
        &self,
        items: &[ResponseItem],
        policy: crate::truncate::TruncationPolicy,
    ) {
        let mut rollout_items = Vec::with_capacity(items.len());
        for item in items {
            if let ResponseItem::FunctionCallOutput { call_id, .. }
            | ResponseItem::CustomToolCallOutput { call_id, .. } = item
            {
                rollout_items.push(RolloutItem::ToolOutputPolicy {
                    call_id: call_id.clone(),
                    policy: policy.into(),
                });
            }
            rollout_items.push(RolloutItem::ResponseItem(item.clone()));
        }
        self.persist_rollout_items(&rollout_items).await;
    }

    pub(crate) async fn collaboration_mode(&self) -> CollaborationMode {
        self.state
            .lock()
            .await
            .session_configuration
            .collaboration_mode
            .clone()
    }

    async fn send_raw_response_items(&self, turn_context: &TurnContext, items: &[ResponseItem]) {
        for item in items {
            self.send_event(
                turn_context,
                EventMsg::RawResponseItem(RawResponseItemEvent { item: item.clone() }),
            )
            .await;
        }
    }

    pub(crate) async fn build_initial_context(
        &self,
        turn_context: &TurnContext,
    ) -> Vec<ResponseItem> {
        let mut items = Vec::<ResponseItem>::with_capacity(4);
        let shell = self.user_shell();
        items.push(self.render_permissions(turn_context).into());
        if let Some(developer_instructions) = turn_context.developer_instructions.as_deref() {
            items.push(DeveloperInstructions::new(developer_instructions.to_string()).into());
        }
        // Add developer instructions from collaboration_mode if they exist and are non-empty
        if let Some(collab_instructions) =
            DeveloperInstructions::from_collaboration_mode(&turn_context.collaboration_mode)
        {
            items.push(collab_instructions.into());
        }
        if let Some(user_instructions) = turn_context.user_instructions.as_deref() {
            items.push(
                UserInstructions {
                    text: user_instructions.to_string(),
                    directory: turn_context.cwd.to_string_lossy().into_owned(),
                }
                .into(),
            );
        }
        items.push(ResponseItem::from(EnvironmentContext::new(
            Some(turn_context.cwd.clone()),
            shell.as_ref().clone(),
        )));
        items
    }

    pub(crate) async fn persist_rollout_items(&self, items: &[RolloutItem]) {
        let recorder = {
            let guard = self.services.rollout.lock().await;
            guard.clone()
        };
        if let Some(rec) = recorder
            && let Err(e) = rec.record_items(items).await
        {
            error!("failed to record rollout items: {e:#}");
        }
    }

    pub(crate) async fn clone_history(&self) -> ContextManager {
        let state = self.state.lock().await;
        state.clone_history()
    }

    pub(crate) async fn has_work_notes_request(&self) -> bool {
        self.state
            .lock()
            .await
            .history
            .raw_items()
            .iter()
            .rev()
            .any(compact::is_work_notes_request_item)
    }

    pub(crate) async fn prepare_history_for_compaction(
        &self,
        notes: Option<String>,
        frames: &crate::completion_review::ReviewPromptFrames,
    ) -> CodexResult<compact::PreparedCompactionInput> {
        let (history, journal) = {
            let state = self.state.lock().await;
            (
                state.clone_history(),
                state.completion_review.capture_journal().cloned(),
            )
        };
        compact::prepare_history_for_compaction(history, notes, Some(frames), journal.as_ref())
    }

    pub(crate) async fn prompt_history(&self, turn_context: &TurnContext) -> Vec<ResponseItem> {
        let items = {
            let state = self.state.lock().await;
            state.history.raw_items().to_vec()
        };
        ContextManager::prepare_items_for_prompt_with_modalities(
            items,
            &turn_context.model_info.input_modalities,
        )
    }

    pub(crate) async fn record_helper_usage(
        &self,
        context: &TurnContext,
        receipt: ResponseUsage<'_>,
    ) {
        if let Some(usage) = receipt.tokens {
            let mut state = self.state.lock().await;
            if usage.total_tokens > 0 || state.token_info().is_none() {
                state.history.bill_helper(
                    usage,
                    context.model_context_window(),
                    context.usage_source(receipt.endpoint),
                );
            }
            drop(state);
            if usage.total_tokens > 0 {
                self.persist_token_usage_context().await;
            }
        }
        self.send_token_count_event(context).await;
    }

    pub(crate) async fn update_token_usage_info_with_request_context(
        &self,
        turn_context: &TurnContext,
        usage: ResponseUsage<'_>,
        request_context_tokens: i64,
        server_reasoning_included: bool,
        input_item_count: usize,
        prompt: &Prompt,
    ) {
        let token_usage = usage.tokens;
        let record_context = {
            let mut state = self.state.lock().await;
            if let Some(token_usage) = token_usage.filter(|usage| usage.total_tokens > 0) {
                state.update_token_info_from_usage(
                    token_usage,
                    turn_context.model_context_window(),
                    input_item_count,
                );
                state.history.set_measured_context(
                    request_context_tokens,
                    Some(turn_context.model_info.slug.clone()),
                );
                state.history.mark_measured_projection(
                    turn_context.usage_source(usage.endpoint),
                    turn_context.model_info.use_responses_lite,
                    crate::context_manager::HelperProjection {
                        images: turn_context.supports_image_inputs(),
                        structured_outputs: prompt.tools.structured_outputs,
                    },
                    crate::client_common::response_format_tokens(&prompt.output_schema),
                );
                state.history.measured_base_tokens = Some(crate::truncate::approx_token_count(
                    &prompt.base_instructions.text,
                ) as i64);
                state.history.measured_tool_tokens = Some(prompt.tools.tokens());
                state.set_server_reasoning_included(server_reasoning_included);
                true
            } else {
                // Preserve the initial zero-usage UI event without treating it
                // as coverage or replacing a preceding usable baseline.
                if state.token_info().is_none()
                    && let Some(token_usage) = token_usage
                {
                    state.history.set_token_info_with_boundary(
                        TokenUsageInfo::new_or_append(
                            &None,
                            &Some(token_usage.clone()),
                            turn_context.model_context_window(),
                        ),
                        0,
                    );
                }
                state.history.rejected_context.take().is_some()
            }
        };
        if record_context {
            self.persist_token_usage_context().await;
        }
        self.send_token_count_event(turn_context).await;
    }

    async fn persist_token_usage_context(&self) {
        let item = {
            let state = self.state.lock().await;
            state
                .token_info()
                .map(|info| RolloutItem::TokenUsageContext {
                    info,
                    helper: state.history.helper_receipt.clone(),
                    source_model: state.history.usage_source_model().map(str::to_owned),
                    request_context_tokens: state.history.request_context_tokens(),
                    server_reasoning_included: state.server_reasoning_included(),
                    last_usage_item_count: Some(state.history.last_usage_item_count()),
                    measured_item_tokens: state.history.measured_item_tokens,
                    measured_format_delta: state.history.measured_format_delta,
                    measured_base_tokens: state.history.measured_base_tokens,
                    measured_tool_tokens: state.history.measured_tool_tokens,
                    measured_surface: state.history.measured_surface.clone(),
                    rejected_context: state.history.rejected_context.clone(),
                })
        };
        if let Some(item) = item {
            self.persist_rollout_items(&[item]).await;
        }
    }

    pub(crate) async fn recompute_token_usage(&self, turn_context: &TurnContext) {
        let base_instructions = self.get_base_instructions().await;
        {
            let mut state = self.state.lock().await;
            state
                .history
                .reestimate_usage(&base_instructions, turn_context.model_context_window());
            state.set_server_reasoning_included(true);
        }
        self.persist_token_usage_context().await;
        self.send_token_count_event(turn_context).await;
    }

    pub(crate) async fn update_rate_limits(
        &self,
        turn_context: &TurnContext,
        new_rate_limits: RateLimitSnapshot,
    ) {
        {
            let mut state = self.state.lock().await;
            state.set_rate_limits(new_rate_limits);
        }
        self.send_token_count_event(turn_context).await;
    }

    pub(crate) async fn mcp_dependency_prompted(&self) -> HashSet<String> {
        let state = self.state.lock().await;
        state.mcp_dependency_prompted()
    }

    pub(crate) async fn record_mcp_dependency_prompted<I>(&self, names: I)
    where
        I: IntoIterator<Item = String>,
    {
        let mut state = self.state.lock().await;
        state.record_mcp_dependency_prompted(names);
    }

    async fn send_token_count_event(&self, turn_context: &TurnContext) {
        let (info, rate_limits) = {
            let state = self.state.lock().await;
            state.token_info_and_rate_limits()
        };
        let event = EventMsg::TokenCount(TokenCountEvent { info, rate_limits });
        self.send_event(turn_context, event).await;
    }

    pub(crate) async fn record_context_rejection(
        &self,
        turn_context: &TurnContext,
        endpoint: Option<&str>,
    ) {
        if let Some(context_window) = turn_context.model_context_window() {
            self.state
                .lock()
                .await
                .history
                .mark_rejected(turn_context.usage_source(endpoint), context_window);
            self.persist_token_usage_context().await;
        }
    }

    pub(crate) async fn record_response_item_and_emit_turn_item(
        &self,
        turn_context: &TurnContext,
        response_item: ResponseItem,
    ) {
        // Add to conversation history and persist response item to rollout.
        self.record_conversation_items(turn_context, std::slice::from_ref(&response_item))
            .await;

        // Derive a turn item and emit lifecycle events if applicable.
        if let Some(item) = parse_turn_item(&response_item) {
            self.emit_turn_item_started(turn_context, &item).await;
            self.emit_turn_item_completed(turn_context, item).await;
        }
    }

    pub(crate) async fn record_user_prompt_and_emit_turn_item(
        &self,
        turn_context: &TurnContext,
        input: &[UserInput],
        response_item: ResponseItem,
        client_user_message_id: Option<String>,
    ) {
        // Persist the user message to history, but emit the turn item from `UserInput` so
        // UI-only `text_elements` are preserved. `ResponseItem::Message` does not carry
        // those spans, and `record_response_item_and_emit_turn_item` would drop them.
        self.record_conversation_items(turn_context, std::slice::from_ref(&response_item))
            .await;
        self.set_previous_turn_settings(Some(PreviousTurnSettings {
            collaboration_mode: Some(turn_context.collaboration_mode.clone()),
            model: turn_context.model_info.slug.clone(),
        }))
        .await;
        let mut user_message_item = UserMessageItem::new(input);
        user_message_item.client_user_message_id = client_user_message_id;
        let turn_item = TurnItem::UserMessage(user_message_item);
        self.emit_turn_item_started(turn_context, &turn_item).await;
        self.emit_turn_item_completed(turn_context, turn_item).await;
    }

    pub(crate) async fn record_pending_input(
        &self,
        turn_context: &TurnContext,
        pending_input: TurnInput,
    ) {
        match pending_input {
            TurnInput::UserInput {
                content, client_id, ..
            } => {
                let response_item: ResponseItem = ResponseInputItem::from(content.clone()).into();
                self.record_user_prompt_and_emit_turn_item(
                    turn_context,
                    content.as_slice(),
                    response_item,
                    client_id,
                )
                .await;
            }
            TurnInput::ResponseItem(item) => {
                let response_item: ResponseItem = item.into();
                if let Some(TurnItem::UserMessage(user_message)) = parse_turn_item(&response_item) {
                    self.record_user_prompt_and_emit_turn_item(
                        turn_context,
                        user_message.content.as_slice(),
                        response_item,
                        None,
                    )
                    .await;
                } else {
                    self.record_conversation_items(
                        turn_context,
                        std::slice::from_ref(&response_item),
                    )
                    .await;
                }
            }
        }
    }

    pub(crate) async fn notify_background_event(
        &self,
        turn_context: &TurnContext,
        message: impl Into<String>,
    ) {
        let event = EventMsg::BackgroundEvent(BackgroundEventEvent {
            message: message.into(),
        });
        self.send_event(turn_context, event).await;
    }

    pub(crate) async fn notify_stream_error(
        &self,
        turn_context: &TurnContext,
        message: impl Into<String>,
        codex_error: CodexErr,
    ) {
        let additional_details = codex_error.to_string();
        let codex_error_info = CodexErrorInfo::ResponseStreamDisconnected {
            http_status_code: codex_error.http_status_code_value(),
        };
        let event = EventMsg::StreamError(StreamErrorEvent {
            message: message.into(),
            codex_error_info: Some(codex_error_info),
            additional_details: Some(additional_details),
        });
        self.send_event(turn_context, event).await;
    }

    /// Inject additional user input into the currently active regular turn.
    pub async fn steer_input(&self, input: Vec<UserInput>) -> Result<(), SteerInputError> {
        self.steer_input_for_turn(input, None, None)
            .await
            .map(|_| ())
    }

    /// Inject additional user input into the currently active regular turn observed by the caller.
    pub async fn steer_input_for_turn(
        &self,
        input: Vec<UserInput>,
        expected_turn_id: Option<&str>,
        client_user_message_id: Option<String>,
    ) -> Result<String, SteerInputError> {
        if input.is_empty() {
            return Err(SteerInputError::EmptyInput);
        }

        let mut active = self.active_turn.lock().await;
        let Some(active_turn) = active.as_mut() else {
            return Err(SteerInputError::NoActiveTurn(input));
        };

        let Some((_, active_task)) = active_turn.tasks.first() else {
            return Err(SteerInputError::NoActiveTurn(input));
        };
        let active_turn_id = active_task.turn_context.sub_id.clone();

        if let Some(expected_turn_id) = expected_turn_id
            && expected_turn_id != active_turn_id.as_str()
        {
            return Err(SteerInputError::ExpectedTurnMismatch {
                expected: expected_turn_id.to_string(),
                actual: active_turn_id,
            });
        }

        match active_task.kind {
            crate::state::TaskKind::Regular => {}
            crate::state::TaskKind::Review | crate::state::TaskKind::PostTurnCompletionReview => {
                return Err(SteerInputError::ActiveTurnNotSteerable {
                    turn_kind: NonSteerableTurnKind::Review,
                });
            }
            crate::state::TaskKind::Compact => {
                return Err(SteerInputError::ActiveTurnNotSteerable {
                    turn_kind: NonSteerableTurnKind::Compact,
                });
            }
            crate::state::TaskKind::UserShell => {
                return Err(SteerInputError::ActiveTurnNotSteerable {
                    turn_kind: NonSteerableTurnKind::UserShell,
                });
            }
        }

        let mut ts = active_turn.turn_state.lock().await;
        let review_revision = self
            .accept_completion_review_input_with_client_id(
                &input,
                false,
                client_user_message_id.clone(),
                None,
            )
            .await;
        ts.push_pending_input(TurnInput::UserInput {
            content: input,
            client_id: client_user_message_id,
            review_revision,
        });
        Ok(active_turn_id)
    }

    /// Returns the input if there was no task running to inject into
    pub async fn inject_response_items(
        &self,
        input: Vec<ResponseInputItem>,
    ) -> Result<(), Vec<ResponseInputItem>> {
        let mut active = self.active_turn.lock().await;
        match active.as_mut() {
            Some(at) => {
                let mut ts = at.turn_state.lock().await;
                for item in input {
                    ts.push_pending_input(TurnInput::ResponseItem(item));
                }
                Ok(())
            }
            None => Err(input),
        }
    }

    #[cfg(test)]
    pub async fn get_pending_input(&self) -> Vec<TurnInput> {
        let mut active = self.active_turn.lock().await;
        match active.as_mut() {
            Some(at) => {
                let mut ts = at.turn_state.lock().await;
                ts.take_pending_input()
            }
            None => Vec::with_capacity(0),
        }
    }

    pub(crate) async fn take_pending_input_for_turn_state(
        &self,
        turn_state: &Arc<Mutex<TurnState>>,
    ) -> Vec<TurnInput> {
        let mut ts = turn_state.lock().await;
        ts.take_pending_input()
    }

    pub(crate) async fn has_pending_input_for_turn_state(
        &self,
        turn_state: &Arc<Mutex<TurnState>>,
    ) -> bool {
        let ts = turn_state.lock().await;
        ts.has_pending_input()
    }

    pub async fn interrupt_task(self: &Arc<Self>) {
        info!("interrupt received: abort current task, if any");
        self.abort_all_tasks(TurnAbortReason::Interrupted).await;
    }

    pub async fn pause_task(self: &Arc<Self>) {
        info!("pause received: pause current task, if any");
        self.pause_all_tasks(crate::protocol::TurnPauseReason::UserRequested)
            .await;
    }

    async fn take_pending_continuation(&self) -> Result<Option<PendingContinuation>, CodexErr> {
        let mut state = self.state.lock().await;
        if state
            .pending_continuation
            .as_ref()
            .is_some_and(|checkpoint| checkpoint.target == PendingContinuationTarget::Regular)
        {
            state.check_regular_continuation_directory()?;
        }
        Ok(state.pending_continuation.take())
    }

    pub(crate) async fn set_pending_continuation(
        &self,
        pending_continuation: Option<PendingContinuation>,
    ) {
        let mut state = self.state.lock().await;
        state.pending_continuation = pending_continuation;
    }

    pub(crate) async fn clear_pending_continuation(&self) {
        self.set_pending_continuation(None).await;
    }

    pub(crate) async fn pending_pause_reason_for_turn(
        &self,
        turn_id: &str,
    ) -> Option<TurnPauseReason> {
        let state = self.state.lock().await;
        match state.pending_continuation.as_ref() {
            Some(PendingContinuation {
                source: TurnContinuationSource::Paused,
                continued_from_turn_id: Some(paused_turn_id),
                pause_reason,
                ..
            }) if paused_turn_id == turn_id => Some(
                pause_reason
                    .clone()
                    .unwrap_or(TurnPauseReason::UserRequested),
            ),
            Some(_) | None => None,
        }
    }

    async fn prepare_history_for_continuation(&self, remove_interrupted_abort: bool) {
        let mut state = self.state.lock().await;
        let mut items = state.history.raw_items().to_vec();
        let mut changed = false;
        if remove_interrupted_abort {
            changed |= remove_trailing_turn_aborted_marker(&mut items);
        }
        changed |= trim_incomplete_continuation_tail(&mut items);
        if changed {
            state.history.replace_for_continuation(items);
        }
    }

    async fn clean_rollout_for_continuation(self: &Arc<Self>, remove_interrupted_abort: bool) {
        let _ = self
            .completion_review_transaction(move |session| async move {
                session
                    .clean_rollout_for_continuation_locked(remove_interrupted_abort)
                    .await;
            })
            .await;
    }

    async fn clean_rollout_for_continuation_locked(&self, remove_interrupted_abort: bool) {
        self.flush_rollout().await;
        let rollout_path = {
            let guard = self.services.rollout.lock().await;
            guard
                .as_ref()
                .map(|recorder| recorder.rollout_path().to_path_buf())
        };
        let Some(rollout_path) = rollout_path else {
            return;
        };
        if let Err(err) =
            RolloutRecorder::clean_for_continue(&rollout_path, remove_interrupted_abort).await
        {
            warn!("failed to clean rollout before continuation: {err}");
        }
    }

    pub(crate) fn hooks(&self) -> &Hooks {
        &self.services.hooks
    }

    pub(crate) fn user_shell(&self) -> Arc<shell::Shell> {
        Arc::clone(&self.services.user_shell)
    }

    fn show_raw_agent_reasoning(&self) -> bool {
        self.services.show_raw_agent_reasoning
    }
}

fn skills_to_info(
    skills: &[SkillMetadata],
    disabled_paths: &HashSet<PathBuf>,
) -> Vec<ProtocolSkillMetadata> {
    skills
        .iter()
        .map(|skill| ProtocolSkillMetadata {
            name: skill.name.clone(),
            description: skill.description.clone(),
            short_description: skill.short_description.clone(),
            interface: skill
                .interface
                .clone()
                .map(|interface| ProtocolSkillInterface {
                    display_name: interface.display_name,
                    short_description: interface.short_description,
                    icon_small: interface.icon_small,
                    icon_large: interface.icon_large,
                    brand_color: interface.brand_color,
                    default_prompt: interface.default_prompt,
                }),
            dependencies: skill.dependencies.clone().map(|dependencies| {
                ProtocolSkillDependencies {
                    tools: dependencies
                        .tools
                        .into_iter()
                        .map(|tool| ProtocolSkillToolDependency {
                            r#type: tool.r#type,
                            value: tool.value,
                            description: tool.description,
                            transport: tool.transport,
                            command: tool.command,
                            url: tool.url,
                        })
                        .collect(),
                }
            }),
            path: skill.path.clone(),
            scope: skill.scope,
            enabled: !disabled_paths.contains(&skill.path),
        })
        .collect()
}

fn errors_to_info(errors: &[SkillError]) -> Vec<SkillErrorInfo> {
    errors
        .iter()
        .map(|err| SkillErrorInfo {
            path: err.path.clone(),
            message: err.message.clone(),
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests;
