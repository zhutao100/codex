mod compact;
mod continue_task;
pub(crate) mod post_turn_completion_review;
mod regular;
mod review;
mod user_shell;

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::select;
use tokio::sync::Mutex;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use tracing::Instrument;
use tracing::Span;
use tracing::trace;
use tracing::warn;

use crate::AuthManager;
use crate::features::Feature;
use crate::models_manager::manager::ModelsManager;
use crate::protocol::CodexErrorInfo;
use crate::protocol::ErrorEvent;
use crate::protocol::Event;
use crate::protocol::EventMsg;
use crate::protocol::SessionSource;
use crate::protocol::TurnAbortReason;
use crate::protocol::TurnAbortedEvent;
use crate::protocol::TurnCompleteEvent;
use crate::protocol::TurnContinuationSource;
use crate::protocol::TurnPauseReason;
use crate::protocol::TurnPausedEvent;
use crate::protocol::WarningEvent;
use crate::session::ThreadNameSource;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use crate::session_prefix::TURN_ABORTED_OPEN_TAG;
use crate::state::ActiveTurn;
use crate::state::PendingContinuation;
use crate::state::PendingContinuationTarget;
use crate::state::RunningTask;
use crate::state::TaskKind;
use crate::state::TurnInput;
use crate::state::TurnState;
use codex_protocol::config_types::ModeKind;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::RolloutItem;
use codex_protocol::user_input::UserInput;

pub(crate) use compact::CompactTask;
pub(crate) use continue_task::ContinueTask;
pub(crate) use post_turn_completion_review::PostTurnCompletionReviewTask;
pub(crate) use regular::RegularTask;
pub(crate) use review::ReviewDelegateConfigParams;
pub(crate) use review::ReviewDelegateInstructionProfile;
pub(crate) use review::ReviewTask;
pub(crate) use review::configure_review_delegate_config;
pub(crate) use user_shell::UserShellCommandMode;
pub(crate) use user_shell::UserShellCommandTask;
pub(crate) use user_shell::execute_user_shell_command;

const GRACEFULL_INTERRUPTION_TIMEOUT_MS: u64 = 100;
const TURN_ABORTED_INTERRUPTED_GUIDANCE: &str = "The user interrupted the previous turn on purpose. If any tools/commands were aborted, they may have partially executed; verify current state before retrying.";

#[derive(Clone, Debug)]
pub(crate) enum TaskStopReason {
    Abort(TurnAbortReason),
    Pause(TurnPauseReason),
}

struct TakenActiveTasks {
    tasks: Vec<RunningTask>,
    turn_state: Arc<Mutex<TurnState>>,
}

/// Thin wrapper that exposes the parts of [`Session`] task runners need.
#[derive(Clone)]
pub(crate) struct SessionTaskContext {
    session: Arc<Session>,
}

impl SessionTaskContext {
    pub(crate) fn new(session: Arc<Session>) -> Self {
        Self { session }
    }

    pub(crate) fn clone_session(&self) -> Arc<Session> {
        Arc::clone(&self.session)
    }

    pub(crate) fn auth_manager(&self) -> Arc<AuthManager> {
        Arc::clone(&self.session.services.auth_manager)
    }

    pub(crate) fn models_manager(&self) -> Arc<ModelsManager> {
        Arc::clone(&self.session.services.models_manager)
    }
}

