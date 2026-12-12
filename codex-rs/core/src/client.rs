//! Session- and turn-scoped helpers for talking to model provider APIs.
//!
//! `ModelClient` is intended to live for the lifetime of a Codex session and holds the stable
//! configuration and state needed to talk to a provider (auth, provider selection, conversation id,
//! and feature-gated request behavior).
//!
//! Per-turn settings (model selection, reasoning controls, telemetry context, and turn metadata)
//! are passed explicitly to streaming and unary methods so that the turn lifetime is visible at the
//! call site.
//!
//! A [`ModelClientSession`] is created per turn and is used to stream one or more Responses API
//! requests during that turn. It caches a Responses WebSocket connection (opened lazily) and
//! stores per-turn state such as the `x-codex-turn-state` token used for sticky routing.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use crate::api_bridge::CoreAuthProvider;
use crate::api_bridge::SocketAuth;
use crate::api_bridge::map_api_error;
use crate::api_bridge::resolve_request_auth;
use crate::auth::AuthMode;
use crate::auth::UnauthorizedRecovery;
use crate::session::PreparedReviewFrame;
use codex_api::CompactClient as ApiCompactClient;
use codex_api::CompactionInput as ApiCompactionInput;
use codex_api::MemoriesClient as ApiMemoriesClient;
use codex_api::MemoryTrace as ApiMemoryTrace;
use codex_api::MemoryTraceSummarizeInput as ApiMemoryTraceSummarizeInput;
use codex_api::MemoryTraceSummaryOutput as ApiMemoryTraceSummaryOutput;
use codex_api::Prompt as ApiPrompt;
use codex_api::RequestTelemetry;
use codex_api::ReqwestTransport;
use codex_api::ResponseCreateWsRequest;
use codex_api::ResponsesClient as ApiResponsesClient;
use codex_api::ResponsesOptions as ApiResponsesOptions;
use codex_api::ResponsesWebsocketClient as ApiWebSocketResponsesClient;
use codex_api::ResponsesWebsocketConnection as ApiWebSocketConnection;
use codex_api::SseTelemetry;
use codex_api::TransportError;
use codex_api::WebsocketTelemetry;
use codex_api::build_conversation_headers;
use codex_api::common::BaseInstructionsMessage;
use codex_api::common::Reasoning;
use codex_api::common::ResponsesInput;
use codex_api::common::ResponsesWsRequest;
use codex_api::create_text_param_for_request;
use codex_api::error::ApiError;
use codex_api::requests::responses::Compression;
use codex_otel::OtelManager;

use codex_protocol::ThreadId;
use codex_protocol::config_types::ReasoningSummary as ReasoningSummaryConfig;
use codex_protocol::config_types::ServiceTier;
use codex_protocol::config_types::Verbosity as VerbosityConfig;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ReasoningEffort as ReasoningEffortConfig;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use eventsource_stream::Event;
use eventsource_stream::EventStreamError;
use futures::StreamExt;
use http::HeaderMap as ApiHeaderMap;
use http::HeaderValue;
use http::StatusCode as HttpStatusCode;
use reqwest::StatusCode;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Error;
use tokio_tungstenite::tungstenite::Message;
use tracing::warn;

use crate::AuthManager;
use crate::auth::RefreshTokenError;
use crate::client_common::Prompt;
use crate::client_common::ResponseEvent;
use crate::client_common::ResponseStream;
use crate::client_common::SampledReasoning;
use crate::client_common::SampledVerbosity;
use crate::client_common::reasoning_effort_for_request;
use crate::default_client::build_reqwest_client;
use crate::default_client::default_headers;
use crate::error::CodexErr;
use crate::error::Result;
use crate::flags::CODEX_RS_SSE_FIXTURE;
use crate::model_provider_info::ModelProviderInfo;
use crate::model_provider_info::WireApi;

mod cache_trace;
pub(crate) use cache_trace::CacheOperation;

pub const X_CODEX_TURN_STATE_HEADER: &str = "x-codex-turn-state";
pub const X_CODEX_TURN_METADATA_HEADER: &str = "x-codex-turn-metadata";
pub const X_CODEX_PARENT_THREAD_ID_HEADER: &str = "x-codex-parent-thread-id";
pub const X_OPENAI_SUBAGENT_HEADER: &str = "x-openai-subagent";
pub const X_RESPONSESAPI_INCLUDE_TIMING_METRICS_HEADER: &str =
    "x-responsesapi-include-timing-metrics";
const OPENAI_BETA_HEADER: &str = "OpenAI-Beta";
const RESPONSES_WEBSOCKETS_V2_BETA_HEADER_VALUE: &str = "responses_websockets=2026-02-06";
const DEFAULT_WEBSOCKET_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const WEBSOCKET_FALLBACK_COOLDOWN: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Default)]
struct WebsocketState {
    cached: Option<CachedWebsocketConnection>,
    fallback: Option<HttpFallback>,
    // A task can hold a completed connection outside the pool until history is accepted.
    generation: u64,
}

#[derive(Clone, Copy, Debug)]
enum HttpFallback {
    UpgradeRequired,
    Cooldown {
        cause: &'static str,
        retry_at: tokio::time::Instant,
    },
}

impl HttpFallback {
    fn cooldown(cause: &'static str, delay: Option<Duration>) -> Self {
        let delay = delay.unwrap_or_default().max(WEBSOCKET_FALLBACK_COOLDOWN);
        Self::Cooldown {
            cause,
            retry_at: tokio::time::Instant::now() + delay,
        }
    }

    fn cause(self) -> &'static str {
        match self {
            Self::UpgradeRequired => "upgrade_required",
            Self::Cooldown { cause, .. } => cause,
        }
    }
}

/// Session-scoped state shared by all [`ModelClient`] clones.
///
/// This is intentionally kept minimal so `ModelClient` does not need to hold a full `Config`. Most
/// configuration is per turn and is passed explicitly to streaming/unary methods.
#[derive(Debug)]
struct ModelClientState {
    auth_manager: Option<Arc<AuthManager>>,
    conversation_id: ThreadId,
    provider: ModelProviderInfo,
    session_source: SessionSource,
    model_verbosity: Option<VerbosityConfig>,
    responses_transport: crate::config::types::ResponsesTransport,
    enable_request_compression: bool,
    include_timing_metrics: bool,
    output_token_replay_enabled: bool,
    beta_features_header: Option<String>,
    websocket: StdMutex<WebsocketState>,
    cache_trace: Arc<cache_trace::CacheTrace>,
}

/// A session-scoped client for model-provider API calls.
///
/// This holds configuration and state that should be shared across turns within a Codex session
/// (auth, provider selection, conversation id, feature-gated request behavior, and transport
/// fallback state).
///
/// Only a new foreground request can lift a transient HTTP fallback.
///
/// Turn-scoped settings (model selection, reasoning controls, telemetry context, and turn metadata)
/// are passed explicitly to the relevant methods to keep turn lifetime visible at the call site.
///
/// This type is cheap to clone.
#[derive(Debug, Clone)]
pub struct ModelClient {
    restored_history: bool,
    state: Arc<ModelClientState>,
    #[cfg(test)]
    pub(crate) loopback_routes: Option<Arc<HashMap<String, String>>>,
}

/// A turn-scoped streaming session created from a [`ModelClient`].
///
/// The session lazily acquires a Responses WebSocket, possibly with a completed chain accepted by
/// the preceding ordinary task. It manages two independent kinds of state:
///
/// - The last request and completed response, so compatible calls can send only the input suffix.
/// - The `x-codex-turn-state` sticky-routing token, which must be replayed for all requests within
///   the same turn.
///
/// Create a fresh `ModelClientSession` for each Codex turn. Reusing it across turns would replay
/// the previous turn's sticky-routing token into the next turn, which violates the client/server
/// contract and can cause routing bugs.
pub struct ModelClientSession {
    client: ModelClient,
    pub(crate) cache_operation: CacheOperation,
    pub(crate) cache_attempt: usize,
    provider: ModelProviderInfo,
    websocket_owner: WebsocketOwner,
    websocket_generation: u64,
    http_fallback: Option<HttpFallback>,
    connection: Option<ApiWebSocketConnection>,
    request_auth: Option<SocketAuth>,
    continuation_reset_reason: Option<&'static str>,
    websocket_last_request: Option<ResponseCreateWsRequest>,
    websocket_last_response: Option<WebsocketResponse>,
    /// Turn state for sticky routing.
    ///
    /// This is an `OnceLock` that stores the turn state value received from the server
    /// on turn start via the `x-codex-turn-state` response header. Once set, this value
    /// should be sent back to the server in the `x-codex-turn-state` request header for
    /// all subsequent requests within the same turn to maintain sticky routing.
    ///
    /// This is a contract between the client and server: we receive it at turn start,
    /// keep sending it unchanged between turn requests (e.g., for retries, incremental
    /// appends, or continuation requests), and must not send it between different turns.
    turn_state: Arc<OnceLock<String>>,
}

#[derive(Debug, Clone, PartialEq)]
struct LastResponse {
    response_id: String,
    items_added: Vec<ResponseItem>,
}

enum WebsocketResponse {
    Pending(oneshot::Receiver<LastResponse>),
    Completed(LastResponse),
}

enum WebsocketOwner {
    Shared,
    OneShot,
}

/// The request projection and its owner are chosen together, after auth resolution.
struct PreparedResponses {
    prompt: ApiPrompt,
    endpoint: Option<String>,
    compact_trim: Option<(usize, i64)>,
    review_frame: Option<PreparedReviewFrame>,
}

/// Opening a transport is not necessarily a model request (e.g. a refused WS
/// upgrade). Only an error from a submitted prompt can establish a capacity barrier.
pub(crate) enum OpenStreamError {
    ContextRefused { endpoint: Option<String> },
    Other(CodexErr),
}

