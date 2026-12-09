use super::read_only_temp::ReadOnlyTempRoots;
use super::*;

/// Context for an initialized model agent
///
/// A session has at most 1 running task at a time, and can be interrupted by user input.
pub(crate) struct Session {
    pub(crate) conversation_id: ThreadId,
    pub(super) tx_sub: Sender<QueuedSubmission>,
    pub(super) tx_event: Sender<Event>,
    pub(super) agent_status: watch::Sender<AgentStatus>,
    pub(super) state: Mutex<SessionState>,
    pub(super) title_publication: Mutex<()>,
    pub(crate) automatic_title_cancel: CancellationToken,
    /// The set of enabled features should be invariant for the lifetime of the
    /// session.
    pub(super) features: Features,
    pub(super) pending_mcp_server_refresh_config: Mutex<Option<McpServerRefreshConfig>>,
    pub(crate) refreshed_mcp_constraints:
        tokio::sync::RwLock<Option<crate::mcp::ServerConstraints>>,
    pub(crate) active_turn: Mutex<Option<ActiveTurn>>,
    pub(crate) compaction_installation: Arc<Mutex<()>>,
    pub(crate) completion_review_installation: Arc<Mutex<()>>,
    pub(crate) task_lifecycle: Mutex<()>,
    pub(crate) services: SessionServices,
    pub(super) next_internal_sub_id: AtomicU64,
}

#[derive(Clone)]
pub(crate) struct SessionConfiguration {
    /// Provider identifier ("openai", "openrouter", ...).
    pub(super) provider_id: String,
    pub(super) provider: ModelProviderInfo,

    pub(super) collaboration_mode: CollaborationMode,
    pub(super) model_reasoning_summary: Option<ReasoningSummaryConfig>,
    pub(super) service_tier: Option<String>,

    /// Developer instructions that supplement the base instructions.
    pub(super) developer_instructions: Option<String>,

    /// Model instructions that are appended to the base instructions.
    pub(super) user_instructions: Option<String>,

    /// Personality preference for the model.
    pub(super) personality: Option<Personality>,

    /// Base instructions for the session.
    pub(super) base_instructions: String,
    pub(super) uses_catalog_base_instructions: bool,

    /// Compact prompt override.
    pub(super) compact_prompt: Option<String>,

    /// When to escalate for approval for execution
    pub(super) approval_policy: Constrained<AskForApproval>,
    /// User-declared policy, without grants materialized for this run.
    pub(super) sandbox_policy: Constrained<SandboxPolicy>,
    /// Effective policy when this run has added temporary roots.
    pub(super) sandbox_policy_with_temp: Option<SandboxPolicy>,
    /// Configured grants, initialized on first entry into read-only mode.
    pub(super) read_only_temp_roots: Option<ReadOnlyTempRoots>,
    pub(super) windows_sandbox_level: WindowsSandboxLevel,

    /// Working directory that should be treated as the *root* of the
    /// session. All relative paths supplied by the model as well as the
    /// execution sandbox are resolved against this directory **instead**
    /// of the process-wide current working directory. CLI front-ends are
    /// expected to expand this to an absolute path before sending the
    /// `ConfigureSession` operation so that the business-logic layer can
    /// operate deterministically.
    pub(super) cwd: PathBuf,
    /// Directory containing all Codex state for this session.
    pub(super) codex_home: PathBuf,
    /// Optional user-facing name for the thread, updated during the session.
    pub(super) thread_name: Option<String>,

    // TODO(pakrym): Remove config from here
    pub(super) original_config_do_not_use: Arc<Config>,
    /// Source of the session (cli, vscode, exec, mcp, ...)
    pub(super) session_source: SessionSource,
    pub(super) dynamic_tools: Vec<DynamicToolSpec>,
}

impl SessionConfiguration {
    pub(super) fn tracks_completion_review(&self) -> bool {
        // Review delegates leave completion-review recovery to their parent.
        !matches!(
            self.session_source,
            SessionSource::SubAgent(SubAgentSource::Review)
        )
    }

    pub(crate) fn codex_home(&self) -> &PathBuf {
        &self.codex_home
    }