/// Async task that drives a [`Session`] turn.
///
/// Implementations encapsulate a specific Codex workflow (regular chat,
/// reviews, ghost snapshots, etc.). Each task instance is owned by a
/// [`Session`] and executed on a background Tokio task. The trait is
/// intentionally small: implementers identify themselves via
/// [`SessionTask::kind`], perform their work in [`SessionTask::run`], and may
/// release resources in [`SessionTask::abort`].
pub(crate) trait SessionTask: Send + Sync + 'static {
    /// Describes the type of work the task performs so the session can
    /// surface it in telemetry and UI.
    fn kind(&self) -> TaskKind;

    /// Executes the task until completion or cancellation.
    ///
    /// Implementations typically stream protocol events using `session` and
    /// `ctx`, returning an optional final agent message when finished. The
    /// provided `cancellation_token` is cancelled when the session requests an
    /// abort; implementers should watch for it and terminate quickly once it
    /// fires. Returning [`Some`] yields a final message that
    /// [`Session::on_task_finished`] will emit to the client.
    fn run(
        self: Arc<Self>,
        session: Arc<SessionTaskContext>,
        ctx: Arc<TurnContext>,
        input: Vec<UserInput>,
        cancellation_token: CancellationToken,
    ) -> impl std::future::Future<Output = Option<String>> + Send;

    /// Gives the task a chance to perform cleanup after an abort.
    ///
    /// The default implementation is a no-op; override this if additional
    /// teardown or notifications are required once
    /// [`Session::abort_all_tasks`] cancels the task.
    fn abort(
        &self,
        session: Arc<SessionTaskContext>,
        ctx: Arc<TurnContext>,
        reason: TaskStopReason,
    ) -> impl std::future::Future<Output = ()> + Send {
        async move {
            let _ = (session, ctx, reason);
        }
    }
}

pub(crate) trait AnySessionTask: Send + Sync + 'static {
    fn kind(&self) -> TaskKind;

    fn run(
        self: Arc<Self>,
        session: Arc<SessionTaskContext>,
        ctx: Arc<TurnContext>,
        input: Vec<UserInput>,
        cancellation_token: CancellationToken,
    ) -> BoxFuture<'static, Option<String>>;

    fn abort<'a>(
        &'a self,
        session: Arc<SessionTaskContext>,
        ctx: Arc<TurnContext>,
        reason: TaskStopReason,
    ) -> BoxFuture<'a, ()>;
}

impl<T> AnySessionTask for T
where
    T: SessionTask,
{
    fn kind(&self) -> TaskKind {
        SessionTask::kind(self)
    }

    fn run(
        self: Arc<Self>,
        session: Arc<SessionTaskContext>,
        ctx: Arc<TurnContext>,
        input: Vec<UserInput>,
        cancellation_token: CancellationToken,
    ) -> BoxFuture<'static, Option<String>> {
        Box::pin(SessionTask::run(
            self,
            session,
            ctx,
            input,
            cancellation_token,
        ))
    }

    fn abort<'a>(
        &'a self,
        session: Arc<SessionTaskContext>,
        ctx: Arc<TurnContext>,
        reason: TaskStopReason,
    ) -> BoxFuture<'a, ()> {
        Box::pin(SessionTask::abort(self, session, ctx, reason))
    }
}

impl Session {
    pub async fn spawn_task<T: SessionTask>(
        self: &Arc<Self>,
        turn_context: Arc<TurnContext>,
        input: Vec<UserInput>,
        task: T,
    ) {
        let work =
            crate::runtime_work::WorkGuard::new(self.conversation_id, &turn_context.sub_id, "task");
        let _lifecycle = self.task_lifecycle.lock().await;
        self.stop_all_tasks_locked(TaskStopReason::Abort(TurnAbortReason::Replaced))
            .await;
        self.spawn_task_locked(turn_context, input, task, work)
            .await;
    }