impl OpenStreamError {
    fn after_send(error: ApiError, request: &PreparedResponses) -> Self {
        match map_api_error(error) {
            CodexErr::ContextWindowExceeded => Self::ContextRefused {
                endpoint: request.endpoint.clone(),
            },
            error => Self::Other(error),
        }
    }
}

impl From<CodexErr> for OpenStreamError {
    fn from(error: CodexErr) -> Self {
        Self::Other(error)
    }
}

impl From<OpenStreamError> for CodexErr {
    fn from(error: OpenStreamError) -> Self {
        match error {
            OpenStreamError::ContextRefused { .. } => Self::ContextWindowExceeded,
            OpenStreamError::Other(error) => error,
        }
    }
}

impl PreparedResponses {
    async fn commit_review_frame(&self) -> Result<()> {
        if let Some(frame) = &self.review_frame {
            frame.commit().await?;
        }
        Ok(())
    }

    fn attach(self, mut stream: ResponseStream) -> ResponseStream {
        stream.endpoint_sha256 = self.endpoint;
        if let Some((rewritten_outputs, estimated_deleted_tokens)) = self.compact_trim {
            let mut items = self.prompt.input.items;
            let trigger = items.pop();
            debug_assert!(matches!(
                trigger,
                Some(codex_protocol::models::ResponseItem::CompactionTrigger {})
            ));
            stream.compact_input = Some(crate::compact::SentCompactInput {
                items,
                rewritten_outputs,
                estimated_deleted_tokens,
            });
        }
        stream
    }
}

pub(crate) struct CachedWebsocketConnection {
    generation: u64,
    provider: ModelProviderInfo,
    auth: SocketAuth,
    connection: ApiWebSocketConnection,
    continuation: Option<WebsocketContinuation>,
}

struct WebsocketContinuation {
    request: ResponseCreateWsRequest,
    response: LastResponse,
}

impl std::fmt::Debug for CachedWebsocketConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedWebsocketConnection")
            .field("provider", &self.provider.name)
            .field("auth_mode", &self.auth.mode)
            .finish_non_exhaustive()
    }
}

enum WebsocketStreamOutcome {
    Stream(ResponseStream),
    FallbackToHttp(HttpFallback),
}

impl ModelClient {
    #[allow(clippy::too_many_arguments)]
    /// Creates a new session-scoped `ModelClient`.
    ///
    /// All arguments are expected to be stable for the lifetime of a Codex session. Per-turn values
    /// are passed to [`ModelClientSession::stream`] (and other turn-scoped methods) explicitly.
    pub fn new(
        auth_manager: Option<Arc<AuthManager>>,
        conversation_id: ThreadId,
        provider: ModelProviderInfo,
        session_source: SessionSource,
        model_verbosity: Option<VerbosityConfig>,
        responses_transport: crate::config::types::ResponsesTransport,
        enable_request_compression: bool,
        include_timing_metrics: bool,
        beta_features_header: Option<String>,
        output_token_replay_enabled: bool,
    ) -> Self {
        Self {
            restored_history: false,
            #[cfg(test)]
            loopback_routes: None,
            state: Arc::new(ModelClientState {
                auth_manager,
                conversation_id,
                provider,
                session_source,
                model_verbosity,
                responses_transport,
                enable_request_compression,
                include_timing_metrics,
                output_token_replay_enabled,
                beta_features_header,
                websocket: StdMutex::default(),
                cache_trace: Default::default(),
            }),
        }
    }

    pub(crate) fn with_restored_history(mut self, restored_history: bool) -> Self {
        self.restored_history = restored_history;
        self
    }

    /// Creates a fresh turn-scoped streaming session.
    ///
    /// This does not open any network connections; the WebSocket connection is established lazily
    /// when the first WebSocket stream request is issued.
    pub fn new_session(&self) -> ModelClientSession {
        self.new_session_with_provider(self.state.provider.clone())
    }

    pub(crate) fn mark_cache_trace_compaction(&self) {
        self.discard_cached_websocket_continuation();
        self.state.cache_trace.installed();
    }

    pub fn new_session_with_provider(&self, provider: ModelProviderInfo) -> ModelClientSession {
        self.new_session_with_websocket_owner(provider, WebsocketOwner::Shared)
    }

    /// Use the parent's request identity and transport policy, not its connection or fallback slot.
    pub(crate) fn new_one_shot_session(&self, provider: ModelProviderInfo) -> ModelClientSession {
        self.new_session_with_websocket_owner(provider, WebsocketOwner::OneShot)
    }

    fn new_session_with_websocket_owner(
        &self,
        provider: ModelProviderInfo,
        websocket_owner: WebsocketOwner,
    ) -> ModelClientSession {
        let state = self.websocket_state();
        ModelClientSession {
            client: self.clone(),
            cache_operation: CacheOperation::Other,
            cache_attempt: 1,
            provider,
            websocket_owner,
            websocket_generation: state.generation,
            http_fallback: state.fallback,
            connection: None,
            request_auth: None,
            continuation_reset_reason: None,
            websocket_last_request: None,
            websocket_last_response: None,
            turn_state: Arc::new(OnceLock::new()),
        }
    }

    /// Compacts the current conversation history using the Compact endpoint.
    ///
    /// This is a unary call (no streaming) that returns a new list of
    /// `ResponseItem`s representing the compacted transcript.
    ///
    /// The model selection and telemetry context are passed explicitly to keep `ModelClient`
    /// session-scoped.
    pub async fn compact_conversation_history(
        &self,
        prompt: &Prompt,
        model_info: &ModelInfo,
        otel_manager: &OtelManager,
    ) -> Result<Vec<ResponseItem>> {
        self.compact_conversation_history_with_provider(
            &self.state.provider,
            prompt,
            model_info,
            otel_manager,
        )
        .await
    }

    pub async fn compact_conversation_history_with_provider(
        &self,
        provider: &ModelProviderInfo,
        prompt: &Prompt,
        model_info: &ModelInfo,
        otel_manager: &OtelManager,
    ) -> Result<Vec<ResponseItem>> {
        if prompt.input.is_empty() {
            return Ok(Vec::new());
        }
        let auth_manager = self.state.auth_manager.clone();
        let auth = match auth_manager.as_ref() {
            Some(manager) => manager.auth().await,
            None => None,
        };
        let request_auth = resolve_request_auth(auth, provider)?;
        let api_provider = provider.to_api_provider(request_auth.auth_mode)?;
        let api_auth = request_auth.provider;
        let transport = ReqwestTransport::new(build_reqwest_client());
        let request_telemetry = Self::build_request_telemetry(otel_manager);
        let client = ApiCompactClient::new(transport, api_provider, api_auth)
            .with_telemetry(Some(request_telemetry));

        let instructions = prompt.base_instructions.text.clone();
        let input = project_provider_input(std::borrow::Cow::Borrowed(&prompt.input), provider);
        let payload = ApiCompactionInput {
            model: &model_info.slug,
            input: &input,
            instructions: &instructions,
        };

        let mut extra_headers = self.build_subagent_headers();
        extra_headers.extend(build_conversation_headers(Some(
            self.state.conversation_id.to_string(),
        )));
        client
            .compact_input(&payload, extra_headers)
            .await
            .map_err(map_api_error)
    }

    /// Builds memory summaries for each provided normalized trace.
    ///
    /// This is a unary call (no streaming) to `/v1/memories/trace_summarize`.
    ///
    /// The model selection, reasoning effort, and telemetry context are passed explicitly to keep
    /// `ModelClient` session-scoped.
    pub async fn summarize_memory_traces(
        &self,
        traces: Vec<ApiMemoryTrace>,
        model_info: &ModelInfo,
        effort: Option<ReasoningEffortConfig>,
        otel_manager: &OtelManager,
    ) -> Result<Vec<ApiMemoryTraceSummaryOutput>> {
        if traces.is_empty() {
            return Ok(Vec::new());
        }

        let auth_manager = self.state.auth_manager.clone();
        let auth = match auth_manager.as_ref() {
            Some(manager) => manager.auth().await,
            None => None,
        };
        let request_auth = resolve_request_auth(auth, &self.state.provider)?;
        let api_provider = self
            .state
            .provider
            .to_api_provider(request_auth.auth_mode)?;
        let api_auth = request_auth.provider;
        let transport = ReqwestTransport::new(build_reqwest_client());
        let request_telemetry = Self::build_request_telemetry(otel_manager);
        let client = ApiMemoriesClient::new(transport, api_provider, api_auth)
            .with_telemetry(Some(request_telemetry));

        let payload = ApiMemoryTraceSummarizeInput {
            model: model_info.slug.clone(),
            traces,
            reasoning: effort
                .map(reasoning_effort_for_request)
                .map(|effort| Reasoning {
                    effort: Some(effort),
                    summary: None,
                }),
        };

        client
            .trace_summarize_input(&payload, self.build_subagent_headers())
            .await
            .map_err(map_api_error)
    }

    fn build_subagent_headers(&self) -> ApiHeaderMap {
        let mut extra_headers = ApiHeaderMap::new();
        if let Some(subagent) = subagent_header_value(&self.state.session_source)
            && let Ok(val) = HeaderValue::from_str(&subagent)
        {
            extra_headers.insert(X_OPENAI_SUBAGENT_HEADER, val);
        }
        if let Some(parent_thread_id) = parent_thread_id_header_value(&self.state.session_source)
            && let Ok(val) = HeaderValue::from_str(&parent_thread_id)
        {
            extra_headers.insert(X_CODEX_PARENT_THREAD_ID_HEADER, val);
        }
        extra_headers
    }