    pub(super) fn thread_config_snapshot(&self) -> ThreadConfigSnapshot {
        ThreadConfigSnapshot {
            model: self.collaboration_mode.model().to_string(),
            model_provider_id: self.provider_id.clone(),
            approval_policy: self.approval_policy.value(),
            sandbox_policy: self.effective_sandbox_policy().clone(),
            cwd: self.cwd.clone(),
            reasoning_effort: self.collaboration_mode.reasoning_effort(),
            service_tier: self.service_tier.clone(),
            personality: self.personality,
            session_source: self.session_source.clone(),
        }
    }

    pub(crate) fn apply(&self, updates: &SessionSettingsUpdate) -> ConstraintResult<Self> {
        let mut next_configuration = self.clone();
        if let Some(collaboration_mode) = updates.collaboration_mode.clone() {
            next_configuration.collaboration_mode = collaboration_mode;
        }
        if let Ok((provider_id, provider)) = next_configuration
            .original_config_do_not_use
            .resolve_model_provider_for_model(next_configuration.collaboration_mode.model())
        {
            next_configuration.provider_id = provider_id;
            next_configuration.provider = provider;
        }
        if let Some(summary) = updates.reasoning_summary {
            next_configuration.model_reasoning_summary = summary;
        }
        if let Some(service_tier) = updates.service_tier.clone() {
            next_configuration.service_tier =
                service_tier.map(ServiceTier::normalize_request_value);
        }
        if let Some(personality) = updates.personality {
            next_configuration.personality = personality;
        }
        if let Some(approval_policy) = updates.approval_policy {
            next_configuration.approval_policy.set(approval_policy)?;
        }
        if let Some(sandbox_policy) = &updates.sandbox_policy
            && sandbox_policy != self.sandbox_policy.get()
        {
            next_configuration
                .sandbox_policy
                .set(sandbox_policy.clone())?;
            next_configuration.refresh_sandbox_temp_roots()?;
        }
        if let Some(windows_sandbox_level) = updates.windows_sandbox_level {
            next_configuration.windows_sandbox_level = windows_sandbox_level;
        }
        if let Some(cwd) = updates.cwd.clone() {
            next_configuration.cwd = cwd;
        }
        Ok(next_configuration)
    }

    pub(super) fn effective_sandbox_policy(&self) -> &SandboxPolicy {
        self.sandbox_policy_with_temp
            .as_ref()
            .unwrap_or_else(|| self.sandbox_policy.get())
    }

    fn refresh_sandbox_temp_roots(&mut self) -> ConstraintResult<()> {
        let mut policy = self.sandbox_policy.get().clone();
        policy.add_workspace_write_tmpdir();
        if let Some(roots) = &self.read_only_temp_roots {
            roots.extend_policy(&mut policy);
        }
        self.sandbox_policy_with_temp = if &policy == self.sandbox_policy.get() {
            None
        } else {
            let mut effective = self.sandbox_policy.clone();
            effective.set(policy)?;
            Some(effective.get().clone())
        };
        Ok(())
    }

    pub(super) fn initialize_read_only_temp_roots(&mut self) -> Vec<String> {
        if self.read_only_temp_roots.is_some()
            || !matches!(self.sandbox_policy.get(), SandboxPolicy::ReadOnly { .. })
        {
            return Vec::new();
        }
        let mut effective = self.sandbox_policy.clone();
        let (roots, warnings) = super::read_only_temp::materialize_read_only_temp_writable_roots(
            &mut effective,
            &self.original_config_do_not_use.sandbox_read_only,
        );
        self.sandbox_policy_with_temp =
            (effective.get() != self.sandbox_policy.get()).then(|| effective.get().clone());
        self.read_only_temp_roots = Some(roots);
        warnings
    }
}

#[derive(Default, Clone)]
pub(crate) struct SessionSettingsUpdate {
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) approval_policy: Option<AskForApproval>,
    pub(crate) sandbox_policy: Option<SandboxPolicy>,
    pub(crate) windows_sandbox_level: Option<WindowsSandboxLevel>,
    pub(crate) collaboration_mode: Option<CollaborationMode>,
    pub(crate) reasoning_summary: Option<Option<ReasoningSummaryConfig>>,
    pub(crate) service_tier: Option<Option<String>>,
    pub(crate) final_output_json_schema: Option<Option<Value>>,
    pub(crate) personality: Option<Option<Personality>>,
}