    /// Caller owns `task_lifecycle` from idle/replacement selection through registration.
    pub(crate) async fn spawn_task_locked<T: SessionTask>(
        self: &Arc<Self>,
        turn_context: Arc<TurnContext>,
        input: Vec<UserInput>,
        task: T,
        work: crate::runtime_work::WorkGuard,
    ) {
        let task: Arc<dyn AnySessionTask> = Arc::new(task);
        let task_kind = task.kind();
        if !matches!(task_kind, TaskKind::Regular | TaskKind::Compact)
            && let Err(error) = self.seed_initial_context_if_needed(&turn_context).await
        {
            self.send_event(&turn_context, EventMsg::Error(error.to_error_event(None)))
                .await;
            return;
        }
        let review_input_revision = if task_kind == TaskKind::Regular && !input.is_empty() {
            self.accept_completion_review_input(&input, true, Some(&turn_context))
                .await
        } else {
            None
        };
        let cancellation_token = CancellationToken::new();
        let done = Arc::new(Notify::new());
        let (registered_tx, registered_rx) = tokio::sync::oneshot::channel::<()>();

        let done_clone = Arc::clone(&done);
        let handle = {
            let session_ctx = Arc::new(SessionTaskContext::new(Arc::clone(self)));
            let ctx = Arc::clone(&turn_context);
            let task_for_run = Arc::clone(&task);
            let task_cancellation_token = cancellation_token.child_token();
            let session_span = Span::current();
            tokio::spawn(
                async move {
                    let _work = work;
                    let _ = registered_rx.await;
                    let ctx_for_finish = Arc::clone(&ctx);
                    let last_agent_message = task_for_run
                        .run(
                            Arc::clone(&session_ctx),
                            ctx,
                            input,
                            task_cancellation_token.child_token(),
                        )
                        .await;
                    let rollout_flushed = session_ctx.clone_session().flush_rollout().await;
                    if !task_cancellation_token.is_cancelled() {
                        // Emit completion uniformly from spawn site so all tasks share the same lifecycle.
                        let sess = session_ctx.clone_session();
                        sess.on_task_finished(
                            ctx_for_finish,
                            last_agent_message,
                            task_kind,
                            rollout_flushed,
                        )
                        .await;
                    }
                    done_clone.notify_waiters();
                }
                .instrument(session_span),
            )
        };

        let timer = turn_context
            .otel_manager
            .start_timer("codex.turn.e2e_duration_ms", &[])
            .ok();

        let running_task = RunningTask {
            done,
            handle: Arc::new(AbortOnDropHandle::new(handle)),
            kind: task_kind,
            task,
            cancellation_token,
            turn_context: Arc::clone(&turn_context),
            review_input_revision,
            _timer: timer,
        };
        self.register_new_active_task(running_task).await;
        let _ = registered_tx.send(());
    }

    pub async fn abort_all_tasks(self: &Arc<Self>, reason: TurnAbortReason) {
        self.stop_all_tasks(TaskStopReason::Abort(reason)).await;
    }

    pub async fn pause_all_tasks(self: &Arc<Self>, reason: TurnPauseReason) {
        self.stop_all_tasks(TaskStopReason::Pause(reason)).await;
    }

    pub(crate) async fn pause_current_task_from_self(
        self: &Arc<Self>,
        turn_context: &Arc<TurnContext>,
        reason: TurnPauseReason,
        model: Option<String>,
    ) {
        let sub_id = turn_context.sub_id.clone();
        let turn_state = {
            let active = self.active_turn.lock().await;
            let Some(active_turn) = active.as_ref() else {
                return;
            };
            if !active_turn.tasks.contains_key(&sub_id) {
                return;
            }
            Arc::clone(&active_turn.turn_state)
        };
        self.retain_pending_input_on_stop(&turn_state, turn_context)
            .await;
        self.set_pending_continuation(Some(PendingContinuation {
            source: TurnContinuationSource::Paused,
            continued_from_turn_id: Some(sub_id.clone()),
            model,
            pause_reason: Some(reason),
            target: PendingContinuationTarget::Regular,
        }))
        .await;
    }

    async fn stop_all_tasks(self: &Arc<Self>, reason: TaskStopReason) {
        // Completion removes its active entry before persistence. Join that
        // finalizer before observing idle state or shutting down the recorder.
        let _lifecycle = self.task_lifecycle.lock().await;
        self.stop_all_tasks_locked(reason).await;
    }