    fn build_ws_client_metadata(
        &self,
        turn_metadata_header: Option<&str>,
    ) -> Option<HashMap<String, String>> {
        let mut metadata = HashMap::new();
        if let Some(turn_metadata_header) = turn_metadata_header {
            metadata.insert(
                X_CODEX_TURN_METADATA_HEADER.to_string(),
                turn_metadata_header.to_string(),
            );
        }
        if let Some(subagent) = subagent_header_value(&self.state.session_source) {
            metadata.insert(X_OPENAI_SUBAGENT_HEADER.to_string(), subagent);
        }
        if let Some(parent_thread_id) = parent_thread_id_header_value(&self.state.session_source) {
            metadata.insert(
                X_CODEX_PARENT_THREAD_ID_HEADER.to_string(),
                parent_thread_id,
            );
        }
        (!metadata.is_empty()).then_some(metadata)
    }

    /// Builds request telemetry for unary API calls (e.g., Compact endpoint).
    fn build_request_telemetry(otel_manager: &OtelManager) -> Arc<dyn RequestTelemetry> {
        let telemetry = Arc::new(ApiTelemetry::new(otel_manager.clone()));
        let request_telemetry: Arc<dyn RequestTelemetry> = telemetry;
        request_telemetry
    }

    fn websocket_state(&self) -> std::sync::MutexGuard<'_, WebsocketState> {
        self.state
            .websocket
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn take_cached_websocket_connection(
        &self,
        provider: &ModelProviderInfo,
        auth: SocketAuth,
    ) -> Option<CachedWebsocketConnection> {
        let connection = self.websocket_state().cached.take()?;

        (connection.auth == auth && connection.provider == *provider).then_some(connection)
    }

    pub(crate) fn store_cached_websocket_connection(&self, connection: CachedWebsocketConnection) {
        let mut state = self.websocket_state();
        if state.fallback.is_none() && state.generation == connection.generation {
            state.cached = Some(connection);
        }
    }

    pub(crate) fn discard_cached_websocket_continuation(&self) {
        if let Some(cached) = self.websocket_state().cached.as_mut() {
            cached.continuation = None;
        }
    }
}

impl ModelClientSession {
    /// Called outside the retry loop. An HTTP attempt that crosses the deadline stays on HTTP.
    pub(crate) fn retry_websocket_at_request_start(&mut self) {
        if !self.responses_websocket_enabled()
            || !matches!(self.websocket_owner, WebsocketOwner::Shared)
        {
            return;
        }
        let mut state = self.client.websocket_state();
        if let Some(HttpFallback::Cooldown { retry_at, .. }) = state.fallback
            && tokio::time::Instant::now() >= retry_at
        {
            state.fallback = None;
            state.generation += 1;
        }
        self.http_fallback = state.fallback;
        if self.websocket_generation != state.generation {
            self.websocket_generation = state.generation;
            drop(state);
            self.drop_websocket_connection();
            self.continuation_reset_reason = Some("websocket_recovered");
        }
    }

    pub(crate) fn reset_after_compaction(&mut self) {
        self.continuation_reset_reason.get_or_insert("other");
        if self.websocket_last_request.is_some() && self.get_last_response().is_none() {
            // Notes capture may have failed before a separate local/legacy
            // compact succeeded. Do not make that unfinished socket cacheable.
            self.drop_websocket_connection();
        } else {
            self.clear_websocket_continuation();
        }
    }

    pub(crate) fn clear_websocket_continuation(&mut self) {
        self.websocket_last_request = None;
        self.websocket_last_response = None;
    }

    pub(crate) fn drop_websocket_connection(&mut self) {
        self.invalidate_websocket("connection_closed");
    }

    fn invalidate_websocket(&mut self, reason: &'static str) {
        if self.connection.is_some() || self.websocket_last_request.is_some() {
            self.continuation_reset_reason.get_or_insert(reason);
        }
        self.connection = None;
        self.clear_websocket_continuation();
    }

    fn bind_request_auth(&mut self, auth: SocketAuth) {
        if self.request_auth.is_some_and(|previous| previous != auth) {
            self.invalidate_websocket("auth_changed");
            self.turn_state = Arc::new(OnceLock::new());
        }
        self.request_auth = Some(auth);
    }

    fn take_cacheable_connection(
        &mut self,
        retain_chain: bool,
    ) -> Option<CachedWebsocketConnection> {
        if self.http_fallback.is_some() || !matches!(self.websocket_owner, WebsocketOwner::Shared) {
            return None;
        }
        let connection = self.connection.take()?;
        let auth = self.request_auth?;
        let continuation = match self.websocket_last_request.take() {
            Some(request) => {
                let response = self.get_last_response()?;
                (retain_chain && !response.response_id.is_empty())
                    .then_some(WebsocketContinuation { request, response })
            }
            None => None,
        };
        Some(CachedWebsocketConnection {
            generation: self.websocket_generation,
            provider: self.provider.clone(),
            auth,
            connection,
            continuation,
        })
    }

    /// Move the terminal ordinary sample to its task owner, not directly into the shared cache.
    pub(crate) fn take_completed_ordinary_websocket(
        &mut self,
    ) -> Option<CachedWebsocketConnection> {
        if self.cache_operation != CacheOperation::Work {
            return None;
        }
        self.take_cacheable_connection(true)
    }

    fn responses_websocket_enabled(&self) -> bool {
        self.provider.supports_websockets
            && self.client.state.responses_transport
                == crate::config::types::ResponsesTransport::Auto
            && (*CODEX_RS_SSE_FIXTURE).is_none()
    }

    fn resolve_responses_route(
        &self,
        mode: Option<crate::auth::AuthMode>,
    ) -> Result<(codex_api::Provider, Option<String>)> {
        let provider = self.provider.to_api_provider(mode)?;
        let endpoint = self.provider.fingerprint_for_base_url(&provider.base_url);
        // Live-login tests exercise the production default route resolver. Redirect only
        // the socket destination, and reject any route the fixture did not register.
        #[cfg(test)]
        if let Some(routes) = &self.client.loopback_routes {
            let base_url = routes
                .get(&provider.base_url)
                .ok_or_else(|| CodexErr::Fatal("Unmapped test route".into()))?
                .clone();
            return Ok((
                codex_api::Provider {
                    base_url,
                    ..provider
                },
                endpoint,
            ));
        }
        Ok((provider, endpoint))
    }