/// Effective, user-selectable settings for a regular invocation. No host handles,
/// discovered instructions or connection state belong in a recovery checkpoint.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct RegularTaskSettings {
    pub(super) mode: CollaborationMode,
    cwd: PathBuf,
    approval: AskForApproval,
    // Continue re-applies the declaration so the active run supplies its own temp roots.
    sandbox: SandboxPolicy,
    windows: WindowsSandboxLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary: Option<ReasoningSummaryConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    personality: Option<Personality>,
    #[serde(skip_serializing_if = "Option::is_none")]
    service_tier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    schema: Option<Value>,
    /// Refer to the exact sampled bytes without copying instructions into every host checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) recorded_base: Option<ThreadId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sampled_controls: Option<SampledControls>,
}

impl RegularTaskSettings {
    pub(super) fn matches_work_receipt(
        &self,
        source: crate::context_manager::UsageSource<'_>,
    ) -> bool {
        self.mode.model() == source.model
            && self.sampled_controls.as_ref().is_none_or(|controls| {
                controls.route.provider == source.provider
                    && controls.owns_endpoint(source.endpoint)
            })
    }

    pub(super) fn for_review_handoff(
        config: &SessionConfiguration,
        mode: CollaborationMode,
    ) -> Self {
        Self {
            mode,
            cwd: config.cwd.clone(),
            approval: config.approval_policy.value(),
            sandbox: config.sandbox_policy.get().clone(),
            windows: config.windows_sandbox_level,
            summary: config.model_reasoning_summary,
            personality: config.personality,
            service_tier: config.service_tier.clone(),
            schema: None,
            recorded_base: None,
            sampled_controls: None,
        }
    }

    pub(super) fn captures_notes(&self) -> bool {
        self.schema.is_none()
    }

    pub(super) fn from_turn(ctx: &TurnContext) -> Self {
        Self {
            mode: ctx.collaboration_mode.clone(),
            cwd: ctx.cwd.clone(),
            approval: ctx.approval_policy,
            sandbox: ctx.config.sandbox_policy.get().clone(),
            windows: ctx.windows_sandbox_level,
            summary: ctx.reasoning_summary,
            personality: ctx.personality,
            service_tier: ctx.service_tier.clone(),
            schema: ctx.final_output_json_schema.clone(),
            recorded_base: None,
            sampled_controls: None,
        }
    }

    pub(super) fn updates(&self, model: Option<String>) -> SessionSettingsUpdate {
        SessionSettingsUpdate {
            cwd: Some(self.cwd.clone()),
            approval_policy: Some(self.approval),
            sandbox_policy: Some(self.sandbox.clone()),
            windows_sandbox_level: Some(self.windows),
            collaboration_mode: Some(self.mode.with_updates(model, None, None)),
            reasoning_summary: Some(self.summary),
            personality: Some(self.personality),
            service_tier: Some(self.service_tier.clone()),
            final_output_json_schema: Some(self.schema.clone()),
        }
    }