    async fn stop_all_tasks_locked(self: &Arc<Self>, reason: TaskStopReason) {
        if matches!(reason, TaskStopReason::Pause(_)) {
            let unsupported = self.active_turn.lock().await.as_ref().and_then(|active| {
                active.tasks.first().and_then(|(id, task)| match task.kind {
                    TaskKind::Regular | TaskKind::PostTurnCompletionReview => None,
                    TaskKind::Review | TaskKind::Compact | TaskKind::UserShell => Some(id.clone()),
                })
            });
            if let Some(id) = unsupported {
                self.send_event_raw(Event {
                    id,
                    msg: EventMsg::Warning(WarningEvent {
                        message: "Pause is not available for this task.".into(),
                    }),
                })
                .await;
                return;
            }
        }
        let Some(taken_tasks) = self.take_all_running_tasks().await else {
            if !matches!(reason, TaskStopReason::Abort(TurnAbortReason::Replaced)) {
                // An automatic review may have been queued by the finalizer we
                // just joined. Its private ticket must not outlive this stop.
                self.stop_completion_review_operations().await;
                self.cancel_mcp_startup().await;
            }
            return;
        };
        for task in taken_tasks.tasks {
            self.handle_task_abort(task, reason.clone(), &taken_tasks.turn_state)
                .await;
        }
        self.close_unified_exec_processes().await;
    }

    async fn retain_pending_input_on_stop(
        self: &Arc<Self>,
        turn_state: &Arc<Mutex<TurnState>>,
        context: &Arc<TurnContext>,
    ) {
        let pending = {
            let mut state = turn_state.lock().await;
            let pending = state.take_pending_input();
            state.clear_pending();
            pending
        };
        for input in pending {
            self.retain_completion_review_input(context, input).await;
        }
    }