    fn build_responses_request(
        &self,
        prompt: &Prompt,
        endpoint: Option<String>,
    ) -> Result<PreparedResponses> {
        let instructions = &prompt.base_instructions.text;
        let base = (!instructions.is_empty()).then(|| {
            // Match upstream's thread- and content-scoped identity, including after resume.
            let thread = uuid::Uuid::new_v5(
                &uuid::Uuid::NAMESPACE_OID,
                self.client.state.conversation_id.to_string().as_bytes(),
            );
            let id = uuid::Uuid::new_v5(&thread, instructions.as_bytes());
            BaseInstructionsMessage::new(format!("msg_{id}"), instructions)
        });
        let mut items =
            project_provider_input(std::borrow::Cow::Borrowed(&prompt.input), &self.provider)
                .into_owned();
        let review_frame = match &prompt.review_admission {
            Some(admission) => admission.prepare(prompt, &mut items, endpoint.as_deref())?,
            None => None,
        };
        let compact_trim = prompt
            .helper_fit
            .as_ref()
            .and_then(|fit| fit.apply(&mut items, prompt, endpoint.as_deref()));
        let prompt = ApiPrompt {
            input: ResponsesInput { base, items },
            tools: prompt.tools.wire().to_vec(),
            parallel_tool_calls: prompt.parallel_tool_calls_at(endpoint.as_deref()),
            output_schema: prompt.output_schema.clone(),
        };
        Ok(PreparedResponses {
            prompt,
            endpoint,
            compact_trim,
            review_frame,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn build_responses_options(
        &self,
        prompt: &Prompt,
        endpoint: Option<&str>,
        model_info: &ModelInfo,
        effort: Option<ReasoningEffortConfig>,
        summary: Option<ReasoningSummaryConfig>,
        service_tier: Option<String>,
        turn_metadata_header: Option<&str>,
        compression: Compression,
    ) -> ApiResponsesOptions {
        let turn_metadata_header =
            turn_metadata_header.and_then(|value| HeaderValue::from_str(value).ok());

        let sampled = prompt
            .sampled_controls
            .as_ref()
            .filter(|c| c.owns_endpoint(endpoint));
        let reasoning = sampled
            .map_or_else(
                || {
                    SampledReasoning::for_request(
                        model_info,
                        effort,
                        summary,
                        self.provider.is_openai(),
                    )
                },
                |c| c.reasoning,
            )
            .into_request(summary);

        let mut include = if reasoning.is_some() {
            vec!["reasoning.encrypted_content".to_string()]
        } else {
            Vec::new()
        };
        if self.client.state.output_token_replay_enabled && self.provider.is_openai() {
            include.push("output.encrypted_content".to_string());
        }

        let verbosity = sampled
            .map(|c| c.verbosity)
            .or(prompt.verbosity)
            .unwrap_or_else(|| {
                SampledVerbosity::for_request(model_info, self.client.state.model_verbosity)
            })
            .level();
        if verbosity.is_none()
            && !model_info.support_verbosity
            && self.client.state.model_verbosity.is_some()
        {
            warn!(
                "model_verbosity is set but ignored as the model does not support verbosity: {}",
                model_info.slug
            );
        }

        let text = create_text_param_for_request(verbosity, &prompt.output_schema);
        let conversation_id = self.client.state.conversation_id.to_string();

        ApiResponsesOptions {
            reasoning,
            include,
            service_tier: service_tier_for_wire(&self.provider, service_tier),
            prompt_cache_key: Some(conversation_id.clone()),
            text,
            store_override: None,
            conversation_id: Some(conversation_id),
            session_source: Some(self.client.state.session_source.clone()),
            extra_headers: build_responses_headers(
                self.client.state.beta_features_header.as_deref(),
                Some(&self.turn_state),
                turn_metadata_header.as_ref(),
            ),
            compression,
            turn_state: Some(Arc::clone(&self.turn_state)),
        }
    }

    fn get_incremental_items(
        &self,
        request: &ResponseCreateWsRequest,
        previous_output: &[ResponseItem],
    ) -> std::result::Result<Vec<ResponseItem>, NonIncrementalReason> {
        let previous = self
            .websocket_last_request
            .as_ref()
            .ok_or(NonIncrementalReason::NoPreviousRequest)?;
        if let Some(reason) = response_create_properties_mismatch(previous, request) {
            return Err(NonIncrementalReason::RequestPropertyChanged { reason });
        }
        let previous_items = previous.input.items.iter().chain(previous_output);
        let mut current_items = request.input.items.iter();
        for previous in previous_items {
            let Some(current) = current_items.next() else {
                return Err(NonIncrementalReason::InputShortened {
                    previous: previous.item_type(),
                });
            };
            if previous != current {
                return Err(NonIncrementalReason::InputMismatch {
                    previous: previous.item_type(),
                    current: current.item_type(),
                });
            }
        }
        Ok(current_items.cloned().collect())
    }

    fn get_last_response(&mut self) -> Option<LastResponse> {
        match self.websocket_last_response.take()? {
            WebsocketResponse::Pending(mut receiver) => receiver.try_recv().ok(),
            WebsocketResponse::Completed(response) => Some(response),
        }
    }

    fn prepare_websocket_request(
        &mut self,
        model_slug: &str,
        api_prompt: &ApiPrompt,
        options: &ApiResponsesOptions,
    ) -> (
        ResponsesWsRequest,
        ResponseCreateWsRequest,
        Option<NonIncrementalReason>,
    ) {
        let ApiResponsesOptions {
            reasoning,
            include,
            service_tier,
            prompt_cache_key,
            text,
            store_override,
            ..
        } = options;

        let store = store_override.unwrap_or(false);
        let mut client_metadata = self
            .client
            .build_ws_client_metadata(turn_metadata_header_from_options(options));
        if let Some(turn_state) = self.turn_state.get() {
            client_metadata
                .get_or_insert_with(HashMap::new)
                .insert(X_CODEX_TURN_STATE_HEADER.to_string(), turn_state.clone());
        }

        let payload = ResponseCreateWsRequest {
            model: model_slug.to_string(),
            previous_response_id: None,
            input: api_prompt.input.clone(),
            tools: api_prompt.tools.clone(),
            tool_choice: "auto".to_string(),
            parallel_tool_calls: api_prompt.parallel_tool_calls,
            reasoning: reasoning.clone(),
            store,
            stream: true,
            include: include.clone(),
            service_tier: service_tier.clone(),
            prompt_cache_key: prompt_cache_key.clone(),
            text: text.clone(),
            generate: None,
            client_metadata,
        };

        let continuation = self
            .get_last_response()
            .ok_or(NonIncrementalReason::NoPreviousResponse)
            .and_then(|last| {
                let items = self.get_incremental_items(&payload, &last.items_added)?;
                if last.response_id.is_empty() {
                    return Err(NonIncrementalReason::NoPreviousResponseId);
                }
                Ok((last.response_id, items))
            });
        let (response_id, incremental_items) = match continuation {
            Ok(continuation) => continuation,
            Err(failure) => {
                return (
                    ResponsesWsRequest::ResponseCreate(payload.clone()),
                    payload,
                    Some(failure),
                );
            }
        };
        (
            ResponsesWsRequest::ResponseCreate(ResponseCreateWsRequest {
                previous_response_id: Some(response_id),
                input: incremental_items.into(),
                ..payload.clone()
            }),
            payload,
            None,
        )
    }

    async fn websocket_connection(
        &mut self,
        otel_manager: &OtelManager,
        api_provider: codex_api::Provider,
        api_auth: CoreAuthProvider,
        auth: SocketAuth,
        options: &ApiResponsesOptions,
    ) -> std::result::Result<&ApiWebSocketConnection, ApiError> {
        if self.connection.is_none()
            && matches!(self.websocket_owner, WebsocketOwner::Shared)
            && let Some(cached) = self
                .client
                .take_cached_websocket_connection(&self.provider, auth)
        {
            self.connection = Some(cached.connection);
            if let Some(continuation) = cached.continuation {
                self.websocket_last_request = Some(continuation.request);
                self.websocket_last_response =
                    Some(WebsocketResponse::Completed(continuation.response));
            }
        }

        let needs_new = match self.connection.as_ref() {
            Some(conn) => conn.is_closed().await,
            None => true,
        };

        if needs_new {
            self.drop_websocket_connection();
            let mut headers = options.extra_headers.clone();
            headers.extend(build_conversation_headers(options.conversation_id.clone()));
            headers.insert(
                OPENAI_BETA_HEADER,
                HeaderValue::from_static(RESPONSES_WEBSOCKETS_V2_BETA_HEADER_VALUE),
            );
            if self.client.state.include_timing_metrics {
                headers.insert(
                    X_RESPONSESAPI_INCLUDE_TIMING_METRICS_HEADER,
                    HeaderValue::from_static("true"),
                );
            }
            let websocket_telemetry = Self::build_websocket_telemetry(otel_manager);
            let websocket_client = ApiWebSocketResponsesClient::new(api_provider, api_auth);
            let connect = websocket_client.connect(
                headers,
                default_headers(),
                options.turn_state.clone(),
                Some(websocket_telemetry),
            );
            let new_conn: ApiWebSocketConnection =
                tokio::time::timeout(DEFAULT_WEBSOCKET_CONNECT_TIMEOUT, connect)
                    .await
                    .map_err(|_| ApiError::Transport(TransportError::Timeout))??;
            self.connection = Some(new_conn);
        }

        self.connection.as_ref().ok_or(ApiError::Stream(
            "websocket connection is unavailable".to_string(),
        ))
    }

    fn responses_request_compression(&self, auth_mode: Option<AuthMode>) -> Compression {
        if self.client.state.enable_request_compression
            && auth_mode == Some(AuthMode::Chatgpt)
            && self.provider.is_openai()
        {
            Compression::Zstd
        } else {
            Compression::None
        }
    }

    /// Streams a turn via the OpenAI Responses API.
    ///
    /// Handles SSE fixtures, reasoning summaries, verbosity, and the
    /// `text` controls used for output schemas.
    #[allow(clippy::too_many_arguments)]
    async fn stream_responses_api(
        &mut self,
        prompt: &Prompt,
        model_info: &ModelInfo,
        otel_manager: &OtelManager,
        effort: Option<ReasoningEffortConfig>,
        summary: Option<ReasoningSummaryConfig>,
        service_tier: Option<String>,
        turn_metadata_header: Option<&str>,
        http_reason: &'static str,
    ) -> std::result::Result<ResponseStream, OpenStreamError> {
        if let Some(path) = &*CODEX_RS_SSE_FIXTURE {
            warn!(path, "Streaming from fixture");
            let stream = codex_api::stream_from_fixture(path, self.provider.stream_idle_timeout())
                .map_err(map_api_error)?;
            let (stream, _last_response_rx) =
                map_response_stream(stream, otel_manager.clone(), None);
            let prepared = self.build_responses_request(prompt, None)?;
            prepared.commit_review_frame().await?;
            return Ok(prepared.attach(stream));
        }

        let auth_manager = self.client.state.auth_manager.clone();

        // One outer stream attempt may have several wire sends, including auth recovery.
        let telemetry = Arc::new(ApiTelemetry::new(otel_manager.clone()));
        let mut auth_recovery = None;
        loop {
            let auth = match auth_manager.as_ref() {
                Some(manager) => manager.auth().await,
                None => None,
            };
            let request_auth = resolve_request_auth(auth, &self.provider)?;
            if request_auth.enable_unauthorized_recovery && auth_recovery.is_none() {
                auth_recovery = auth_manager
                    .as_ref()
                    .map(super::auth::AuthManager::unauthorized_recovery);
            }
            let (api_provider, endpoint) = self.resolve_responses_route(request_auth.auth_mode)?;
            let prepared = self.build_responses_request(prompt, endpoint)?;
            prepared.commit_review_frame().await?;
            let api_auth = request_auth.provider;
            self.bind_request_auth(api_auth.socket_auth(request_auth.auth_mode));
            if matches!(self.websocket_owner, WebsocketOwner::Shared) {
                // An intervening HTTP send must not leave an older route's chain in the pool.
                let mut state = self.client.websocket_state();
                if state.generation == self.websocket_generation {
                    state.cached = None;
                }
            }
            let transport = ReqwestTransport::new(build_reqwest_client());
            let compression = self.responses_request_compression(request_auth.auth_mode);

            let options = self.build_responses_options(
                prompt,
                prepared.endpoint.as_deref(),
                model_info,
                effort,
                summary,
                service_tier.clone(),
                turn_metadata_header,
                compression,
            );
            let mut trace = self.trace_cache_request(
                &api_provider.base_url,
                &model_info.slug,
                &prepared.prompt,
                &options,
                || codex_api::ResponsesStorage::http(&api_provider, options.store_override),
                "http",
                http_reason,
                None,
            );
            let client = ApiResponsesClient::new(transport, api_provider, api_auth)
                .with_telemetry(Some(telemetry.clone()), Some(telemetry.clone()));

            let stream_result = client
                .stream_prompt(&model_info.slug, &prepared.prompt, options)
                .await;

            match stream_result {
                Ok(stream) => {
                    if let Some(trace) = &mut trace {
                        trace.http_retries = Some(
                            telemetry
                                .http_sends
                                .load(Ordering::Relaxed)
                                .saturating_sub(1),
                        );
                    }
                    let (stream, _last_response_rx) =
                        map_response_stream(stream, otel_manager.clone(), trace);
                    return Ok(prepared.attach(stream));
                }
                Err(ApiError::Transport(
                    unauthorized_transport @ TransportError::Http { status, .. },
                )) if status == StatusCode::UNAUTHORIZED => {
                    handle_unauthorized(unauthorized_transport, &mut auth_recovery).await?;
                    continue;
                }
                Err(err) => return Err(OpenStreamError::after_send(err, &prepared)),
            }
        }
    }

    /// Streams a turn via the Responses API over WebSocket transport.
    #[allow(clippy::too_many_arguments)]
    async fn stream_responses_websocket(
        &mut self,
        prompt: &Prompt,
        model_info: &ModelInfo,
        otel_manager: &OtelManager,
        effort: Option<ReasoningEffortConfig>,
        summary: Option<ReasoningSummaryConfig>,
        service_tier: Option<String>,
        turn_metadata_header: Option<&str>,
    ) -> std::result::Result<WebsocketStreamOutcome, OpenStreamError> {
        let auth_manager = self.client.state.auth_manager.clone();

        let mut auth_recovery = None;
        loop {
            let auth = match auth_manager.as_ref() {
                Some(manager) => manager.auth().await,
                None => None,
            };
            let request_auth = resolve_request_auth(auth, &self.provider)?;
            if request_auth.enable_unauthorized_recovery && auth_recovery.is_none() {
                auth_recovery = auth_manager
                    .as_ref()
                    .map(super::auth::AuthManager::unauthorized_recovery);
            }
            let (api_provider, endpoint) = self.resolve_responses_route(request_auth.auth_mode)?;
            let api_auth = request_auth.provider;
            let socket_auth = api_auth.socket_auth(request_auth.auth_mode);
            self.bind_request_auth(socket_auth);
            let compression = self.responses_request_compression(request_auth.auth_mode);

            let options = self.build_responses_options(
                prompt,
                endpoint.as_deref(),
                model_info,
                effort,
                summary,
                service_tier.clone(),
                turn_metadata_header,
                compression,
            );
            match self
                .websocket_connection(
                    otel_manager,
                    api_provider.clone(),
                    api_auth.clone(),
                    socket_auth,
                    &options,
                )
                .await
            {
                Ok(_) => {}
                Err(ApiError::Transport(
                    unauthorized_transport @ TransportError::Http { status, .. },
                )) if status == StatusCode::UNAUTHORIZED => {
                    handle_unauthorized(unauthorized_transport, &mut auth_recovery).await?;
                    continue;
                }
                Err(ApiError::Transport(TransportError::Http { status, .. }))
                    if status == StatusCode::UPGRADE_REQUIRED =>
                {
                    return Ok(WebsocketStreamOutcome::FallbackToHttp(
                        HttpFallback::UpgradeRequired,
                    ));
                }
                Err(err) => return Err(map_api_error(err).into()),
            };

            let prepared = self.build_responses_request(prompt, endpoint)?;
            let (request, last_request, failure) =
                self.prepare_websocket_request(&model_info.slug, &prepared.prompt, &options);
            let connection = self.connection.as_ref().ok_or_else(|| {
                map_api_error(ApiError::Stream(
                    "websocket connection is unavailable".to_string(),
                ))
            })?;
            let wire = match connection.prepare_request(&request) {
                Ok(wire) => wire,
                Err(ApiError::WebsocketMessageTooLarge) => {
                    return Ok(WebsocketStreamOutcome::FallbackToHttp(
                        HttpFallback::cooldown("websocket_message_too_large", None),
                    ));
                }
                Err(err) => return Err(map_api_error(err).into()),
            };
            // An unsent request must not freeze a frame that fits only the abandoned route.
            prepared.commit_review_frame().await?;
            let (mode, reason, previous, current) = match failure {
                None => ("incremental", "incremental", "none", "none"),
                Some(failure) => {
                    let reason = self.continuation_reset_reason.take().unwrap_or_else(|| {
                        if self.websocket_last_request.is_some() {
                            failure.as_str()
                        } else if self.client.restored_history {
                            "restored_history"
                        } else {
                            "no_previous_request"
                        }
                    });
                    let (previous, current) = failure.item_types();
                    ("full", reason, previous, current)
                }
            };
            otel_manager.record_websocket_continuation(mode, reason, previous, current);
            let ResponsesWsRequest::ResponseCreate(create) = &request;
            let trace = self.trace_cache_request(
                &api_provider.base_url,
                &model_info.slug,
                &prepared.prompt,
                &options,
                || codex_api::ResponsesStorage::websocket(create.store),
                mode,
                reason,
                create.previous_response_id.as_deref(),
            );
            let stream_result = wire.start(Some(Arc::clone(&self.turn_state)));
            self.websocket_last_request = Some(last_request);
            let (stream, last_response_rx) =
                map_response_stream(stream_result, otel_manager.clone(), trace);
            self.websocket_last_response = Some(WebsocketResponse::Pending(last_response_rx));

            return Ok(WebsocketStreamOutcome::Stream(prepared.attach(stream)));
        }
    }

    /// Builds telemetry for the Responses API WebSocket transport.
    fn build_websocket_telemetry(otel_manager: &OtelManager) -> Arc<dyn WebsocketTelemetry> {
        let telemetry = Arc::new(ApiTelemetry::new(otel_manager.clone()));
        let websocket_telemetry: Arc<dyn WebsocketTelemetry> = telemetry;
        websocket_telemetry
    }

    #[allow(clippy::too_many_arguments)]
    /// Streams a single model request within the current turn.
    ///
    /// The caller is responsible for passing per-turn settings explicitly (model selection,
    /// reasoning settings, telemetry context, and turn metadata). This method will prefer the
    /// Responses WebSocket transport when enabled and healthy, and will fall back to the HTTP
    /// Responses API transport otherwise.
    pub async fn stream(
        &mut self,
        prompt: &Prompt,
        model_info: &ModelInfo,
        otel_manager: &OtelManager,
        effort: Option<ReasoningEffortConfig>,
        summary: Option<ReasoningSummaryConfig>,
        service_tier: Option<String>,
        turn_metadata_header: Option<&str>,
    ) -> Result<ResponseStream> {
        self.open_stream(
            prompt,
            model_info,
            otel_manager,
            effort,
            summary,
            service_tier,
            turn_metadata_header,
        )
        .await
        .map_err(Into::into)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn open_stream(
        &mut self,
        prompt: &Prompt,
        model_info: &ModelInfo,
        otel_manager: &OtelManager,
        effort: Option<ReasoningEffortConfig>,
        summary: Option<ReasoningSummaryConfig>,
        service_tier: Option<String>,
        turn_metadata_header: Option<&str>,
    ) -> std::result::Result<ResponseStream, OpenStreamError> {
        let wire_api = self.provider.wire_api;
        match wire_api {
            WireApi::Responses => {
                let http_reason = if !self.responses_websocket_enabled() {
                    "full"
                } else if let Some(fallback) = self
                    .http_fallback
                    .or_else(|| self.client.websocket_state().fallback)
                {
                    self.http_fallback = Some(fallback);
                    match fallback {
                        HttpFallback::UpgradeRequired => "websocket_disabled",
                        HttpFallback::Cooldown { .. } => "websocket_cooldown",
                    }
                } else {
                    match self
                        .stream_responses_websocket(
                            prompt,
                            model_info,
                            otel_manager,
                            effort,
                            summary,
                            service_tier.clone(),
                            turn_metadata_header,
                        )
                        .await?
                    {
                        WebsocketStreamOutcome::Stream(stream) => return Ok(stream),
                        WebsocketStreamOutcome::FallbackToHttp(fallback) => {
                            self.switch_to_http(otel_manager, fallback);
                            match fallback {
                                HttpFallback::UpgradeRequired => "websocket_upgrade_required",
                                HttpFallback::Cooldown { cause, .. } => cause,
                            }
                        }
                    }
                };

                self.stream_responses_api(
                    prompt,
                    model_info,
                    otel_manager,
                    effort,
                    summary,
                    service_tier.clone(),
                    turn_metadata_header,
                    http_reason,
                )
                .await
            }
        }
    }

    /// Start an HTTP cooldown after a message-size failure or exhausted WebSocket retries.
    ///
    /// Returns whether the failed request should retry immediately on HTTP.
    pub(crate) fn try_switch_fallback_transport(
        &mut self,
        otel_manager: &OtelManager,
        error: &CodexErr,
        retries_exhausted: bool,
    ) -> bool {
        if self.http_fallback.is_some() || !self.responses_websocket_enabled() {
            return false;
        }
        let (cause, delay) = match error {
            CodexErr::WebsocketMessageTooLarge => ("websocket_message_too_large", None),
            _ if !retries_exhausted => return false,
            CodexErr::Stream(_, delay) => ("stream_retries_exhausted", *delay),
            _ => ("stream_retries_exhausted", None),
        };
        self.switch_to_http(otel_manager, HttpFallback::cooldown(cause, delay));
        true
    }

    fn switch_to_http(&mut self, otel_manager: &OtelManager, fallback: HttpFallback) {
        self.http_fallback = Some(fallback);
        self.drop_websocket_connection();
        if matches!(self.websocket_owner, WebsocketOwner::Shared) {
            let mut state = self.client.websocket_state();
            if matches!(fallback, HttpFallback::UpgradeRequired)
                || (state.fallback.is_none() && state.generation == self.websocket_generation)
            {
                state.fallback = Some(fallback);
                state.cached = None;
            }
        }
        warn!(?fallback, "falling back to HTTP");
        otel_manager.counter(
            "codex.transport.fallback_to_http",
            1,
            &[("from_wire_api", "responses_websocket")],
        );
    }
}

impl Drop for ModelClientSession {
    fn drop(&mut self) {
        if let Some(connection) = self.take_cacheable_connection(false) {
            self.client.store_cached_websocket_connection(connection);
        }
    }
}

/// Adapts the core `Prompt` type into the `codex-api` payload shape.
fn project_provider_input<'a>(
    mut input: std::borrow::Cow<'a, [ResponseItem]>,
    provider: &ModelProviderInfo,
) -> std::borrow::Cow<'a, [ResponseItem]> {
    if !provider.is_openai() {
        for item in input.to_mut() {
            item.clear_output_ciphertext();
        }
    }
    input
}

// Continuation diagnostics use bounded labels, never request contents or identifiers.
#[derive(Debug, PartialEq, Eq)]
enum NonIncrementalReason {
    NoPreviousRequest,
    NoPreviousResponse,
    NoPreviousResponseId,
    RequestPropertyChanged {
        reason: &'static str,
    },
    InputShortened {
        previous: &'static str,
    },
    InputMismatch {
        previous: &'static str,
        current: &'static str,
    },
}

impl NonIncrementalReason {
    fn as_str(&self) -> &'static str {
        match self {
            Self::NoPreviousRequest => "no_previous_request",
            Self::NoPreviousResponse => "no_previous_response",
            Self::NoPreviousResponseId => "no_previous_response_id",
            Self::RequestPropertyChanged { reason } => reason,
            Self::InputShortened { .. } => "input_shortened",
            Self::InputMismatch { .. } => "input_mismatch",
        }
    }

    fn item_types(&self) -> (&'static str, &'static str) {
        match self {
            Self::InputShortened { previous } => (previous, "none"),
            Self::InputMismatch { previous, current } => (previous, current),
            Self::NoPreviousRequest
            | Self::NoPreviousResponse
            | Self::NoPreviousResponseId
            | Self::RequestPropertyChanged { .. } => ("none", "none"),
        }
    }
}

fn response_create_properties_mismatch(
    previous: &ResponseCreateWsRequest,
    current: &ResponseCreateWsRequest,
) -> Option<&'static str> {
    let ResponseCreateWsRequest {
        model: previous_model,
        previous_response_id: _,
        input: previous_input,
        tools: previous_tools,
        tool_choice: previous_tool_choice,
        parallel_tool_calls: previous_parallel_tool_calls,
        reasoning: previous_reasoning,
        store: previous_store,
        stream: previous_stream,
        include: previous_include,
        service_tier: previous_service_tier,
        prompt_cache_key: previous_prompt_cache_key,
        text: previous_text,
        generate: _,
        client_metadata: _,
    } = previous;