    pub(super) fn apply_override(
        &mut self,
        update: &SessionSettingsUpdate,
        declared_sandbox: Option<SandboxPolicy>,
    ) {
        if let Some(mode) = &update.collaboration_mode {
            self.mode.clone_from(mode);
        }
        if let Some(cwd) = &update.cwd {
            self.cwd.clone_from(cwd);
        }
        if let Some(sandbox) = declared_sandbox {
            self.sandbox = sandbox;
        }
        self.approval = update.approval_policy.unwrap_or(self.approval);
        self.windows = update.windows_sandbox_level.unwrap_or(self.windows);
        self.summary = update.reasoning_summary.unwrap_or(self.summary);
        if let Some(personality) = update.personality {
            self.personality = personality;
        }
        if let Some(tier) = &update.service_tier {
            self.service_tier = tier.clone().map(ServiceTier::normalize_request_value);
        }
    }
}
impl Session {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn new(
        mut session_configuration: SessionConfiguration,
        config: Arc<Config>,
        initial_reasoning_summary: ReasoningSummaryConfig,
        auth_manager: Arc<AuthManager>,
        models_manager: Arc<ModelsManager>,
        exec_policy: ExecPolicyManager,
        tx_sub: Sender<QueuedSubmission>,
        tx_event: Sender<Event>,
        agent_status: watch::Sender<AgentStatus>,
        initial_history: InitialHistory,
        session_source: SessionSource,
        skills_manager: Arc<SkillsManager>,
        file_watcher: Arc<FileWatcher>,
        agent_control: AgentControl,
    ) -> anyhow::Result<Arc<Self>> {
        debug!(
            "Configuring session: model={}; provider_id={}; provider={:?}",
            session_configuration.collaboration_mode.model(),
            session_configuration.provider_id,
            session_configuration.provider
        );
        if !session_configuration.cwd.is_absolute() {
            return Err(anyhow::anyhow!(
                "cwd is not absolute: {:?}",
                session_configuration.cwd
            ));
        }

        let forked_from_id = initial_history.forked_from_id();

        let (conversation_id, rollout_params) = match &initial_history {
            InitialHistory::New | InitialHistory::Forked(_) => {
                let conversation_id = ThreadId::default();
                (
                    conversation_id,
                    RolloutRecorderParams::Create {
                        conversation_id,
                        forked_from_id,
                        source: session_source,
                        model_provider_id: session_configuration.provider_id.clone(),
                        base_instructions: BaseInstructions {
                            text: session_configuration.base_instructions.clone(),
                        },
                        catalog_instructions_source: session_configuration
                            .uses_catalog_base_instructions
                            .then(|| codex_protocol::protocol::CatalogInstructionsSource {
                                model: session_configuration.collaboration_mode.model().into(),
                                personality_disabled: session_configuration.personality
                                    == Some(Personality::None),
                            }),
                        dynamic_tools: session_configuration.dynamic_tools.clone(),
                    },
                )
            }
            InitialHistory::Resumed(resumed_history) => (
                resumed_history.conversation_id,
                RolloutRecorderParams::resume(resumed_history.rollout_path.clone()),
            ),
        };
        let mut temp_warnings = Vec::new();
        if let Err(err) = session_configuration.refresh_sandbox_temp_roots() {
            temp_warnings.push(format!("Could not store the workspace TMPDIR root: {err}"));
        }
        temp_warnings.extend(session_configuration.initialize_read_only_temp_roots());
        let state_builder = match &initial_history {
            InitialHistory::Resumed(resumed) => metadata::builder_from_items(
                resumed.history.as_slice(),
                resumed.rollout_path.as_path(),
            ),
            InitialHistory::New | InitialHistory::Forked(_) => None,
        };

        // Kick off independent async setup tasks in parallel to reduce startup latency.
        //
        // - initialize RolloutRecorder with new or resumed session info
        // - perform default shell discovery
        // - load history metadata
        let rollout_fut = async {
            if config.ephemeral {
                Ok::<_, anyhow::Error>((None, None))
            } else {
                let state_db_ctx = state_db::init_for_rollout(&config, None).await;
                let rollout_recorder = RolloutRecorder::new(
                    &config,
                    rollout_params,
                    state_db_ctx.clone(),
                    state_builder.clone(),
                )
                .await?;
                Ok((Some(rollout_recorder), state_db_ctx))
            }
        };

        let history_meta_fut = crate::message_history::history_metadata(&config);
        let auth_manager_clone = Arc::clone(&auth_manager);
        let config_for_mcp = Arc::clone(&config);
        let auth_and_mcp_fut = async move {
            let auth = auth_manager_clone.auth().await;
            let mcp_servers = effective_mcp_servers(&config_for_mcp, auth.as_ref());
            let auth_statuses = compute_auth_statuses(
                mcp_servers.iter(),
                config_for_mcp.mcp_oauth_credentials_store_mode,
            )
            .await;
            (auth, mcp_servers, auth_statuses)
        };

        // Join all independent futures.
        let (
            rollout_recorder_and_state_db,
            (history_log_id, history_entry_count),
            (auth, mcp_servers, auth_statuses),
        ) = tokio::join!(rollout_fut, history_meta_fut, auth_and_mcp_fut);

        let (rollout_recorder, state_db_ctx) = rollout_recorder_and_state_db.map_err(|e| {
            error!("failed to initialize rollout recorder: {e:#}");
            e
        })?;
        let rollout_path = rollout_recorder
            .as_ref()
            .map(|rec| rec.rollout_path.clone());

        let mut post_session_configured_events = Vec::<Event>::new();
        for message in temp_warnings {
            post_session_configured_events.push(Event {
                id: INITIAL_SUBMIT_ID.to_owned(),
                msg: EventMsg::Warning(WarningEvent { message }),
            });
        }

        for usage in config.features.legacy_feature_usages() {
            post_session_configured_events.push(Event {
                id: INITIAL_SUBMIT_ID.to_owned(),
                msg: EventMsg::DeprecationNotice(DeprecationNoticeEvent {
                    summary: usage.summary.clone(),
                    details: usage.details.clone(),
                }),
            });
        }
        if crate::config::uses_deprecated_instructions_file(&config.config_layer_stack) {
            post_session_configured_events.push(Event {
                id: INITIAL_SUBMIT_ID.to_owned(),
                msg: EventMsg::DeprecationNotice(DeprecationNoticeEvent {
                    summary: "`experimental_instructions_file` is deprecated and ignored. Use `model_instructions_file` instead."
                        .to_string(),
                    details: Some(
                        "Move the setting to `model_instructions_file` in config.toml (or under a profile) to load instructions from a file."
                            .to_string(),
                    ),
                }),
            });
        }
        maybe_push_unstable_features_warning(&config, &mut post_session_configured_events);

        let auth = auth.as_ref();
        let auth_mode = auth.map(CodexAuth::auth_mode).map(TelemetryAuthMode::from);
        let otel_manager = OtelManager::new(
            conversation_id,
            session_configuration.collaboration_mode.model(),
            session_configuration.collaboration_mode.model(),
            auth.and_then(CodexAuth::get_account_id),
            auth.and_then(CodexAuth::get_account_email),
            auth_mode,
            config.otel.log_user_prompt,
            terminal::user_agent(),
            session_configuration.session_source.clone(),
        );
        config.features.emit_metrics(&otel_manager);
        otel_manager.counter(
            "codex.thread.started",
            1,
            &[(
                "is_git",
                if get_git_repo_root(&session_configuration.cwd).is_some() {
                    "true"
                } else {
                    "false"
                },
            )],
        );

        otel_manager.conversation_starts(
            session_configuration.provider.name.as_str(),
            session_configuration.collaboration_mode.reasoning_effort(),
            initial_reasoning_summary,
            config.model_context_window,
            config.model_auto_compact_token_limit,
            config.approval_policy.value(),
            session_configuration.effective_sandbox_policy().clone(),
            mcp_servers.keys().map(String::as_str).collect(),
            config.active_profile.clone(),
        );

        let mut default_shell = shell::default_user_shell();
        // Create the mutable state for the Session.
        if config.features.enabled(Feature::ShellSnapshot) {
            ShellSnapshot::start_snapshotting(
                config.codex_home.clone(),
                conversation_id,
                &mut default_shell,
                config.shell_environment_policy.clone(),
                otel_manager.clone(),
            );
        }
        let mut thread_name =
            match session_index::find_thread_name_by_id(&config.codex_home, &conversation_id).await
            {
                Ok(name) => name,
                Err(err) => {
                    warn!("Failed to read session index for thread name: {err}");
                    None
                }
            };
        if thread_name.is_none()
            && let Some(parent_id) = forked_from_id
        {
            let parent_thread_name =
                match session_index::find_thread_name_by_id(&config.codex_home, &parent_id).await {
                    Ok(name) => name,
                    Err(err) => {
                        warn!("Failed to resolve parent thread name for forked session: {err}");
                        None
                    }
                };
            if let Some(parent_thread_name) = parent_thread_name {
                let fork_number = match session_index::next_fork_number_for_parent(
                    &config.codex_home,
                    &parent_id,
                )
                .await
                {
                    Ok(number) => number,
                    Err(err) => {
                        warn!("Failed to compute fork number for derived thread name: {err}");
                        1
                    }
                };
                let derived_name =
                    crate::util::format_fork_thread_name(fork_number, &parent_thread_name);
                if let Some(derived_name) = derived_name {
                    if !config.ephemeral
                        && let Err(err) = session_index::append_thread_name(
                            &config.codex_home,
                            conversation_id,
                            &derived_name,
                            false,
                        )
                        .await
                    {
                        warn!("Failed to write derived fork name to session index: {err}");
                    }
                    thread_name = Some(derived_name);
                }
            }
        }
        session_configuration.thread_name = thread_name.clone();
        let mut state = SessionState::new(session_configuration.clone());
        state.set_is_forked_session(forked_from_id.is_some());

        let services = SessionServices {
            mcp_connection_manager: RwLock::default(),
            mcp_startup_cancellation_token: Mutex::new(CancellationToken::new()),
            unified_exec_manager: UnifiedExecProcessManager::default(),
            output_store: Default::default(),
            analytics_events_client: AnalyticsEventsClient::new(
                Arc::clone(&config),
                Arc::clone(&auth_manager),
            ),
            hooks: Hooks::new(config.as_ref()),
            rollout: Mutex::new(rollout_recorder),
            user_shell: Arc::new(default_shell),
            show_raw_agent_reasoning: config.show_raw_agent_reasoning,
            exec_policy,
            auth_manager: Arc::clone(&auth_manager),
            otel_manager,
            models_manager: Arc::clone(&models_manager),
            tool_approvals: Mutex::new(ApprovalStore::default()),
            skills_manager,
            file_watcher,
            agent_control,
            state_db: state_db_ctx.clone(),
            model_client: ModelClient::new(
                Some(Arc::clone(&auth_manager)),
                conversation_id,
                session_configuration.provider.clone(),
                session_configuration.session_source.clone(),
                config.model_verbosity,
                config.responses_transport,
                config.features.enabled(Feature::EnableRequestCompression),
                config.features.enabled(Feature::RuntimeMetrics),
                Self::build_model_client_beta_features_header(config.as_ref()),
                config.features.enabled(Feature::OutputTokenReplay),
            )
            .with_restored_history(!matches!(initial_history, InitialHistory::New)),
        };

        let sess = Arc::new(Session {
            conversation_id,
            tx_sub,
            tx_event: tx_event.clone(),
            agent_status,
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

        // Dispatch the SessionConfiguredEvent first and then report any errors.
        // If resuming, include converted initial messages in the payload so UIs can render them immediately.
        let initial_messages = initial_history.get_event_msgs();
        let events = std::iter::once(Event {
            id: INITIAL_SUBMIT_ID.to_owned(),
            msg: EventMsg::SessionConfigured(SessionConfiguredEvent {
                session_id: conversation_id,
                forked_from_id,
                thread_name: session_configuration.thread_name.clone(),
                model: session_configuration.collaboration_mode.model().to_string(),
                model_provider_id: session_configuration.provider_id.clone(),
                approval_policy: session_configuration.approval_policy.value(),
                sandbox_policy: session_configuration.effective_sandbox_policy().clone(),
                cwd: session_configuration.cwd.clone(),
                reasoning_effort: session_configuration.collaboration_mode.reasoning_effort(),
                service_tier: session_configuration.service_tier.clone(),
                history_log_id,
                history_entry_count,
                initial_messages,
                rollout_path,
            }),
        })
        .chain(post_session_configured_events.into_iter());
        for event in events {
            sess.send_event_raw(event).await;
        }

        // Start the watcher after SessionConfigured so it cannot emit earlier events.
        sess.start_file_watcher_listener();

        // Construct sandbox_state before initialize() so it can be sent to each
        // MCP server immediately after it becomes ready (avoiding blocking).
        let sandbox_state = SandboxState {
            sandbox_policy: session_configuration.effective_sandbox_policy().clone(),
            codex_linux_sandbox_exe: config.codex_linux_sandbox_exe.clone(),
            sandbox_cwd: session_configuration.cwd.clone(),
        };
        let cancel_token = sess.mcp_startup_cancellation_token().await;

        let mut manager = McpConnectionManager::default();
        manager
            .initialize(
                &mcp_servers,
                config.mcp_oauth_credentials_store_mode,
                auth_statuses.clone(),
                tx_event.clone(),
                cancel_token,
                sandbox_state,
            )
            .await;
        *sess.services.mcp_connection_manager.write().await = Arc::new(manager);

        // record_initial_history can emit events. We record only after the SessionConfiguredEvent is emitted.
        sess.record_initial_history(initial_history).await;

        Ok(sess)
    }
}