    pub async fn on_task_finished(
        self: &Arc<Self>,
        turn_context: Arc<TurnContext>,
        last_agent_message: Option<String>,
        task_kind: TaskKind,
        rollout_flushed: bool,
    ) {
        let _lifecycle = self.task_lifecycle.lock().await;
        let mut active = self.active_turn.lock().await;
        let mut pending_input = Vec::<TurnInput>::new();
        let mut completed_websocket = None;
        let mut should_close_processes = false;
        let Some(at) = active.as_mut() else {
            return;
        };
        // Keep the abort-on-drop handle alive across durable finalization.
        let Some(_completed_task) = at.remove_task(&turn_context.sub_id) else {
            return;
        };
        if at.tasks.is_empty() {
            let mut ts = at.turn_state.lock().await;
            pending_input = ts.take_pending_input();
            completed_websocket = ts.completed_websocket.take();
            should_close_processes = true;
        }
        if should_close_processes {
            *active = None;
        }
        drop(active);
        let paused_current_turn_reason = self
            .pending_pause_reason_for_turn(turn_context.sub_id.as_str())
            .await;
        let has_leftover_input = !pending_input.is_empty();
        if !pending_input.is_empty() && paused_current_turn_reason.is_none() {
            for pending_input_item in pending_input {
                self.retain_completion_review_input(&turn_context, pending_input_item)
                    .await;
            }
        }
        if should_close_processes {
            self.close_unified_exec_processes().await;
        }
        if let Some(reason) = paused_current_turn_reason {
            let sub_id = turn_context.sub_id.clone();
            self.send_event_raw(Event {
                id: sub_id.clone(),
                msg: EventMsg::TurnPaused(TurnPausedEvent {
                    turn_id: sub_id,
                    reason,
                }),
            })
            .await;
            return;
        }
        if task_kind == TaskKind::Regular && self.has_work_notes_request().await {
            // A failed compact leaves its capture transaction in history.
            // Pending input was acknowledged above and remains outside that
            // segment. Preserve continuation instead of treating notes as the
            // user's final answer or running completion-review hooks.
            self.set_pending_continuation(Some(PendingContinuation {
                source: TurnContinuationSource::Interrupted,
                continued_from_turn_id: Some(turn_context.sub_id.clone()),
                model: Some(turn_context.model_info.slug.clone()),
                pause_reason: None,
                target: PendingContinuationTarget::Regular,
            }))
            .await;
            self.send_event(
                turn_context.as_ref(),
                EventMsg::TurnComplete(TurnCompleteEvent {
                    last_agent_message: None,
                }),
            )
            .await;
            return;
        }
        // Rewriting context does not complete the owner of pending main work.
        if task_kind != TaskKind::Compact {
            self.clear_pending_continuation().await;
        }
        let incomplete_main = last_agent_message.is_none()
            && self
                .completion_review_main_task_is_current(&turn_context.sub_id)
                .await;
        if task_kind == TaskKind::Regular && (has_leftover_input || incomplete_main) {
            self.set_pending_continuation(Some(PendingContinuation {
                source: TurnContinuationSource::Interrupted,
                continued_from_turn_id: Some(turn_context.sub_id.clone()),
                model: Some(turn_context.model_info.slug.clone()),
                pause_reason: None,
                target: PendingContinuationTarget::Regular,
            }))
            .await;
        }
        if task_kind == TaskKind::Regular {
            let accepted = self
                .capture_completed_regular_turn_for_review(
                    turn_context.as_ref(),
                    last_agent_message.as_deref(),
                )
                .await;
            if accepted
                && rollout_flushed
                && !has_leftover_input
                && let Some(connection) = completed_websocket
            {
                self.services
                    .model_client
                    .store_cached_websocket_connection(connection);
            }
        }
        // Reserve before the terminal event, dispatch afterwards: history keeps its
        // ordering, but review preparation never depends on the delegate's turn ID.
        let successor = if task_kind == TaskKind::PostTurnCompletionReview {
            self.prepared_completion_review_handoff().await
        } else {
            self.auto_post_turn_review_operation(
                &turn_context,
                last_agent_message.as_deref(),
                task_kind,
            )
            .await
        }
        .map(|operation| self.reserve_review_work(operation));
        let event = EventMsg::TurnComplete(TurnCompleteEvent {
            last_agent_message: last_agent_message.clone(),
        });
        self.send_event(turn_context.as_ref(), event).await;
        if task_kind != TaskKind::PostTurnCompletionReview {
            self.maybe_auto_rename_thread(turn_context, last_agent_message, task_kind)
                .await;
        }
        if let Some(reservation) = successor {
            self.queue_completion_review_operation(reservation).await;
        }
    }

    async fn maybe_auto_rename_thread(
        self: &Arc<Self>,
        turn_context: Arc<TurnContext>,
        last_agent_message: Option<String>,
        task_kind: TaskKind,
    ) {
        if !turn_context.features.enabled(Feature::AutoRenameThread) {
            return;
        }

        if task_kind != TaskKind::Regular
            || turn_context.collaboration_mode.mode != ModeKind::Default
        {
            return;
        }

        if !matches!(
            turn_context.session_source,
            SessionSource::Cli | SessionSource::VSCode
        ) {
            return;
        }

        let Some(message) = last_agent_message.as_ref() else {
            return;
        };
        if message.trim().is_empty() {
            return;
        }

        if !self.prepare_auto_rename().await {
            return;
        }

        let session = Arc::clone(self);
        let turn_context = Arc::clone(&turn_context);
        tokio::spawn(async move {
            let thread_name_result = tokio::select! {
                biased;
                _ = session.automatic_title_cancel.cancelled() => return,
                result = crate::thread_name::generate_thread_name(session.as_ref(), turn_context.as_ref()) => result,
            };
            let thread_name = match thread_name_result {
                Ok(thread_name) => thread_name,
                Err(err) => {
                    session
                        .send_event(
                            turn_context.as_ref(),
                            EventMsg::Error(ErrorEvent {
                                message: format!("Auto-rename failed: {err}"),
                                codex_error_info: Some(CodexErrorInfo::Other),
                                client_user_message_id: None,
                            }),
                        )
                        .await;
                    return;
                }
            };

            let Some(thread_name) = thread_name else {
                session
                    .send_event(
                        turn_context.as_ref(),
                        EventMsg::Error(ErrorEvent {
                            message: "Auto-rename failed: empty thread name.".to_string(),
                            codex_error_info: Some(CodexErrorInfo::Other),
                            client_user_message_id: None,
                        }),
                    )
                    .await;
                return;
            };

            if let Err(err) = session
                .publish_thread_name(
                    &turn_context.sub_id,
                    thread_name,
                    ThreadNameSource::Automatic,
                )
                .await
            {
                session
                    .send_event(
                        turn_context.as_ref(),
                        EventMsg::Error(ErrorEvent {
                            message: format!("Auto-rename failed: {err}"),
                            codex_error_info: Some(CodexErrorInfo::Other),
                            client_user_message_id: None,
                        }),
                    )
                    .await;
            }
        });
    }