    let ResponseCreateWsRequest {
        model: current_model,
        previous_response_id: _,
        input: current_input,
        tools: current_tools,
        tool_choice: current_tool_choice,
        parallel_tool_calls: current_parallel_tool_calls,
        reasoning: current_reasoning,
        store: current_store,
        stream: current_stream,
        include: current_include,
        service_tier: current_service_tier,
        prompt_cache_key: current_prompt_cache_key,
        text: current_text,
        generate: _,
        client_metadata: _,
    } = current;

    if previous_model != current_model {
        return Some("model_changed");
    }
    if previous_input.base != current_input.base {
        return Some("instructions_changed");
    }
    if previous_tools != current_tools {
        return Some("tools_changed");
    }
    if previous_tool_choice != current_tool_choice {
        return Some("tool_choice_changed");
    }
    if previous_parallel_tool_calls != current_parallel_tool_calls {
        return Some("parallel_tool_calls_changed");
    }
    if previous_reasoning != current_reasoning {
        return Some("reasoning_changed");
    }
    if previous_store != current_store {
        return Some("store_changed");
    }
    if previous_stream != current_stream {
        return Some("stream_changed");
    }
    if previous_include != current_include {
        return Some("include_changed");
    }
    if previous_service_tier != current_service_tier {
        return Some("service_tier_changed");
    }
    if previous_prompt_cache_key != current_prompt_cache_key {
        return Some("prompt_cache_key_changed");
    }
    if previous_text != current_text {
        return Some("text_changed");
    }
    None
}

