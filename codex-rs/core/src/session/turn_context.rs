use super::*;
use codex_utils_absolute_path::AbsolutePathBuf;
use std::sync::atomic::AtomicBool;

/// The context needed for a single turn of the thread.
#[derive(Debug)]
pub(crate) struct TurnContext {
    pub(crate) sub_id: String,
    pub(crate) config: Arc<Config>,
    pub(crate) auth_manager: Option<Arc<AuthManager>>,
    pub(crate) model_info: ModelInfo,
    pub(crate) otel_manager: OtelManager,
    pub(crate) model_provider_id: String,
    pub(crate) provider: ModelProviderInfo,
    pub(crate) reasoning_effort: Option<ReasoningEffortConfig>,
    pub(crate) reasoning_summary: Option<ReasoningSummaryConfig>,
    pub(crate) verbosity: SampledVerbosity,
    pub(crate) sampled_controls: Option<SampledControls>,
    pub(crate) service_tier: Option<String>,
    pub(crate) session_source: SessionSource,
    /// The session's current working directory. All relative paths provided by
    /// the model as well as sandbox policies are resolved against this path
    /// instead of `std::env::current_dir()`.
    pub(crate) cwd: PathBuf,
    pub(crate) developer_instructions: Option<String>,
    pub(crate) compact_prompt: Option<String>,
    pub(crate) user_instructions: Option<String>,
    pub(crate) collaboration_mode: CollaborationMode,
    pub(crate) personality: Option<Personality>,
    pub(crate) final_instruction_override: Option<String>,
    pub(crate) approval_policy: AskForApproval,
    pub(crate) sandbox_policy: SandboxPolicy,
    pub(super) implicit_read_only_tmpdir: Option<AbsolutePathBuf>,
    pub(crate) windows_sandbox_level: WindowsSandboxLevel,
    pub(crate) shell_environment_policy: ShellEnvironmentPolicy,
    pub(crate) tools_config: ToolsConfig,
    pub(crate) features: Features,
    pub(crate) final_output_json_schema: Option<Value>,
    pub(crate) codex_linux_sandbox_exe: Option<PathBuf>,
    pub(crate) truncation_policy: TruncationPolicy,
    pub(crate) dynamic_tools: Vec<DynamicToolSpec>,
    pub(super) turn_metadata_header: OnceCell<Option<String>>,
    pub(crate) server_model_warning_emitted: AtomicBool,
    pub(crate) model_verification_emitted: AtomicBool,
    pub(crate) exploration: crate::agent::role::ExplorationBudget,
    pub(crate) background_jobs: Mutex<Vec<Arc<crate::unified_exec::jobs::BackgroundJob>>>,
    pub(crate) exec_capture_locators: Mutex<HashMap<String, String>>,
}
impl TurnContext {
    pub(crate) fn current_endpoint(&self) -> Option<String> {
        self.provider
            .configured_endpoint(self.auth_manager.as_ref().and_then(|m| m.auth_mode()))
    }