    async fn auto_post_turn_review_operation(
        &self,
        turn_context: &TurnContext,
        last_agent_message: Option<&str>,
        task_kind: TaskKind,
    ) -> Option<crate::completion_review::InternalReviewOperation> {
        if task_kind != TaskKind::Regular
            || !turn_context
                .features
                .enabled(Feature::AutoPostTurnCompletionReview)
            || matches!(turn_context.session_source, SessionSource::SubAgent(_))
        {
            return None;
        }

        if last_agent_message?.trim().is_empty() || self.active_turn.lock().await.is_some() {
            return None;
        }

        if let Some(ticket) = self.current_completion_review_ticket().await
            && ticket.automatic
            && ticket.candidate_completion_id == turn_context.sub_id
        {
            return Some(crate::completion_review::InternalReviewOperation::Review(
                ticket,
            ));
        }
        None
    }

    async fn register_new_active_task(&self, task: RunningTask) {
        let mut active = self.active_turn.lock().await;
        let mut turn = ActiveTurn::default();
        turn.add_task(task);
        *active = Some(turn);
    }

    async fn take_all_running_tasks(&self) -> Option<TakenActiveTasks> {
        let mut active = self.active_turn.lock().await;
        if active
            .as_ref()
            .is_none_or(|active_turn| active_turn.tasks.is_empty())
        {
            return None;
        }
        let mut active_turn = active
            .take()
            .expect("active turn with tasks should still be present");
        Some(TakenActiveTasks {
            tasks: active_turn.drain_tasks(),
            turn_state: active_turn.turn_state,
        })
    }

    async fn close_unified_exec_processes(&self) {
        self.services
            .unified_exec_manager
            .terminate_all_processes()
            .await;
    }