fn turn_metadata_header_from_options(options: &ApiResponsesOptions) -> Option<&str> {
    options
        .extra_headers
        .get(X_CODEX_TURN_METADATA_HEADER)
        .and_then(|value| value.to_str().ok())
}

fn subagent_header_value(session_source: &SessionSource) -> Option<String> {
    let SessionSource::SubAgent(subagent_source) = session_source else {
        return None;
    };
    Some(match subagent_source {
        SubAgentSource::Review => "review".to_string(),
        SubAgentSource::Compact => "compact".to_string(),
        SubAgentSource::ThreadSpawn { .. } => "collab_spawn".to_string(),
        SubAgentSource::Other(label) => label.clone(),
    })
}

fn parent_thread_id_header_value(session_source: &SessionSource) -> Option<String> {
    let SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id, ..
    }) = session_source
    else {
        return None;
    };
    Some(parent_thread_id.to_string())
}

/// Builds the extra headers attached to Responses API requests.
///
/// These headers implement Codex-specific conventions:
///
/// - `x-codex-beta-features`: comma-separated beta feature keys enabled for the session.
/// - `x-codex-turn-state`: sticky routing token captured earlier in the turn.
/// - `x-codex-turn-metadata`: optional per-turn metadata for observability.
fn build_responses_headers(
    beta_features_header: Option<&str>,
    turn_state: Option<&Arc<OnceLock<String>>>,
    turn_metadata_header: Option<&HeaderValue>,
) -> ApiHeaderMap {
    let mut headers = ApiHeaderMap::new();
    if let Some(value) = beta_features_header
        && !value.is_empty()
        && let Ok(header_value) = HeaderValue::from_str(value)
    {
        headers.insert("x-codex-beta-features", header_value);
    }
    if let Some(turn_state) = turn_state
        && let Some(state) = turn_state.get()
        && let Ok(header_value) = HeaderValue::from_str(state)
    {
        headers.insert(X_CODEX_TURN_STATE_HEADER, header_value);
    }
    if let Some(header_value) = turn_metadata_header {
        headers.insert(X_CODEX_TURN_METADATA_HEADER, header_value.clone());
    }
    headers
}

fn service_tier_for_wire(
    provider: &ModelProviderInfo,
    service_tier: Option<String>,
) -> Option<String> {
    if !provider.is_openai() {
        return None;
    }

    service_tier.map(ServiceTier::normalize_request_value)
}