    pub(crate) fn usage_source<'a>(
        &'a self,
        endpoint: Option<&'a str>,
    ) -> crate::context_manager::UsageSource<'a> {
        crate::context_manager::UsageSource {
            model: &self.model_info.slug,
            provider: &self.model_provider_id,
            endpoint,
        }
    }

    pub(super) fn sampled_controls_at(
        &self,
        endpoint: Option<&str>,
        parallel_tool_calls: bool,
    ) -> Option<SampledControls> {
        let route =
            crate::model_provider_info::CheckpointRoute::new(&self.model_provider_id, endpoint)?;
        let (reasoning, verbosity) = self.controls_at(endpoint);
        Some(SampledControls {
            route,
            reasoning,
            verbosity,
            parallel_tool_calls: Some(parallel_tool_calls),
        })
    }

    pub(crate) fn controls_at(
        &self,
        endpoint: Option<&str>,
    ) -> (SampledReasoning, SampledVerbosity) {
        match self
            .sampled_controls
            .as_ref()
            .filter(|c| c.owns_endpoint(endpoint))
        {
            Some(c) => (c.reasoning, c.verbosity),
            None => (
                SampledReasoning::for_request(
                    &self.model_info,
                    self.reasoning_effort,
                    self.reasoning_summary,
                    self.provider.is_openai(),
                ),
                self.verbosity,
            ),
        }
    }

    pub(crate) fn helper_projection(&self) -> crate::context_manager::HelperProjection {
        crate::context_manager::HelperProjection {
            images: self.supports_image_inputs(),
            structured_outputs: matches!(
                self.tools_config.apply_patch_tool_type,
                Some(codex_protocol::openai_models::ApplyPatchToolType::Freeform)
            ),
        }
    }

    pub(crate) fn supports_image_inputs(&self) -> bool {
        self.model_info
            .input_modalities
            .contains(&codex_protocol::openai_models::InputModality::Image)
    }

    pub(crate) fn to_turn_context_item(&self) -> TurnContextItem {
        TurnContextItem {
            cwd: self.cwd.clone(),
            approval_policy: self.approval_policy,
            sandbox_policy: self.sandbox_policy.clone(),
            model: self.model_info.slug.clone(),
            personality: self.personality,
            collaboration_mode: Some(self.collaboration_mode.clone()),
            effort: self.reasoning_effort,
            summary: self
                .reasoning_summary
                .unwrap_or(self.model_info.default_reasoning_summary),
            user_instructions: self.user_instructions.clone(),
            developer_instructions: self.developer_instructions.clone(),
            final_output_json_schema: self.final_output_json_schema.clone(),
            truncation_policy: Some(self.truncation_policy.into()),
        }
    }

    pub(crate) fn model_context_window(&self) -> Option<i64> {
        let effective_context_window_percent = self.model_info.effective_context_window_percent;
        self.model_info
            .resolved_context_window()
            .map(|context_window| {
                context_window.saturating_mul(effective_context_window_percent) / 100
            })
    }

    pub(crate) fn resolve_path(&self, path: Option<String>) -> PathBuf {
        path.as_ref()
            .map(PathBuf::from)
            .map_or_else(|| self.cwd.clone(), |p| self.cwd.join(p))
    }

    pub(crate) fn compact_prompt(&self) -> &str {
        self.compact_prompt
            .as_deref()
            .unwrap_or(compact::SUMMARIZATION_PROMPT)
    }

    pub(crate) fn effective_model_instructions(&self) -> String {
        ModelsManager::effective_model_instructions(
            &self.model_info,
            self.personality,
            self.final_instruction_override.as_deref(),
        )
    }

    async fn build_turn_metadata_header(&self) -> Option<String> {
        self.turn_metadata_header
            .get_or_init(|| async { build_turn_metadata_header(self.cwd.as_path()).await })
            .await
            .clone()
    }

    pub async fn resolve_turn_metadata_header(&self) -> Option<String> {
        const TURN_METADATA_HEADER_TIMEOUT_MS: u64 = 250;
        match tokio::time::timeout(
            std::time::Duration::from_millis(TURN_METADATA_HEADER_TIMEOUT_MS),
            self.build_turn_metadata_header(),
        )
        .await
        {
            Ok(header) => header,
            Err(_) => {
                warn!("timed out after 250ms while building turn metadata header");
                self.turn_metadata_header.get().cloned().flatten()
            }
        }
    }

    pub fn spawn_turn_metadata_header_task(self: &Arc<Self>) {
        let context = Arc::clone(self);
        tokio::spawn(async move {
            trace!("Spawning turn metadata calculation task");
            context.build_turn_metadata_header().await;
            trace!("Turn metadata calculation task completed");
        });
    }
}

impl Session {
    /// Don't expand the number of mutated arguments on config. We are in the process of getting rid of it.
    pub(crate) fn build_per_turn_config(session_configuration: &SessionConfiguration) -> Config {
        // todo(aibrahim): store this state somewhere else so we don't need to mut config
        let config = session_configuration.original_config_do_not_use.clone();
        let mut per_turn_config = (*config).clone();
        per_turn_config.model_provider_id = session_configuration.provider_id.clone();
        per_turn_config.model_provider = session_configuration.provider.clone();
        per_turn_config.approval_policy = session_configuration.approval_policy.clone();
        per_turn_config.sandbox_policy = session_configuration.sandbox_policy.clone();
        per_turn_config.set_windows_sandbox_level(session_configuration.windows_sandbox_level);
        per_turn_config.model_reasoning_effort =
            session_configuration.collaboration_mode.reasoning_effort();
        per_turn_config.model_reasoning_summary = session_configuration.model_reasoning_summary;
        per_turn_config.service_tier = session_configuration.service_tier.clone();
        per_turn_config.personality = session_configuration.personality;
        per_turn_config.web_search_mode = Some(resolve_web_search_mode_for_turn(
            per_turn_config.web_search_mode,
            session_configuration.provider.is_azure_responses_endpoint(),
            session_configuration.effective_sandbox_policy(),
        ));
        per_turn_config.features = config.features.clone();
        per_turn_config
    }