    async fn handle_task_abort(
        self: &Arc<Self>,
        task: RunningTask,
        reason: TaskStopReason,
        turn_state: &Arc<Mutex<TurnState>>,
    ) {
        let sub_id = task.turn_context.sub_id.clone();
        if task.cancellation_token.is_cancelled() {
            return;
        }

        trace!(task_kind = ?task.kind, sub_id, "aborting running task");
        task.cancellation_token.cancel();
        let session_task = task.task;

        select! {
            _ = task.done.notified() => {
            },
            _ = tokio::time::sleep(Duration::from_millis(GRACEFULL_INTERRUPTION_TIMEOUT_MS)) => {
                warn!("task {sub_id} didn't complete gracefully after {}ms", GRACEFULL_INTERRUPTION_TIMEOUT_MS);
            }
        }

        task.handle.abort();
        // A validated streaming compact may already be installing its exact
        // replacement. Join that short boundary before constructing pause state.
        let _compaction_installation = self.compaction_installation.lock().await;
        self.retain_pending_input_on_stop(turn_state, &task.turn_context)
            .await;

        let session_ctx = Arc::new(SessionTaskContext::new(Arc::clone(self)));
        session_task
            .abort(session_ctx, Arc::clone(&task.turn_context), reason.clone())
            .await;

        // A maintenance command owns its lifecycle event, not the ordinary continuation
        // or its history. This also applies if installation just finished under the guard.
        if task.kind == TaskKind::Compact
            && let TaskStopReason::Abort(reason) = reason
        {
            self.send_event(
                task.turn_context.as_ref(),
                EventMsg::TurnAborted(TurnAbortedEvent { reason }),
            )
            .await;
            return;
        }
        if !matches!(reason, TaskStopReason::Pause(_)) {
            self.stop_completion_review_operations().await;
        } else {
            self.pause_completion_review_operations(
                task.kind == TaskKind::PostTurnCompletionReview,
            )
            .await;
        }
        match reason {
            TaskStopReason::Abort(TurnAbortReason::Interrupted) => {
                self.set_pending_continuation(Some(PendingContinuation {
                    source: TurnContinuationSource::Interrupted,
                    continued_from_turn_id: Some(sub_id.clone()),
                    model: Some(task.turn_context.model_info.slug.clone()),
                    pause_reason: None,
                    target: PendingContinuationTarget::Regular,
                }))
                .await;

                let marker = ResponseItem::Message {
                    encrypted_content: None,
                    status: None,
                    id: None,
                    role: "user".to_string(),
                    content: vec![ContentItem::InputText {
                        text: format!(
                            "{TURN_ABORTED_OPEN_TAG}\n{TURN_ABORTED_INTERRUPTED_GUIDANCE}\n</turn_aborted>"
                        ),
                    }],
                    end_turn: None,
                    phase: None,
                };
                self.record_into_history(std::slice::from_ref(&marker), task.turn_context.as_ref())
                    .await;
                self.persist_rollout_items(&[RolloutItem::ResponseItem(marker)])
                    .await;
                // Ensure the marker is durably visible before emitting TurnAborted: some clients
                // synchronously re-read the rollout on receipt of the abort event.
                self.flush_rollout().await;

                let event = EventMsg::TurnAborted(TurnAbortedEvent {
                    reason: TurnAbortReason::Interrupted,
                });
                self.send_event(task.turn_context.as_ref(), event).await;
            }
            TaskStopReason::Abort(reason) => {
                self.clear_pending_continuation().await;
                let event = EventMsg::TurnAborted(TurnAbortedEvent { reason });
                self.send_event(task.turn_context.as_ref(), event).await;
            }
            TaskStopReason::Pause(reason) => {
                let target = match task.kind {
                    TaskKind::Regular => Some(PendingContinuationTarget::Regular),
                    TaskKind::PostTurnCompletionReview => {
                        Some(PendingContinuationTarget::PostTurnCompletionReview)
                    }
                    TaskKind::Review | TaskKind::Compact | TaskKind::UserShell => None,
                };
                let Some(target) = target else {
                    self.clear_pending_continuation().await;
                    self.send_event(
                        task.turn_context.as_ref(),
                        EventMsg::Error(ErrorEvent {
                            message: "Pause is not available for this task.".to_string(),
                            codex_error_info: Some(CodexErrorInfo::BadRequest),
                            client_user_message_id: None,
                        }),
                    )
                    .await;
                    return;
                };
                self.set_pending_continuation(Some(PendingContinuation {
                    source: TurnContinuationSource::Paused,
                    continued_from_turn_id: Some(sub_id.clone()),
                    model: Some(task.turn_context.model_info.slug.clone()),
                    pause_reason: Some(reason.clone()),
                    target,
                }))
                .await;
                self.send_event_raw_flushed(Event {
                    id: sub_id.clone(),
                    msg: EventMsg::TurnPaused(TurnPausedEvent {
                        turn_id: sub_id,
                        reason,
                    }),
                })
                .await;
            }
        }
    }
}

#[cfg(test)]
mod tests {}