fn map_response_stream<S>(
    api_stream: S,
    otel_manager: OtelManager,
    cache_trace: Option<cache_trace::Pending>,
) -> (ResponseStream, oneshot::Receiver<LastResponse>)
where
    S: futures::Stream<Item = std::result::Result<ResponseEvent, ApiError>>
        + Unpin
        + Send
        + 'static,
{
    let (tx_event, rx_event) = mpsc::channel::<Result<ResponseEvent>>(1600);
    let (tx_last_response, rx_last_response) = oneshot::channel::<LastResponse>();
    let consumer_dropped = tokio_util::sync::CancellationToken::new();
    let consumer_dropped_for_stream = consumer_dropped.clone();

    tokio::spawn(async move {
        let mut tx_last_response = Some(tx_last_response);
        let mut cache_trace = cache_trace;
        let mut items_added = Vec::new();
        let mut logged_error = false;
        let mut api_stream = api_stream;
        loop {
            let event = tokio::select! {
                _ = consumer_dropped.cancelled() => return,
                event = api_stream.next() => event,
            };
            let Some(event) = event else {
                break;
            };
            match event {
                Ok(ResponseEvent::OutputItemDone(item)) => {
                    items_added.push(item.clone());
                    if tx_event
                        .send(Ok(ResponseEvent::OutputItemDone(item)))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Ok(ResponseEvent::Completed {
                    response_id,
                    token_usage,
                    reported_cached_tokens,
                    end_turn,
                    reasoning_removals,
                }) => {
                    if let Some(trace) = cache_trace.take() {
                        trace.complete(
                            &response_id,
                            token_usage.as_ref(),
                            reported_cached_tokens,
                            reasoning_removals.as_ref(),
                            &items_added,
                        );
                    }
                    if let Some(usage) = &token_usage {
                        otel_manager.sse_event_completed(
                            usage.input_tokens,
                            usage.output_tokens,
                            reported_cached_tokens,
                            Some(usage.reasoning_output_tokens),
                            usage.total_tokens,
                        );
                    }
                    if let Some(tx_last_response) = tx_last_response.take() {
                        let _ = tx_last_response.send(LastResponse {
                            response_id: response_id.clone(),
                            items_added: std::mem::take(&mut items_added),
                        });
                    }
                    if tx_event
                        .send(Ok(ResponseEvent::Completed {
                            response_id,
                            token_usage,
                            reported_cached_tokens,
                            end_turn,
                            reasoning_removals,
                        }))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Ok(event) => {
                    if tx_event.send(Ok(event)).await.is_err() {
                        return;
                    }
                }
                Err(err) => {
                    let mapped = map_api_error(err);
                    if !logged_error {
                        otel_manager.see_event_completed_failed(&mapped);
                        logged_error = true;
                    }
                    if tx_event.send(Err(mapped)).await.is_err() {
                        return;
                    }
                }
            }
        }
    });

    (
        ResponseStream {
            endpoint_sha256: None,
            compact_input: None,
            rx_event,
            consumer_dropped: consumer_dropped_for_stream,
        },
        rx_last_response,
    )
}

/// Handles a 401 response by optionally refreshing ChatGPT tokens once.
///
/// When refresh succeeds, the caller should retry the API call; otherwise
/// the mapped `CodexErr` is returned to the caller.
async fn handle_unauthorized(
    transport: TransportError,
    auth_recovery: &mut Option<UnauthorizedRecovery>,
) -> Result<()> {
    if let Some(recovery) = auth_recovery
        && recovery.has_next()
    {
        return match recovery.next().await {
            Ok(_) => Ok(()),
            Err(RefreshTokenError::Permanent(failed)) => Err(CodexErr::RefreshTokenFailed(failed)),
            Err(RefreshTokenError::Transient(other)) => Err(CodexErr::Io(other)),
        };
    }

    Err(map_api_error(ApiError::Transport(transport)))
}

struct ApiTelemetry {
    otel_manager: OtelManager,
    http_sends: AtomicU64,
}

impl ApiTelemetry {
    fn new(otel_manager: OtelManager) -> Self {
        Self {
            otel_manager,
            http_sends: AtomicU64::new(0),
        }
    }
}

impl RequestTelemetry for ApiTelemetry {
    fn on_request(
        &self,
        attempt: u64,
        status: Option<HttpStatusCode>,
        error: Option<&TransportError>,
        duration: Duration,
    ) {
        self.http_sends.fetch_add(1, Ordering::Relaxed);
        let error_message = error.map(std::string::ToString::to_string);
        self.otel_manager.record_api_request(
            attempt,
            status.map(|s| s.as_u16()),
            error_message.as_deref(),
            duration,
        );
    }
}

impl SseTelemetry for ApiTelemetry {
    fn on_sse_poll(
        &self,
        result: &std::result::Result<
            Option<std::result::Result<Event, EventStreamError<TransportError>>>,
            tokio::time::error::Elapsed,
        >,
        duration: Duration,
    ) {
        self.otel_manager.log_sse_event(result, duration);
    }
}

impl WebsocketTelemetry for ApiTelemetry {
    fn on_ws_request(&self, duration: Duration, error: Option<&ApiError>) {
        let error_message = error.map(std::string::ToString::to_string);
        self.otel_manager
            .record_websocket_request(duration, error_message.as_deref());
    }

    fn on_ws_event(
        &self,
        result: &std::result::Result<Option<std::result::Result<Message, Error>>, ApiError>,
        duration: Duration,
    ) {
        self.otel_manager.record_websocket_event(result, duration);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CodexAuth;
    use crate::model_provider_info::OLLAMA_OSS_PROVIDER_ID;
    use crate::model_provider_info::built_in_model_providers;
    use codex_api::common::OpenAiVerbosity;
    use codex_api::common::TextControls;
    use codex_protocol::models::ContentItem;
    use codex_protocol::models::FunctionCallOutputPayload;
    use core_test_support::responses::WebSocketTestServer;
    use core_test_support::responses::start_websocket_server;
    use core_test_support::skip_if_no_network_unless_localhost;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::sync::oneshot;

    type RequestMutation = fn(&mut ResponseCreateWsRequest);

    #[test]
    fn ultra_reasoning_uses_max_for_requests() {
        assert_eq!(
            (
                reasoning_effort_for_request(ReasoningEffortConfig::Ultra),
                reasoning_effort_for_request(ReasoningEffortConfig::High),
            ),
            (ReasoningEffortConfig::Max, ReasoningEffortConfig::High)
        );
    }

    #[test]
    fn service_tier_for_wire_maps_only_openai_provider() {
        let providers = built_in_model_providers();
        let openai = providers.get("openai").expect("openai provider");
        let ollama = providers
            .get(OLLAMA_OSS_PROVIDER_ID)
            .expect("ollama provider");

        assert_eq!(
            service_tier_for_wire(openai, Some("flex".to_string())),
            Some("flex".to_string())
        );
        assert_eq!(
            service_tier_for_wire(openai, Some("fast".to_string())),
            Some("priority".to_string())
        );
        assert_eq!(
            service_tier_for_wire(openai, Some("experimental-tier-id".to_string())),
            Some("experimental-tier-id".to_string())
        );
        assert_eq!(service_tier_for_wire(openai, None), None);
        assert_eq!(
            service_tier_for_wire(ollama, Some("flex".to_string())),
            None
        );
    }

    #[tokio::test]
    async fn dropping_mapped_response_stream_cancels_provider_stream() {
        struct PendingApiStream {
            dropped: Option<oneshot::Sender<()>>,
        }

        impl futures::Stream for PendingApiStream {
            type Item = std::result::Result<ResponseEvent, ApiError>;

            fn poll_next(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
            ) -> std::task::Poll<Option<Self::Item>> {
                std::task::Poll::Pending
            }
        }

        impl Drop for PendingApiStream {
            fn drop(&mut self) {
                if let Some(dropped) = self.dropped.take() {
                    let _ = dropped.send(());
                }
            }
        }

        let (dropped_tx, dropped_rx) = oneshot::channel();
        let (stream, _last_response_rx) = map_response_stream(
            PendingApiStream {
                dropped: Some(dropped_tx),
            },
            test_otel_manager(),
            None,
        );

        drop(stream);

        let drop_result = tokio::time::timeout(Duration::from_secs(1), dropped_rx).await;
        assert!(matches!(drop_result, Ok(Ok(()))));
    }

    #[tokio::test]
    async fn mapped_response_stream_completion_populates_last_response() {
        let item = assistant_message_item("msg-1", "hello");
        let api_stream = futures::stream::iter(vec![
            Ok(ResponseEvent::OutputItemDone(item.clone())),
            Ok(ResponseEvent::Completed {
                reasoning_removals: None,
                response_id: "resp-1".to_string(),
                token_usage: None,
                reported_cached_tokens: None,
                end_turn: Some(true),
            }),
        ]);
        let (mut stream, last_response_rx) =
            map_response_stream(api_stream, test_otel_manager(), None);

        while let Some(event) = stream.next().await {
            if matches!(event, Ok(ResponseEvent::Completed { .. })) {
                break;
            }
        }

        assert_eq!(
            last_response_rx.await.ok(),
            Some(LastResponse {
                response_id: "resp-1".to_string(),
                items_added: vec![item],
            })
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cached_websocket_connection_is_scoped_by_provider_and_auth_mode() {
        skip_if_no_network_unless_localhost!();

        let server = start_websocket_server(vec![Vec::new(), Vec::new()]).await;
        let provider = test_websocket_provider(&server);
        let client = test_model_client(provider.clone());
        let mut other_provider = provider.clone();
        other_provider.name = "other-provider".to_string();
        let owner = CoreAuthProvider::default().socket_auth(Some(AuthMode::ApiKey));
        for (other, other_auth) in [
            (&other_provider, owner),
            (
                &provider,
                CoreAuthProvider::default().socket_auth(Some(AuthMode::Chatgpt)),
            ),
        ] {
            client.store_cached_websocket_connection(CachedWebsocketConnection {
                generation: 0,
                provider: provider.clone(),
                auth: owner,
                connection: connect_test_websocket(&provider).await,
                continuation: Some(WebsocketContinuation {
                    request: ws_request(Vec::new()),
                    response: LastResponse {
                        response_id: "prior".into(),
                        items_added: vec![],
                    },
                }),
            });
            assert!(
                client
                    .take_cached_websocket_connection(other, other_auth)
                    .is_none()
            );
            assert!(
                client
                    .take_cached_websocket_connection(&provider, owner)
                    .is_none()
            );
        }

        server.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fallback_transport_clears_cached_websocket_connection() {
        skip_if_no_network_unless_localhost!();

        let server = start_websocket_server(vec![Vec::new()]).await;
        let provider = test_websocket_provider(&server);
        let client = test_model_client(provider.clone());
        let connection = connect_test_websocket(&provider).await;

        client.store_cached_websocket_connection(CachedWebsocketConnection {
            generation: 0,
            provider: provider.clone(),
            auth: CoreAuthProvider::default().socket_auth(Some(AuthMode::ApiKey)),
            connection,
            continuation: None,
        });
        let mut session = client.new_session();
        assert!(session.try_switch_fallback_transport(
            &test_otel_manager(),
            &CodexErr::Stream("test disconnect".into(), None),
            true,
        ));
        assert!(
            client
                .take_cached_websocket_connection(
                    &provider,
                    CoreAuthProvider::default().socket_auth(Some(AuthMode::ApiKey))
                )
                .is_none()
        );

        server.shutdown().await;
    }

    #[tokio::test]
    async fn recovery_respects_server_delay_and_rejects_late_socket_returns() {
        skip_if_no_network_unless_localhost!();
        let server = start_websocket_server(vec![Vec::new()]).await;
        let provider = test_websocket_provider(&server);
        let client = test_model_client(provider.clone());
        let mut owner = client.new_session();
        owner.cache_operation = CacheOperation::Work;
        owner.connection = Some(connect_test_websocket(&provider).await);
        owner.request_auth = Some(CoreAuthProvider::default().socket_auth(Some(AuthMode::ApiKey)));
        let staged = owner.take_completed_ordinary_websocket().unwrap();
        let mut session = client.new_session();
        let otel = test_otel_manager();
        let error = CodexErr::Stream("disconnect".into(), Some(Duration::from_secs(420)));
        tokio::time::pause();
        assert!(session.try_switch_fallback_transport(&otel, &error, true));
        tokio::time::advance(WEBSOCKET_FALLBACK_COOLDOWN).await;
        session.retry_websocket_at_request_start();
        assert!(session.http_fallback.is_some());
        assert!(!session.try_switch_fallback_transport(&otel, &error, true));
        tokio::time::advance(Duration::from_secs(120)).await;
        let mut title = client.new_one_shot_session(provider);
        title.retry_websocket_at_request_start();
        assert!(client.websocket_state().fallback.is_some());
        session.retry_websocket_at_request_start();
        assert!(session.http_fallback.is_none());
        assert_eq!(
            session.continuation_reset_reason,
            Some("websocket_recovered")
        );
        client.store_cached_websocket_connection(staged);
        assert!(client.websocket_state().cached.is_none());
        tokio::time::resume();
        server.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn clear_websocket_continuation_keeps_physical_connection_cacheable() {
        skip_if_no_network_unless_localhost!();

        let server = start_websocket_server(vec![Vec::new()]).await;
        let provider = test_websocket_provider(&server);
        let client = test_model_client(provider.clone());
        let connection = connect_test_websocket(&provider).await;

        {
            let mut session = client.new_session();
            session.connection = Some(connection);
            session.request_auth =
                Some(CoreAuthProvider::default().socket_auth(Some(AuthMode::ApiKey)));
            session.websocket_last_request = Some(ws_request(vec![user_message_item("hello")]));
            let (_pending_tx, pending_rx) = oneshot::channel();
            session.websocket_last_response = Some(WebsocketResponse::Pending(pending_rx));

            session.clear_websocket_continuation();
        }

        assert!(
            client
                .take_cached_websocket_connection(
                    &provider,
                    CoreAuthProvider::default().socket_auth(Some(AuthMode::ApiKey))
                )
                .is_some()
        );

        server.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reset_after_compaction_caches_only_completed_connections() {
        skip_if_no_network_unless_localhost!();

        for completed in [false, true] {
            let server = start_websocket_server(vec![Vec::new()]).await;
            let provider = test_websocket_provider(&server);
            let client = test_model_client(provider.clone());
            {
                let mut session = client.new_session();
                session.connection = Some(connect_test_websocket(&provider).await);
                session.request_auth =
                    Some(CoreAuthProvider::default().socket_auth(Some(AuthMode::ApiKey)));
                session.websocket_last_request = Some(ws_request(vec![user_message_item("notes")]));
                let (sender, receiver) = oneshot::channel();
                if completed {
                    sender
                        .send(LastResponse {
                            response_id: "complete".into(),
                            items_added: vec![],
                        })
                        .unwrap();
                }
                session.websocket_last_response = Some(WebsocketResponse::Pending(receiver));
                session.reset_after_compaction();
            }
            assert_eq!(
                client
                    .take_cached_websocket_connection(
                        &provider,
                        CoreAuthProvider::default().socket_auth(Some(AuthMode::ApiKey))
                    )
                    .is_some(),
                completed,
            );
            server.shutdown().await;
        }
    }

    #[test]
    fn incremental_items_preserve_prefix_when_steer_appends_after_committed_response() {
        let initial_user = user_message_item("initial prompt");
        let assistant = assistant_message_item("msg-1", "working on it");
        let tool_output = function_call_output_item("call-1", "tool complete");
        let steer = user_message_item("steer: prefer focused tests");

        let previous_request = ws_request(vec![initial_user.clone()]);
        let last_response = LastResponse {
            response_id: "resp-1".to_string(),
            items_added: vec![assistant.clone()],
        };
        let session = test_client_session(previous_request);

        let post_steer_request = ws_request(vec![
            initial_user.clone(),
            assistant.clone(),
            tool_output.clone(),
            steer.clone(),
        ]);

        assert_eq!(
            session.get_incremental_items(&post_steer_request, &last_response.items_added),
            Ok(vec![tool_output.clone(), steer.clone()])
        );

        let reordered_request = ws_request(vec![initial_user, steer, assistant, tool_output]);

        assert_eq!(
            session.get_incremental_items(&reordered_request, &last_response.items_added),
            Err(NonIncrementalReason::InputMismatch {
                previous: "message",
                current: "message"
            })
        );
    }

    #[test]
    fn incremental_items_allows_empty_delta() {
        let initial_user = user_message_item("initial prompt");
        let request = ws_request(vec![initial_user]);
        let session = test_client_session(request.clone());

        assert_eq!(session.get_incremental_items(&request, &[]), Ok(Vec::new()));
    }

    #[test]
    fn incremental_items_ignore_request_scoped_transport_fields() {
        let initial_user = user_message_item("initial prompt");
        let next_user = user_message_item("next prompt");
        let previous_request = ws_request(vec![initial_user.clone()]);
        let session = test_client_session(previous_request);
        let mut request = ws_request(vec![initial_user, next_user.clone()]);

        request.previous_response_id = Some("resp-ignored".to_string());
        request.generate = Some(false);
        request.client_metadata = Some(HashMap::from([(
            "x-codex-turn-state".to_string(),
            "turn-state".to_string(),
        )]));

        assert_eq!(
            session.get_incremental_items(&request, &[]),
            Ok(vec![next_user])
        );
    }

    #[test]
    fn incremental_items_rejects_changed_request_properties() {
        let initial_user = user_message_item("initial prompt");
        let next_user = user_message_item("next prompt");

        let cases: Vec<(&str, RequestMutation)> = vec![
            ("model", |request| request.model = "other-model".to_string()),
            ("instructions", |request| {
                request.input.base = Some(BaseInstructionsMessage::new(
                    "msg_test".into(),
                    "changed instructions",
                ));
            }),
            ("tools", |request| {
                request.tools = vec![json!({
                    "type": "function",
                    "name": "lookup",
                    "parameters": {"type": "object"}
                })];
            }),
            ("tool_choice", |request| {
                request.tool_choice = "none".to_string();
            }),
            ("parallel_tool_calls", |request| {
                request.parallel_tool_calls = !request.parallel_tool_calls;
            }),
            ("reasoning", |request| {
                request.reasoning = Some(Reasoning {
                    effort: Some(ReasoningEffortConfig::High),
                    summary: Some(ReasoningSummaryConfig::Detailed),
                });
            }),
            ("store", |request| request.store = !request.store),
            ("stream", |request| request.stream = !request.stream),
            ("include", |request| {
                request.include = vec!["reasoning.encrypted_content".to_string()];
            }),
            ("service_tier", |request| {
                request.service_tier = Some("priority".to_string());
            }),
            ("prompt_cache_key", |request| {
                request.prompt_cache_key = Some("other-thread".to_string());
            }),
            ("text", |request| {
                request.text = Some(TextControls {
                    verbosity: Some(OpenAiVerbosity::High),
                    format: None,
                });
            }),
        ];

        for (name, mutate) in cases {
            let previous_request = ws_request(vec![initial_user.clone()]);
            let session = test_client_session(previous_request);
            let mut request = ws_request(vec![initial_user.clone(), next_user.clone()]);
            mutate(&mut request);

            assert_eq!(
                session
                    .get_incremental_items(&request, &[])
                    .unwrap_err()
                    .as_str(),
                format!("{name}_changed")
            );
        }
    }

    fn assistant_message_item(id: &str, text: &str) -> ResponseItem {
        ResponseItem::Message {
            encrypted_content: None,
            status: None,
            id: Some(id.to_string()),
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

    fn user_message_item(text: &str) -> ResponseItem {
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

    fn function_call_output_item(call_id: &str, output: &str) -> ResponseItem {
        ResponseItem::FunctionCallOutput {
            call_id: call_id.to_string(),
            output: FunctionCallOutputPayload::from_text(output.to_string()),
        }
    }

    fn ws_request(input: Vec<ResponseItem>) -> ResponseCreateWsRequest {
        ResponseCreateWsRequest {
            model: "test-model".to_string(),
            previous_response_id: None,
            input: input.into(),
            tools: Vec::new(),
            tool_choice: "auto".to_string(),
            parallel_tool_calls: false,
            reasoning: None,
            store: false,
            stream: true,
            include: Vec::new(),
            service_tier: None,
            prompt_cache_key: Some("test-thread".to_string()),
            text: None,
            generate: None,
            client_metadata: None,
        }
    }

    fn test_client_session(previous_request: ResponseCreateWsRequest) -> ModelClientSession {
        let provider = built_in_model_providers()
            .get("openai")
            .expect("openai provider")
            .clone();
        let client = ModelClient::new(
            None,
            ThreadId::new(),
            provider,
            SessionSource::Exec,
            None,
            crate::config::types::ResponsesTransport::Auto,
            false,
            false,
            None,
            /*output_token_replay_enabled*/ false,
        );
        let mut session = client.new_session();
        session.websocket_last_request = Some(previous_request);
        session
    }

    fn test_websocket_provider(server: &WebSocketTestServer) -> ModelProviderInfo {
        ModelProviderInfo {
            name: "test-websocket-provider".to_string(),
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

    fn test_model_client(provider: ModelProviderInfo) -> ModelClient {
        ModelClient::new(
            Some(AuthManager::from_auth_for_testing(CodexAuth::from_api_key(
                "Test API Key",
            ))),
            ThreadId::new(),
            provider,
            SessionSource::Exec,
            None,
            crate::config::types::ResponsesTransport::Auto,
            false,
            false,
            None,
            /*output_token_replay_enabled*/ false,
        )
    }

    async fn connect_test_websocket(provider: &ModelProviderInfo) -> ApiWebSocketConnection {
        let request_auth =
            resolve_request_auth(Some(CodexAuth::from_api_key("Test API Key")), provider)
                .expect("resolve websocket auth");
        let api_provider = provider
            .to_api_provider(request_auth.auth_mode)
            .expect("api provider");
        ApiWebSocketResponsesClient::new(api_provider, request_auth.provider)
            .connect(ApiHeaderMap::new(), default_headers(), None, None)
            .await
            .expect("connect websocket")
    }

    fn test_otel_manager() -> OtelManager {
        OtelManager::new(
            ThreadId::new(),
            "test-model",
            "test-model",
            None,
            None,
            None,
            false,
            "test".to_string(),
            SessionSource::Exec,
        )
    }
}