    pub(crate) async fn effective_fork_config(&self) -> Config {
        let state = self.state.lock().await;
        let session = &state.session_configuration;
        let mut config = Self::build_per_turn_config(session);
        config.cwd = session.cwd.clone();
        config.model = Some(session.collaboration_mode.model().to_owned());
        config
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn make_turn_context(
        auth_manager: Option<Arc<AuthManager>>,
        otel_manager: &OtelManager,
        provider: ModelProviderInfo,
        session_configuration: &SessionConfiguration,
        per_turn_config: Config,
        model_info: ModelInfo,
        final_instruction_override: Option<String>,
        sub_id: String,
    ) -> TurnContext {
        let reasoning_effort = session_configuration.collaboration_mode.reasoning_effort();
        let reasoning_summary = session_configuration.model_reasoning_summary;
        let otel_manager = otel_manager.clone().with_model(
            session_configuration.collaboration_mode.model(),
            model_info.slug.as_str(),
        );
        let session_source = session_configuration.session_source.clone();
        let auth_manager_for_context = auth_manager;
        let provider_for_context = provider;
        let otel_manager_for_context = otel_manager;
        let per_turn_config = Arc::new(per_turn_config);

        let mut tools_config = ToolsConfig::new(&ToolsConfigParams {
            model_info: &model_info,
            features: &per_turn_config.features,
            web_search_mode: per_turn_config.web_search_mode,
        });
        tools_config.bounded_explorer = per_turn_config.bounded_explorer;
        if per_turn_config.ephemeral {
            tools_config.recoverable_exec_output = false;
            tools_config.exec_job_completion = false;
        }

        let cwd = session_configuration.cwd.clone();
        TurnContext {
            sampled_controls: None,
            verbosity: SampledVerbosity::for_request(&model_info, per_turn_config.model_verbosity),
            sub_id,
            config: per_turn_config.clone(),
            auth_manager: auth_manager_for_context,
            model_info: model_info.clone(),
            otel_manager: otel_manager_for_context,
            model_provider_id: session_configuration.provider_id.clone(),
            provider: provider_for_context,
            reasoning_effort,
            reasoning_summary,
            service_tier: session_configuration.service_tier.clone(),
            session_source,
            cwd,
            developer_instructions: session_configuration.developer_instructions.clone(),
            compact_prompt: session_configuration.compact_prompt.clone(),
            user_instructions: session_configuration.user_instructions.clone(),
            collaboration_mode: session_configuration.collaboration_mode.clone(),
            personality: session_configuration.personality,
            final_instruction_override,
            approval_policy: session_configuration.approval_policy.value(),
            sandbox_policy: session_configuration.effective_sandbox_policy().clone(),
            implicit_read_only_tmpdir: session_configuration
                .read_only_temp_roots
                .as_ref()
                .and_then(|roots| roots.tmpdir.clone()),
            windows_sandbox_level: session_configuration.windows_sandbox_level,
            shell_environment_policy: per_turn_config.shell_environment_policy.clone(),
            tools_config,
            features: per_turn_config.features.clone(),
            final_output_json_schema: None,
            codex_linux_sandbox_exe: per_turn_config.codex_linux_sandbox_exe.clone(),
            truncation_policy: model_info.truncation_policy.into(),
            dynamic_tools: session_configuration.dynamic_tools.clone(),
            turn_metadata_header: OnceCell::new(),
            server_model_warning_emitted: AtomicBool::new(false),
            model_verification_emitted: AtomicBool::new(false),
            exploration: Default::default(),
            background_jobs: Default::default(),
            exec_capture_locators: Default::default(),
        }
    }

    pub(crate) async fn new_turn_with_sub_id(
        &self,
        sub_id: String,
        updates: SessionSettingsUpdate,
    ) -> ConstraintResult<Arc<TurnContext>> {
        let final_output_json_schema = updates.final_output_json_schema.clone();
        let session_configuration = match self.apply_settings_update(&sub_id, updates).await {
            Ok(result) => result,
            Err(err) => {
                self.send_event_raw(Event {
                    id: sub_id.clone(),
                    msg: EventMsg::Error(ErrorEvent {
                        message: err.to_string(),
                        codex_error_info: Some(CodexErrorInfo::BadRequest),
                        client_user_message_id: None,
                    }),
                })
                .await;
                return Err(err);
            }
        };

        Ok(self
            .new_turn_from_configuration(
                sub_id,
                session_configuration,
                final_output_json_schema,
                None,
                None,
            )
            .await)
    }

    async fn new_turn_from_configuration(
        &self,
        sub_id: String,
        session_configuration: SessionConfiguration,
        final_output_json_schema: Option<Option<Value>>,
        sampled_base: Option<String>,
        sampled: Option<&RegularTaskSettings>,
    ) -> Arc<TurnContext> {
        let mut per_turn_config = Self::build_per_turn_config(&session_configuration);
        if let Some(base) = sampled_base {
            per_turn_config.base_instructions = Some(base);
        }

        let model_info = self
            .services
            .models_manager
            .get_model_info(
                session_configuration.collaboration_mode.model(),
                &per_turn_config,
            )
            .await;
        let final_instruction_override = self
            .services
            .models_manager
            .get_final_instruction_override(
                session_configuration.collaboration_mode.model(),
                &per_turn_config,
            )
            .await;
        let mut turn_context: TurnContext = Self::make_turn_context(
            Some(Arc::clone(&self.services.auth_manager)),
            &self.services.otel_manager,
            session_configuration.provider.clone(),
            &session_configuration,
            per_turn_config,
            model_info,
            final_instruction_override,
            sub_id,
        );

        if let Some(controls) = sampled.and_then(|s| s.sampled_controls.as_ref())
            && controls.route.provider == turn_context.model_provider_id
        {
            turn_context.sampled_controls = Some(controls.clone());
        }
        if let Some(final_schema) = final_output_json_schema {
            turn_context.final_output_json_schema = final_schema;
        }
        let turn_context = Arc::new(turn_context);
        turn_context.spawn_turn_metadata_header_task();
        turn_context
    }

    pub(crate) async fn new_default_turn(&self) -> Arc<TurnContext> {
        self.new_default_turn_with_sub_id(self.next_internal_sub_id())
            .await
    }

    pub(crate) async fn new_default_turn_with_sub_id(&self, sub_id: String) -> Arc<TurnContext> {
        let session_configuration = {
            let state = self.state.lock().await;
            state.session_configuration.clone()
        };
        self.new_turn_from_configuration(sub_id, session_configuration, None, None, None)
            .await
    }

    /// Project a separately owned request without changing the admitted session's configuration.
    pub(super) async fn turn_context_for_task_settings(
        &self,
        source: &TurnContext,
        settings: &RegularTaskSettings,
    ) -> CodexResult<Arc<TurnContext>> {
        self.project_turn_context(source, settings.updates(None), Some(settings))
            .await
    }

    pub(super) async fn project_turn_context(
        &self,
        source: &TurnContext,
        updates: SessionSettingsUpdate,
        sampled: Option<&RegularTaskSettings>,
    ) -> CodexResult<Arc<TurnContext>> {
        let (mut configuration, base) = {
            let state = self.state.lock().await;
            let base = if let Some(owner) = sampled.and_then(|s| s.recorded_base) {
                let Some((_, text)) = state.recorded_bases.iter().find(|(id, _)| *id == owner)
                else {
                    return Err(CodexErr::Fatal(
                        "Cannot restore checkpoint instructions: the referenced base is missing from the rollout".into(),
                    ));
                };
                Some(text.clone())
            } else {
                None
            };
            (
                state
                    .session_configuration
                    .apply(&updates)
                    .map_err(|err| CodexErr::Fatal(err.to_string()))?,
                base,
            )
        };
        (configuration.provider_id, configuration.provider) = configuration
            .original_config_do_not_use
            .resolve_model_provider_for_model(configuration.collaboration_mode.model())?;
        Ok(self
            .new_turn_from_configuration(
                source.sub_id.clone(),
                configuration,
                updates.final_output_json_schema,
                base,
                sampled,
            )
            .await)
    }

    pub(crate) async fn turn_context_with_model(
        &self,
        source: &TurnContext,
        model: &str,
    ) -> CodexResult<Arc<TurnContext>> {
        let mut settings = RegularTaskSettings::from_turn(source);
        settings.mode = settings
            .mode
            .with_updates(Some(model.to_owned()), None, None);
        self.turn_context_for_task_settings(source, &settings).await
    }
}
