use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedSender;

use modesty_rsi::TirHopRecord;

use crate::error::LlmError;
use crate::events::{BasaltStatus, StreamEvent};
use crate::probe::SharedProbe;
use crate::running_model;
use crate::tool_adapt::{self, ModelProfile};
use crate::transport::{BoxFuture, LlmTransport};
use crate::types::{
    BasaltRequestOptions, ChatMessage, LlmClientConfig, ModelInfo, RouterApiKeys, ThinkingLevel,
    TurnCompletion,
};

/// True when a completed stream is actually an in-stream provider error delivered over
/// HTTP 200 (e.g. Barbatos emits `ContentDelta("\n[barbatos qwen4 error: ...]")` with
/// `finish_reason="error"` instead of an SSE error envelope).
pub fn is_inline_provider_error(finish_reason: Option<&str>, content: &str) -> bool {
    finish_reason == Some("error")
        || (content.trim_start().starts_with("[barbatos")
            && content.to_ascii_lowercase().contains("error:"))
}

/// Classify an in-stream provider error into a typed [`LlmError`]. Context-overflow wording
/// maps to [`LlmError::ContextOverflow`] so the turn loop can compact and retry instead of
/// persisting the error text as an assistant reply.
pub fn classify_in_stream_error(
    provider: &str,
    finish_reason: Option<&str>,
    content: &str,
) -> Option<LlmError> {
    if !is_inline_provider_error(finish_reason, content) {
        return None;
    }
    let snippet: String = content.trim().chars().take(280).collect();
    Some(if crate::error::is_context_overflow_text(content) {
        if snippet.is_empty() {
            LlmError::ContextOverflow {
                provider: provider.to_string(),
                status: 200,
                body: "in-stream context overflow".to_string(),
            }
        } else {
            LlmError::ContextOverflow {
                provider: provider.to_string(),
                status: 200,
                body: snippet,
            }
        }
    } else {
        LlmError::HttpStatus {
            provider: provider.to_string(),
            status: 200,
            body: if snippet.is_empty() {
                "in-stream provider error".to_string()
            } else {
                snippet
            },
        }
    })
}

/// Build a Bearer `Authorization` header value marked sensitive so tokens are never logged.
pub(crate) fn bearer_auth_header(token: &str) -> reqwest::header::HeaderValue {
    let mut hv = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
        .unwrap_or_else(|_| reqwest::header::HeaderValue::from_static(""));
    hv.set_sensitive(true);
    hv
}

pub(crate) fn cloud_header_timeout_secs() -> u64 {
    std::env::var("MODESTY_CLOUD_HEADER_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| s.clamp(15, 300))
        .unwrap_or(90)
}

fn cloud_sse_stall_secs() -> u64 {
    std::env::var("MODESTY_CLOUD_SSE_STALL_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| s.clamp(15, 300))
        .unwrap_or(90)
}

#[derive(Debug, Clone)]
struct BasaltEndpoints {
    base_url: String,
    status_url: String,
    models_url: String,
    chat_url: String,
    /// Modesty found this server by itself. It gets no key, token or folder name.
    found: bool,
}

impl BasaltEndpoints {
    fn from_base_url(raw: &str) -> Self {
        let base = raw.trim().trim_end_matches('/').to_string();
        Self {
            status_url: format!("{base}/status"),
            models_url: format!("{base}/models"),
            chat_url: format!("{base}/chat/completions"),
            base_url: base,
            found: false,
        }
    }
}

/// How long the engine may take to answer a status or model list request.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a status answer is reused without asking the engine again.
const STATUS_FRESH_FOR: Duration = Duration::from_millis(1500);
/// OpenRouter's router over its free models, the only kind an account without credit can use.
const OPENROUTER_FREE_MODEL: &str = "openrouter/openrouter/free";
const OPENROUTER_MODELS_URL: &str = "https://openrouter.ai/api/v1/models";
/// How long OpenRouter's public model list (about 1 MB) is reused while someone searches it.
const OPENROUTER_CATALOG_FRESH_FOR: Duration = Duration::from_secs(600);

/// A model list and when it was fetched.
type CachedCatalog = (Instant, Vec<ModelInfo>);

pub struct BasaltClient {
    pub(crate) config: LlmClientConfig,
    pub(crate) http: reqwest::Client,
    pub(crate) external_http: reqwest::Client,
    kernel_token_header: Option<reqwest::header::HeaderValue>,
    /// Starts as `config.tir_mode`. Shared by all clones, like the endpoints.
    tir_mode: Arc<std::sync::RwLock<String>>,
    default_cwd_header: Option<reqwest::header::HeaderValue>,
    tir_worker_header: Option<reqwest::header::HeaderValue>,
    pub(crate) router_keys: Arc<std::sync::RwLock<RouterApiKeys>>,
    local_api_key: Arc<std::sync::RwLock<Option<String>>>,
    transport_override: Arc<std::sync::RwLock<Option<Arc<dyn LlmTransport>>>>,
    pub(crate) cloud_sse_stall_ms: Arc<AtomicU64>,
    endpoints: Arc<std::sync::RwLock<BasaltEndpoints>>,
    status_probe: SharedProbe<BasaltStatus>,
    /// The engine's own model list, asked for on every call but shared by callers that overlap.
    models_probe: SharedProbe<Vec<ModelInfo>>,
    openrouter_catalog: Arc<tokio::sync::Mutex<Option<CachedCatalog>>>,
}

/// The models in OpenRouter's public list that Modesty can use: they answer in text and call
/// tools. `~` names are aliases of other entries.
fn parse_openrouter_catalog(list: &Value) -> Vec<ModelInfo> {
    let has = |value: Option<&Value>, wanted: &str| {
        value
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|v| v == wanted))
    };
    let free = |m: &Value| {
        ["/pricing/prompt", "/pricing/completion"]
            .iter()
            .all(|p| m.pointer(p).and_then(Value::as_str) == Some("0"))
    };
    let entries = list.get("data").and_then(Value::as_array);
    entries
        .into_iter()
        .flatten()
        .filter(|m| {
            has(m.get("supported_parameters"), "tools")
                && has(m.pointer("/architecture/output_modalities"), "text")
        })
        .filter_map(|m| {
            let id = m.get("id")?.as_str()?;
            if id.is_empty() || id.starts_with('~') {
                return None;
            }
            let name = m.get("name").and_then(Value::as_str).unwrap_or(id);
            let price = if free(m) { "Free · " } else { "" };
            Some(ModelInfo {
                id: format!("openrouter/{id}"),
                owned_by: "openrouter".to_string(),
                max_model_len: m.get("context_length").and_then(Value::as_u64),
                loaded: true,
                provider: Some("openrouter".to_string()),
                note: Some(format!("OpenRouter · {price}{name}")),
            })
        })
        .collect()
}

impl Clone for BasaltClient {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            http: self.http.clone(),
            external_http: self.external_http.clone(),
            kernel_token_header: self.kernel_token_header.clone(),
            tir_mode: self.tir_mode.clone(),
            default_cwd_header: self.default_cwd_header.clone(),
            tir_worker_header: self.tir_worker_header.clone(),
            router_keys: self.router_keys.clone(),
            local_api_key: self.local_api_key.clone(),
            transport_override: self.transport_override.clone(),
            cloud_sse_stall_ms: self.cloud_sse_stall_ms.clone(),
            endpoints: self.endpoints.clone(),
            status_probe: SharedProbe::new(STATUS_FRESH_FOR),
            models_probe: SharedProbe::new(Duration::ZERO),
            openrouter_catalog: self.openrouter_catalog.clone(),
        }
    }
}

fn build_pooled_http_client(connect_timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .tcp_nodelay(true)
        .pool_max_idle_per_host(16)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

#[derive(Default)]
pub(crate) struct StreamTelemetry {
    pub(crate) tir_hops: Vec<TirHopRecord>,
    pub(crate) kv_rollbacks: u32,
    pub(crate) kv_tokens_reclaimed: u64,
    pub(crate) kv_folds: u32,
    pub(crate) kv_tokens_saved: u64,
}

impl BasaltClient {
    pub fn new(config: impl Into<LlmClientConfig>) -> Self {
        let config = config.into();
        let kernel_token_header = config.load_kernel_token().and_then(|token| {
            reqwest::header::HeaderValue::from_str(&token)
                .ok()
                .map(|mut v| {
                    v.set_sensitive(true);
                    v
                })
        });
        // Never send an unresolved `secret://...` vault handle verbatim as a raw bearer token.
        let initial_local_key = config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty() && !k.starts_with("secret://"))
            .map(ToString::to_string);
        let tir_mode = Arc::new(std::sync::RwLock::new(config.tir_mode.clone()));
        let default_cwd_header = reqwest::header::HeaderValue::from_str(&config.cwd).ok();
        if config
            .tir_worker
            .as_deref()
            .is_some_and(|w| !w.trim().is_empty())
            && config.tir_worker_name().is_none()
        {
            tracing::warn!(
                "ignoring tir_worker: the name must be 1-32 characters of a-z, 0-9, - or _"
            );
        }
        let tir_worker_header = config
            .tir_worker_name()
            .and_then(|name| reqwest::header::HeaderValue::from_str(&name).ok());
        let http = build_pooled_http_client(Duration::from_secs(10));
        let external_http = build_pooled_http_client(Duration::from_secs(15));
        let endpoints = Arc::new(std::sync::RwLock::new(BasaltEndpoints::from_base_url(
            &config.base_url,
        )));
        Self {
            endpoints,
            config,
            http,
            external_http,
            kernel_token_header,
            tir_mode,
            default_cwd_header,
            tir_worker_header,
            router_keys: Arc::new(std::sync::RwLock::new(RouterApiKeys::default())),
            local_api_key: Arc::new(std::sync::RwLock::new(initial_local_key)),
            transport_override: Arc::new(std::sync::RwLock::new(None)),
            cloud_sse_stall_ms: Arc::new(AtomicU64::new(cloud_sse_stall_secs() * 1000)),
            status_probe: SharedProbe::new(STATUS_FRESH_FOR),
            models_probe: SharedProbe::new(Duration::ZERO),
            openrouter_catalog: Arc::default(),
        }
    }

    /// Update the base URL (e.g. `http://127.0.0.1:8012/v1`) across all clones of this client
    /// without restarting the process, and invalidate any cached status.
    pub fn set_base_url(&self, base_url: &str) {
        self.set_endpoints(BasaltEndpoints::from_base_url(base_url));
    }

    /// Like [`Self::set_base_url`], for a server that nobody set up in Modesty. Whatever listens
    /// there gets no key, token or folder name.
    pub fn use_found_server(&self, base_url: &str) {
        self.set_endpoints(BasaltEndpoints {
            found: true,
            ..BasaltEndpoints::from_base_url(base_url)
        });
    }

    fn set_endpoints(&self, next: BasaltEndpoints) {
        if next.base_url.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.endpoints.write() {
            *guard = next;
        }
        self.invalidate_status_cache();
    }

    /// The server in use was found, nobody set it up in Modesty.
    pub fn on_found_server(&self) -> bool {
        self.endpoints.read().map_or(true, |e| e.found)
    }

    /// Who runs the tools: the engine itself (`kernel_merge`) or Modesty (`off`). Setup changes
    /// this together with the base URL when it starts another kind of engine.
    pub fn set_tir_mode(&self, tir_mode: &str) {
        if let Ok(mut guard) = self.tir_mode.write() {
            *guard = tir_mode.trim().to_string();
        }
        self.invalidate_status_cache();
    }

    pub fn tir_mode(&self) -> String {
        self.tir_mode
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.config.tir_mode.clone())
    }

    pub fn base_url(&self) -> String {
        self.endpoints
            .read()
            .map(|g| g.base_url.clone())
            .unwrap_or_else(|_| self.config.base_url.trim_end_matches('/').to_string())
    }

    pub(crate) fn status_url(&self) -> String {
        self.endpoints
            .read()
            .map(|g| g.status_url.clone())
            .unwrap_or_else(|_| format!("{}/status", self.config.base_url.trim_end_matches('/')))
    }

    pub(crate) fn models_url(&self) -> String {
        self.endpoints
            .read()
            .map(|g| g.models_url.clone())
            .unwrap_or_else(|_| format!("{}/models", self.config.base_url.trim_end_matches('/')))
    }

    pub(crate) fn chat_url(&self) -> String {
        self.endpoints
            .read()
            .map(|g| g.chat_url.clone())
            .unwrap_or_else(|_| {
                format!(
                    "{}/chat/completions",
                    self.config.base_url.trim_end_matches('/')
                )
            })
    }

    pub fn invalidate_status_cache(&self) {
        self.status_probe.invalidate();
        self.models_probe.invalidate();
    }

    /// Construct a `BasaltClient` backed by an injected [`LlmTransport`] (e.g. an in-memory double).
    pub fn with_transport(
        config: impl Into<LlmClientConfig>,
        transport: Arc<dyn LlmTransport>,
    ) -> Self {
        let client = Self::new(config);
        client.set_transport_override(Some(transport));
        client
    }

    /// Install or clear an injected [`LlmTransport`] override shared across clones of this client.
    pub fn set_transport_override(&self, transport: Option<Arc<dyn LlmTransport>>) {
        if let Ok(mut guard) = self.transport_override.write() {
            *guard = transport;
        }
    }

    pub(crate) fn active_transport_override(&self) -> Option<Arc<dyn LlmTransport>> {
        self.transport_override.read().ok().and_then(|g| g.clone())
    }

    /// Update the resolved Bearer token for local/gateway requests (never accepts raw `secret://` handles).
    pub fn set_local_api_key(&self, key: Option<String>) {
        let cleaned = key
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !s.starts_with("secret://"));
        if let Ok(mut guard) = self.local_api_key.write() {
            *guard = cleaned;
        }
    }

    pub(crate) fn apply_local_auth(
        &self,
        mut req: reqwest::RequestBuilder,
    ) -> reqwest::RequestBuilder {
        if let Ok(tir) = reqwest::header::HeaderValue::from_str(&self.tir_mode()) {
            req = req.header("X-Basalt-TIR", tir);
        }
        if self.on_found_server() {
            return req;
        }
        if let Some(ref kt) = self.kernel_token_header {
            req = req.header("X-Basalt-Kernel-Token", kt.clone());
        }
        if let Some(ref cwd) = self.default_cwd_header {
            req = req.header("X-Basalt-Cwd", cwd.clone());
        }
        // Only alongside the kernel token: the engine judges a named worker by that token.
        if let (Some(worker), Some(_)) = (&self.tir_worker_header, &self.kernel_token_header) {
            req = req.header("X-Barbatos-Tir-Worker", worker.clone());
        }
        let token = self.local_api_key.read().ok().and_then(|g| g.clone());
        if let Some(tok) = token {
            req.header(reqwest::header::AUTHORIZATION, bearer_auth_header(&tok))
        } else {
            req
        }
    }

    /// Attach only Bearer auth + `X-Basalt-TIR: off`, omitting `X-Basalt-Kernel-Token`,
    /// `X-Basalt-Cwd` and `X-Barbatos-Tir-Worker` so TIR-disabled/guest requests never carry Tier-1 kernel auth.
    pub(crate) fn apply_local_auth_no_tir(
        &self,
        mut req: reqwest::RequestBuilder,
    ) -> reqwest::RequestBuilder {
        req = req.header("X-Basalt-TIR", "off");
        if self.on_found_server() {
            return req;
        }
        let token = self.local_api_key.read().ok().and_then(|g| g.clone());
        if let Some(tok) = token {
            req.header(reqwest::header::AUTHORIZATION, bearer_auth_header(&tok))
        } else {
            req
        }
    }

    pub fn set_router_keys(&self, keys: RouterApiKeys) {
        if let Ok(mut guard) = self.router_keys.write() {
            *guard = keys;
        }
    }

    pub fn router_status(&self) -> Value {
        let keys = self
            .router_keys
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let nous_mode = if keys.nous.is_some() {
            "api_key"
        } else if keys.nous_proxy_url.is_some() {
            "portal_proxy"
        } else {
            "unconfigured"
        };
        json!({
            "local": true,
            "nous": keys.has_nous(),
            "nous_mode": nous_mode,
            "openrouter": keys.openrouter.is_some(),
            "gemini": keys.gemini.is_some(),
        })
    }

    /// Validates whether a requested model route has credentials configured.
    pub fn validate_model_route(&self, model: &str) -> std::result::Result<(), String> {
        let lower = model.trim().to_ascii_lowercase();
        let keys = self
            .router_keys
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        if lower.starts_with("openrouter/") && keys.openrouter.is_none() {
            return Err("OpenRouter API key not configured. Add secret 'openrouter' under scope 'routers' in Vault (or set OPENROUTER_API_KEY).".to_string());
        }
        if lower.starts_with("nous/") && !keys.has_nous() {
            return Err("Nous Portal / API not configured. Start hermes-nous-proxy (NOUS_PROXY_URL) or add secret 'nous' under scope 'routers' in Vault.".to_string());
        }
        if lower.starts_with("gemini/") && keys.gemini.is_none() {
            return Err("Google Gemini API key not configured. Add secret 'gemini' under scope 'routers' in Vault (or set GEMINI_API_KEY).".to_string());
        }
        Ok(())
    }

    /// Resolve the capability & adaptation profile for `model` under this client's `tir_mode`.
    pub fn model_profile(&self, model: &str) -> ModelProfile {
        tool_adapt::ModelProfile::from_model_and_tir_mode(model, &self.tir_mode())
    }

    /// Override the cloud SSE payload-idle stall timeout (primarily for tests).
    pub fn set_cloud_sse_stall_timeout(&self, timeout: Duration) {
        let ms = timeout.as_millis().clamp(50, 300_000) as u64;
        self.cloud_sse_stall_ms.store(ms, Ordering::Relaxed);
    }

    /// Cheaply clone the HTTP client + endpoints for concurrent subagent workers.
    pub fn clone_handle(&self) -> Self {
        Self {
            config: self.config.clone(),
            http: self.http.clone(),
            external_http: self.external_http.clone(),
            kernel_token_header: self.kernel_token_header.clone(),
            tir_mode: self.tir_mode.clone(),
            default_cwd_header: self.default_cwd_header.clone(),
            tir_worker_header: self.tir_worker_header.clone(),
            router_keys: Arc::clone(&self.router_keys),
            local_api_key: Arc::clone(&self.local_api_key),
            transport_override: Arc::clone(&self.transport_override),
            cloud_sse_stall_ms: Arc::clone(&self.cloud_sse_stall_ms),
            endpoints: Arc::clone(&self.endpoints),
            status_probe: SharedProbe::new(STATUS_FRESH_FOR),
            models_probe: SharedProbe::new(Duration::ZERO),
            openrouter_catalog: Arc::clone(&self.openrouter_catalog),
        }
    }

    pub async fn fetch_models(&self, fallback_model: &str) -> Vec<ModelInfo> {
        if let Some(transport) = self.active_transport_override() {
            return transport.fetch_models(fallback_model).await;
        }
        let (status, listed) = tokio::join!(
            self.fetch_status(),
            self.models_probe.fresh(|| self.probe_local_models()),
        );
        self.assemble_models(status, listed.unwrap_or_default(), fallback_model)
            .await
    }

    /// Like [`Self::fetch_models`], but never waits long for an engine that does not answer.
    /// See [`Self::latest_status`].
    pub async fn latest_models(&self, fallback_model: &str) -> Vec<ModelInfo> {
        if let Some(transport) = self.active_transport_override() {
            return transport.fetch_models(fallback_model).await;
        }
        let (status, listed) = tokio::join!(
            self.latest_status(),
            self.models_probe.latest(|| self.probe_local_models()),
        );
        self.assemble_models(status, listed.unwrap_or_default(), fallback_model)
            .await
    }

    /// One request for the engine's own model list. Empty when it does not answer.
    fn probe_local_models(&self) -> impl Future<Output = Vec<ModelInfo>> + Send + 'static {
        let request = self
            .apply_local_auth(self.http.get(self.models_url()))
            .timeout(PROBE_TIMEOUT);
        let tir_mode = self.tir_mode();
        async move {
            let mut models = Vec::new();
            let Ok(resp) = request.send().await else {
                return models;
            };
            if !resp.status().is_success() {
                return models;
            }
            let Ok(v) = resp.json::<Value>().await else {
                return models;
            };
            let Some(arr) = v.get("data").and_then(|x| x.as_array()) else {
                return models;
            };
            for item in arr {
                let Some(id) = item.get("id").and_then(|x| x.as_str()) else {
                    continue;
                };
                let id = id.trim();
                if id.is_empty() {
                    continue;
                }
                let owned_by = item
                    .get("owned_by")
                    .and_then(|x| x.as_str())
                    .unwrap_or("basalt")
                    .to_string();
                let max_model_len = item
                    .get("max_model_len")
                    .or_else(|| item.pointer("/meta/n_ctx"))
                    .and_then(|x| x.as_u64());
                let local_profile =
                    tool_adapt::ModelProfile::from_model_and_tir_mode(id, &tir_mode);
                let note = if local_profile.is_tir {
                    "Local GPU · Basalt TIR v4"
                } else {
                    "Local GPU · OpenAI-compatible"
                };
                models.push(ModelInfo {
                    id: id.to_string(),
                    owned_by,
                    max_model_len,
                    // Filled in from the status by `assemble_models`.
                    loaded: false,
                    provider: Some("local".to_string()),
                    note: Some(note.to_string()),
                });
            }
            models
        }
    }

    async fn assemble_models(
        &self,
        status: BasaltStatus,
        mut models: Vec<ModelInfo>,
        fallback_model: &str,
    ) -> Vec<ModelInfo> {
        let loaded_id = if status.loaded {
            Some(status.model.as_str())
        } else {
            None
        };
        for model in &mut models {
            model.loaded = loaded_id == Some(model.id.as_str());
        }
        if models.is_empty() && !fallback_model.trim().is_empty() {
            models.push(ModelInfo {
                id: fallback_model.to_string(),
                owned_by: "configured".to_string(),
                max_model_len: (status.ctx > 0).then_some(status.ctx),
                loaded: loaded_id == Some(fallback_model),
                provider: Some("local".to_string()),
                note: Some("Configured gateway model".to_string()),
            });
        }

        let keys = self
            .router_keys
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();

        if let Some((nous_base, nous_token)) = keys.nous_endpoint_and_token() {
            let mut added_live = 0usize;
            let preferred_slugs: &[&str] = &[
                "anthropic/claude-opus-4.7",
                "anthropic/claude-sonnet-4.6",
                "anthropic/claude-sonnet-5.5",
                "anthropic/claude-haiku-5.5",
                "openai/gpt-5.4",
                "openai/gpt-5.4-mini",
                "openai/gpt-5.5-pro",
                "openai/gpt-5.3-codex",
                "google/gemini-4-neon",
                "google/gemini-4-hydrogen",
                "google/gemini-3.8-flash",
                "deepseek/deepseek-v4-pro-0813",
                "deepseek/deepseek-v4-flash",
                "qwen/qwen4-max",
                "z-ai/glm-5.4",
                "moonshotai/kimi-pro-latest",
                "thinkingmachines/inkling-2-mini",
            ];
            let mode_note = if keys.nous.is_some() {
                "Nous API"
            } else {
                "Nous Portal"
            };
            if let Ok(resp) = self
                .external_http
                .get(format!("{nous_base}/models"))
                .header(
                    reqwest::header::AUTHORIZATION,
                    bearer_auth_header(&nous_token),
                )
                .timeout(Duration::from_secs(3))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(v) = resp.json::<Value>().await {
                        if let Some(arr) = v.get("data").and_then(|x| x.as_array()) {
                            let mut by_id: std::collections::HashMap<
                                String,
                                (Option<u64>, String),
                            > = std::collections::HashMap::new();
                            let mut fallback_live: Vec<(String, Option<u64>, String)> = Vec::new();
                            for item in arr {
                                let Some(raw_id) = item.get("id").and_then(|x| x.as_str()) else {
                                    continue;
                                };
                                if raw_id.starts_with('~')
                                    || raw_id.contains(":batch")
                                    || raw_id.to_ascii_lowercase().contains("embed")
                                {
                                    continue;
                                }
                                let ctx = item
                                    .get("context_length")
                                    .and_then(|x| x.as_u64())
                                    .or_else(|| item.get("max_model_len").and_then(|x| x.as_u64()));
                                let display = item
                                    .get("name")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or(raw_id)
                                    .to_string();
                                by_id.insert(raw_id.to_string(), (ctx, display.clone()));
                                if fallback_live.len() < 12 {
                                    fallback_live.push((raw_id.to_string(), ctx, display));
                                }
                            }
                            for slug in preferred_slugs {
                                if let Some((ctx, display)) = by_id.get(*slug) {
                                    let full_id = format!("nous/{slug}");
                                    if !models.iter().any(|m| m.id == full_id) {
                                        models.push(ModelInfo {
                                            id: full_id,
                                            owned_by: "nous".to_string(),
                                            max_model_len: *ctx,
                                            loaded: true,
                                            provider: Some("nous".to_string()),
                                            note: Some(format!("{mode_note} · {display}")),
                                        });
                                        added_live += 1;
                                    }
                                }
                            }
                            if added_live == 0 {
                                for (slug, ctx, display) in fallback_live {
                                    let full_id = format!("nous/{slug}");
                                    if !models.iter().any(|m| m.id == full_id) {
                                        models.push(ModelInfo {
                                            id: full_id,
                                            owned_by: "nous".to_string(),
                                            max_model_len: ctx,
                                            loaded: true,
                                            provider: Some("nous".to_string()),
                                            note: Some(format!("{mode_note} · {display}")),
                                        });
                                        added_live += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if added_live == 0 {
                for (id, ctx, note) in [
                    (
                        "nous/anthropic/claude-sonnet-4.6",
                        200_000u64,
                        "Nous Portal · Claude Sonnet",
                    ),
                    ("nous/openai/gpt-5.4", 200_000u64, "Nous Portal · GPT-5.4"),
                    (
                        "nous/google/gemini-4-neon",
                        1_000_000u64,
                        "Nous Portal · Gemini",
                    ),
                    ("nous/z-ai/glm-5.4", 1_000_000u64, "Nous Portal · GLM 5.4"),
                ] {
                    if !models.iter().any(|m| m.id == id) {
                        models.push(ModelInfo {
                            id: id.to_string(),
                            owned_by: "nous".to_string(),
                            max_model_len: Some(ctx),
                            loaded: true,
                            provider: Some("nous".to_string()),
                            note: Some(note.to_string()),
                        });
                    }
                }
            }
        }

        if keys.openrouter.is_some() {
            for (id, ctx, note) in [
                // `-latest` names follow each family, so this list does not go stale.
                (
                    OPENROUTER_FREE_MODEL,
                    200_000u64,
                    "OpenRouter · Free models, picked for you",
                ),
                (
                    "openrouter/~anthropic/claude-sonnet-latest",
                    1_000_000u64,
                    "OpenRouter · Coding & craft",
                ),
                (
                    "openrouter/~anthropic/claude-opus-latest",
                    1_000_000u64,
                    "OpenRouter · Deepest reasoning",
                ),
                (
                    "openrouter/~google/gemini-pro-latest",
                    1_000_000u64,
                    "OpenRouter · Broad general",
                ),
                (
                    "openrouter/~deepseek/deepseek-pro-latest",
                    1_000_000u64,
                    "OpenRouter · Open reasoning",
                ),
            ] {
                if !models.iter().any(|m| m.id == id) {
                    models.push(ModelInfo {
                        id: id.to_string(),
                        owned_by: "openrouter".to_string(),
                        max_model_len: Some(ctx),
                        loaded: true,
                        provider: Some("openrouter".to_string()),
                        note: Some(note.to_string()),
                    });
                }
            }
        }

        if keys.gemini.is_some() {
            for (id, ctx, note) in [
                (
                    "gemini/gemini-4-neon",
                    1_000_000u64,
                    "Google Gemini · 4 Neon (direct)",
                ),
                (
                    "gemini/gemini-2.5-pro",
                    1_000_000u64,
                    "Google Gemini · Deep multimodal",
                ),
                (
                    "gemini/gemini-2.5-flash",
                    1_000_000u64,
                    "Google Gemini · Ultra-fast",
                ),
            ] {
                if !models.iter().any(|m| m.id == id) {
                    models.push(ModelInfo {
                        id: id.to_string(),
                        owned_by: "gemini".to_string(),
                        max_model_len: Some(ctx),
                        loaded: true,
                        provider: Some("gemini".to_string()),
                        note: Some(note.to_string()),
                    });
                }
            }
        }

        models
    }

    /// Return the most recently cached [`BasaltStatus`] and its age without triggering any
    /// network I/O. Used by proprioception turn prologues so status awareness never blocks a turn.
    pub fn cached_status(&self) -> Option<(Duration, BasaltStatus)> {
        self.status_probe.cached()
    }

    /// A live engine status: waits for the engine's answer, up to 10 s. For decisions that
    /// need a real check. Polling clients use [`Self::latest_status`].
    pub async fn fetch_status(&self) -> BasaltStatus {
        if let Some(transport) = self.active_transport_override() {
            return transport.fetch_status().await;
        }
        self.status_probe
            .fresh(|| self.probe_status())
            .await
            .unwrap_or_default()
    }

    /// The engine status for clients that poll. The request is shared by all callers and goes
    /// on in the background, so an engine that does not answer cannot hold them up. A healthy
    /// engine's answer is live. One that stops answering is reported from its last answer for
    /// at most 10 s, and as unreachable after that.
    pub async fn latest_status(&self) -> BasaltStatus {
        if let Some(transport) = self.active_transport_override() {
            return transport.fetch_status().await;
        }
        self.status_probe
            .latest(|| self.probe_status())
            .await
            .unwrap_or_default()
    }

    /// One status request to the engine. The default status when it does not answer.
    fn probe_status(&self) -> impl Future<Output = BasaltStatus> + Send + 'static {
        let request = self
            .apply_local_auth(self.http.get(self.status_url()))
            .timeout(PROBE_TIMEOUT);
        let models_request = self
            .apply_local_auth(self.http.get(self.models_url()))
            .timeout(Duration::from_secs(3));
        let configured_model = self.config.model.clone();
        async move {
            let mut status = BasaltStatus::default();
            match request.send().await {
                Ok(resp) if resp.status().is_success() => {
                    status.reachable = true;
                    status.telemetry = true;
                    if let Ok(v) = resp.json::<Value>().await {
                        status.loaded = v.get("loaded").and_then(|x| x.as_bool()).unwrap_or(false);
                        status.model = v
                            .get("model")
                            .and_then(|x| x.as_str())
                            .unwrap_or(&configured_model)
                            .to_string();
                        status.ctx = v
                            .get("cache_max_tokens")
                            .or_else(|| v.get("ctx"))
                            .and_then(|x| x.as_u64())
                            .unwrap_or(0);
                        status.vram_used_mib = v
                            .pointer("/machine/gpu/used_mib")
                            .or_else(|| v.get("vram_used_mib"))
                            .and_then(|x| x.as_f64())
                            .unwrap_or(0.0);
                        status.vram_total_mib = v
                            .pointer("/machine/gpu/total_mib")
                            .or_else(|| v.get("vram_total_mib"))
                            .and_then(|x| x.as_f64())
                            .unwrap_or(0.0);
                        status.temp_c = v
                            .pointer("/machine/gpu/temp_c")
                            .or_else(|| v.get("temp_c"))
                            .and_then(|x| x.as_f64())
                            .unwrap_or(0.0);
                    }
                }
                Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => {
                    // No `/status` route (remote front end). Fall back to the models
                    // route so a healthy backend is not reported as offline. Kept
                    // short: this runs on every status poll after the `/status`
                    // request, so a hung `/models` must not double the stall.
                    let answer = models_request.send().await.ok();
                    if let Some(answer) = answer.filter(|r| r.status().is_success()) {
                        let list = answer.json::<Value>().await.unwrap_or_default();
                        let served = running_model::pick("", &list, &configured_model);
                        status.reachable = true;
                        status.model = served.map_or(configured_model, |it| it.model);
                        status.loaded = !status.model.is_empty();
                    }
                }
                _ => {
                    status.reachable = false;
                }
            }
            status
        }
    }

    /// OpenRouter's current models. The list is public, so the user's key is not sent for it.
    /// Empty when it can't be fetched; a failure is not remembered.
    async fn openrouter_catalog(&self) -> Vec<ModelInfo> {
        // Held during the request, so typing in the search box asks for the list only once.
        let mut cached = self.openrouter_catalog.lock().await;
        if let Some((at, models)) = cached.as_ref() {
            if at.elapsed() < OPENROUTER_CATALOG_FRESH_FOR {
                return models.clone();
            }
        }
        let request = self
            .external_http
            .get(OPENROUTER_MODELS_URL)
            .timeout(Duration::from_secs(6));
        let list = match request.send().await.and_then(|r| r.error_for_status()) {
            Ok(response) => response.json::<Value>().await.unwrap_or_default(),
            Err(_) => Value::Null,
        };
        let models = parse_openrouter_catalog(&list);
        if !models.is_empty() {
            *cached = Some((Instant::now(), models.clone()));
        }
        models
    }

    /// Fetch the full searchable model catalog (Local GPU + all non-batch/non-embed
    /// live Nous Portal models + live OpenRouter models + Gemini routes), optionally filtered
    /// by `query`.
    pub async fn fetch_catalog_models(
        &self,
        fallback_model: &str,
        query: Option<&str>,
    ) -> Vec<ModelInfo> {
        let mut models = self.latest_models(fallback_model).await;
        let keys = self
            .router_keys
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();

        if let Some((nous_base, nous_token)) = keys.nous_endpoint_and_token() {
            let mode_note = if keys.nous.is_some() {
                "Nous API"
            } else {
                "Nous Portal"
            };
            if let Ok(resp) = self
                .external_http
                .get(format!("{nous_base}/models"))
                .header(
                    reqwest::header::AUTHORIZATION,
                    bearer_auth_header(&nous_token),
                )
                .timeout(Duration::from_secs(4))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(v) = resp.json::<Value>().await {
                        if let Some(arr) = v.get("data").and_then(|x| x.as_array()) {
                            let mut existing: std::collections::HashSet<String> =
                                models.iter().map(|m| m.id.clone()).collect();
                            for item in arr {
                                let Some(raw_id) = item.get("id").and_then(|x| x.as_str()) else {
                                    continue;
                                };
                                if raw_id.starts_with('~')
                                    || raw_id.contains(":batch")
                                    || raw_id.to_ascii_lowercase().contains("embed")
                                {
                                    continue;
                                }
                                let full_id = format!("nous/{raw_id}");
                                if !existing.insert(full_id.clone()) {
                                    continue;
                                }
                                let ctx = item
                                    .get("context_length")
                                    .and_then(|x| x.as_u64())
                                    .or_else(|| item.get("max_model_len").and_then(|x| x.as_u64()));
                                let display =
                                    item.get("name").and_then(|x| x.as_str()).unwrap_or(raw_id);
                                models.push(ModelInfo {
                                    id: full_id,
                                    owned_by: "nous".to_string(),
                                    max_model_len: ctx,
                                    loaded: true,
                                    provider: Some("nous".to_string()),
                                    note: Some(format!("{mode_note} · {display}")),
                                });
                            }
                        }
                    }
                }
            }
        }

        if keys.openrouter.is_some() {
            let known: std::collections::HashSet<String> =
                models.iter().map(|m| m.id.clone()).collect();
            let live = self.openrouter_catalog().await;
            models.extend(live.into_iter().filter(|m| !known.contains(&m.id)));
        }

        if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
            let ql = q.to_ascii_lowercase();
            let tokens: Vec<&str> = ql.split_whitespace().collect();
            models.retain(|m| {
                let hay = format!(
                    "{} {} {}",
                    m.id.to_ascii_lowercase(),
                    m.note.as_deref().unwrap_or("").to_ascii_lowercase(),
                    m.provider.as_deref().unwrap_or("").to_ascii_lowercase()
                );
                tokens.iter().all(|t| hay.contains(t))
            });
            models.truncate(120);
        }
        models
    }

    pub async fn stream_chat(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnCompletion> {
        self.stream_chat_with(
            &self.config.model,
            self.config.thinking_level,
            messages,
            tools,
            tx,
        )
        .await
    }

    pub async fn stream_chat_with(
        &self,
        model: &str,
        thinking_level: ThinkingLevel,
        messages: &[ChatMessage],
        tools: &[Value],
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnCompletion> {
        self.stream_chat_with_options(
            model,
            thinking_level,
            messages,
            tools,
            &BasaltRequestOptions::default(),
            tx,
        )
        .await
    }

    pub(crate) fn dispatch_parsed(
        &self,
        ev: StreamEvent,
        tx: &UnboundedSender<StreamEvent>,
        telemetry: &mut StreamTelemetry,
    ) {
        match &ev {
            StreamEvent::TirHop {
                tool,
                summary,
                output_preview,
                latency_ms,
                ok,
                batch_id,
                batch_index,
                call_id,
                execution_mode,
                batch_wall_ms,
            } => {
                telemetry.tir_hops.push(TirHopRecord {
                    tool: tool.clone(),
                    summary: summary.clone(),
                    latency_ms: *latency_ms,
                    ok: *ok,
                    batch_id: batch_id.clone(),
                    batch_index: *batch_index,
                    call_id: call_id.clone(),
                    execution_mode: execution_mode.clone(),
                    batch_wall_ms: *batch_wall_ms,
                    output_preview: if output_preview.is_empty() {
                        None
                    } else {
                        Some(output_preview.clone())
                    },
                });
            }
            StreamEvent::KvRollback {
                tokens_reclaimed, ..
            } => {
                telemetry.kv_rollbacks += 1;
                telemetry.kv_tokens_reclaimed += tokens_reclaimed;
            }
            StreamEvent::KvFold {
                hops_compressed: _,
                tokens_saved,
            } => {
                telemetry.kv_folds += 1;
                telemetry.kv_tokens_saved += tokens_saved;
            }
            _ => {}
        }
        let _ = tx.send(ev);
    }

    #[cfg(test)]
    pub(crate) fn build_gemini_request_body(
        &self,
        remote_model: &str,
        profile: &ModelProfile,
        thinking_level: ThinkingLevel,
        messages: &[ChatMessage],
        tools: &[Value],
        opts: &BasaltRequestOptions,
    ) -> Value {
        let full = format!("gemini/{remote_model}");
        crate::request::build_openai_body(
            &self.config,
            &full,
            profile,
            thinking_level,
            messages,
            tools,
            opts,
        )
    }
}

impl LlmTransport for BasaltClient {
    fn stream_chat_with_options<'a>(
        &'a self,
        model: &'a str,
        thinking_level: ThinkingLevel,
        messages: &'a [ChatMessage],
        tools: &'a [Value],
        opts: &'a BasaltRequestOptions,
        tx: UnboundedSender<StreamEvent>,
    ) -> BoxFuture<'a, Result<TurnCompletion>> {
        Box::pin(async move {
            BasaltClient::stream_chat_with_options(
                self,
                model,
                thinking_level,
                messages,
                tools,
                opts,
                tx,
            )
            .await
        })
    }

    fn fetch_models<'a>(&'a self, fallback_model: &'a str) -> BoxFuture<'a, Vec<ModelInfo>> {
        Box::pin(async move { BasaltClient::fetch_models(self, fallback_model).await })
    }

    fn fetch_status<'a>(&'a self) -> BoxFuture<'a, BasaltStatus> {
        Box::pin(async move { BasaltClient::fetch_status(self).await })
    }

    fn model_profile(&self, model: &str) -> ModelProfile {
        BasaltClient::model_profile(self, model)
    }
}

#[cfg(test)]
mod llm_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn openrouter_catalog_lists_usable_models_and_marks_free_ones() {
        let model = |id: &str, price: &str, params: Value, output: Value| {
            json!({
                "id": id, "name": format!("Name of {id}"), "context_length": 1000,
                "pricing": {"prompt": price, "completion": price},
                "supported_parameters": params, "architecture": {"output_modalities": output},
            })
        };
        let (tools, text) = (json!(["tools", "max_tokens"]), json!(["text"]));
        let list = json!({"data": [
            model("a/paid", "0.000002", tools.clone(), text.clone()),
            model("a/gratis:free", "0", tools.clone(), text.clone()),
            model("a/no-tools", "0", json!(["max_tokens"]), text.clone()),
            model("a/pictures", "0", tools.clone(), json!(["image"])),
            model("~a/alias-latest", "0", tools, text),
            {"id": "a/bare"}, {"name": "no id"}, 7,
        ]});
        let found = parse_openrouter_catalog(&list);
        let seen: Vec<_> = found
            .iter()
            .map(|m| (m.id.as_str(), m.note.as_deref().unwrap()))
            .collect();
        assert_eq!(
            seen,
            [
                ("openrouter/a/paid", "OpenRouter · Name of a/paid"),
                (
                    "openrouter/a/gratis:free",
                    "OpenRouter · Free · Name of a/gratis:free"
                ),
            ]
        );
        assert_eq!(found[0].max_model_len, Some(1000));
        for broken in [
            Value::Null,
            json!([]),
            json!({"data": {}}),
            json!({"error": "x"}),
        ] {
            assert!(parse_openrouter_catalog(&broken).is_empty());
        }
    }

    #[test]
    fn openrouter_names_reach_openrouter_unchanged() {
        for (route, wire) in [
            (OPENROUTER_FREE_MODEL, "openrouter/free"),
            (
                "openrouter/~anthropic/claude-sonnet-latest",
                "~anthropic/claude-sonnet-latest",
            ),
        ] {
            let profile = ModelProfile::from_model_and_tir_mode(route, "auto");
            let body = crate::request::build_openai_body(
                &LlmClientConfig::default(),
                route,
                &profile,
                ThinkingLevel::Off,
                &[],
                &[],
                &BasaltRequestOptions::default(),
            );
            assert_eq!(body["model"], wire);
        }
    }

    #[test]
    fn gemini_request_body_omits_qwen_sampling_knobs() {
        let cfg = LlmClientConfig::default();
        let client = BasaltClient::new(cfg.clone());
        // Even if a Gemini route string contains "qwen", Gemini must never emit Qwen sampling knobs.
        let model = "gemini/gemini-2.5-pro-qwen-test";
        let profile = client.model_profile(model);
        let msg = ChatMessage {
            role: "user".to_string(),
            content: "hello".to_string(),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: None,
            name: None,
            images: None,
            tir_hops: None,
        };
        let body = client.build_gemini_request_body(
            "gemini-2.5-pro-qwen-test",
            &profile,
            ThinkingLevel::Medium,
            &[msg],
            &[],
            &BasaltRequestOptions::default(),
        );
        assert!(body.get("top_p").is_none(), "Gemini body must omit top_p");
        assert!(body.get("top_k").is_none(), "Gemini body must omit top_k");
        assert!(body.get("min_p").is_none(), "Gemini body must omit min_p");
        assert!(
            body.get("presence_penalty").is_none(),
            "Gemini body must omit presence_penalty"
        );
        assert!(
            body.get("temperature").is_none(),
            "Gemini body must omit default Qwen temperature when opts.temperature is None"
        );
    }

    #[test]
    fn bearer_auth_header_is_marked_sensitive() {
        let hv = bearer_auth_header("sk-super-secret-value");
        assert!(hv.is_sensitive());
        assert_eq!(hv.to_str().unwrap(), "Bearer sk-super-secret-value");
    }

    #[tokio::test]
    async fn basalt_client_skips_unresolved_secret_handle_and_uses_resolved_key() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let mut captured = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                captured.push(String::from_utf8_lossy(&buf[..n]).to_string());
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
            captured
        });

        let cfg = LlmClientConfig {
            base_url: format!("http://{addr}/v1"),
            api_key: Some("secret://routers/api_key".to_string()),
            ..LlmClientConfig::default()
        };
        let client = BasaltClient::new(cfg.clone());

        // First request: unresolved secret:// handle must NOT be sent as a raw Bearer token.
        let _ = client.fetch_status().await;

        // Second request: resolved key set via set_local_api_key IS sent.
        // Force cache expiry by cloning a fresh handle (which starts with no known status).
        client.set_local_api_key(Some("resolved-bearer-token-123".to_string()));
        let fresh = client.clone_handle();
        let _ = fresh.fetch_status().await;

        let reqs = server.await.unwrap();
        assert!(
            !reqs[0].contains("secret://routers/api_key"),
            "unresolved secret:// handle leaked in request headers: {}",
            reqs[0]
        );
        assert!(
            !reqs[0].to_ascii_lowercase().contains("authorization:"),
            "no authorization header should be sent for unresolved secret:// handle: {}",
            reqs[0]
        );
        assert!(
            reqs[1]
                .to_ascii_lowercase()
                .contains("authorization: bearer resolved-bearer-token-123"),
            "resolved bearer token missing from second request: {}",
            reqs[1]
        );
    }

    #[tokio::test]
    async fn inline_sse_error_returns_typed_llm_error_instead_of_empty_ok() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let body = concat!(
                "data: {\"error\":{\"code\":502,\"message\":\"upstream provider error\"}}\n\n",
                "data: [DONE]\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
        });

        let cfg = LlmClientConfig {
            base_url: format!("http://{addr}/v1"),
            tir_mode: "off".to_string(),
            ..LlmClientConfig::default()
        };
        let client = BasaltClient::new(cfg);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let msgs = vec![ChatMessage {
            role: "user".to_string(),
            content: "hi".to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        }];

        let err = client
            .stream_chat_with_options(
                "local-test",
                ThinkingLevel::Off,
                &msgs,
                &[],
                &BasaltRequestOptions::default(),
                tx,
            )
            .await
            .expect_err("inline SSE error must not succeed as empty TurnCompletion");
        server.await.unwrap();
        assert!(
            crate::error::is_retryable_transient_error(&err),
            "502 inline SSE error should classify as retryable transient: {err}"
        );
    }

    #[tokio::test]
    async fn sse_done_terminates_stream_without_waiting_for_eof() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let _server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let body = concat!(
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"[tir:python_calc] test \"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"=> 42 (1ms)\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"done ok\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"barbatos_tir_hops\":1,\"barbatos_loop_passes\":1}}\n\n",
                "data: {\"choices\":[],\"usage\":{\"barbatos_tir_hops\":1,\"barbatos_loop_passes\":1,\"prompt_tokens\":120,\"prompt_tokens_details\":{\"cached_tokens\":64}}}\n\n",
                "data: [DONE]\n\n"
            );
            // Intentionally keep the socket open with no Content-Length/EOF after [DONE].
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n{}",
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.flush().await;
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let cfg = LlmClientConfig {
            base_url: format!("http://{addr}/v1"),
            tir_mode: "off".to_string(),
            ..LlmClientConfig::default()
        };
        let client = BasaltClient::new(cfg);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let msgs = vec![ChatMessage {
            role: "user".to_string(),
            content: "hi".to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        }];

        let comp = tokio::time::timeout(
            Duration::from_secs(2),
            client.stream_chat_with_options(
                "local-test",
                ThinkingLevel::Off,
                &msgs,
                &[],
                &BasaltRequestOptions::default(),
                tx,
            ),
        )
        .await
        .expect("stream must terminate promptly on [DONE]")
        .expect("completion should succeed");
        assert_eq!(comp.content, "done ok");
        assert_eq!(comp.tir_hops.len(), 1);
        assert_eq!(comp.tir_hops[0].tool, "python_calc");
        // Native counters are exposed independently; duplicate identical usage
        // frames must not double-count, and kiln work stays 0 (absent, not depth).
        assert_eq!(comp.barbatos_tir_hops, Some(1));
        assert_eq!(comp.barbatos_loop_passes, Some(1));
        assert_eq!(comp.kiln_loop_passes, 0);
        assert_eq!((comp.prompt_tokens, comp.cached_prompt_tokens), (120, 64));
    }

    #[tokio::test]
    async fn native_usage_mismatch_does_not_fabricate_tir_hops() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let _server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let body = concat!(
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"[tir:python_calc] 2+2 => 4 (1ms)\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"four\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"barbatos_tir_hops\":5,\"barbatos_loop_passes\":3,\"kiln_loop_passes\":270,\"prompt_tokens\":100,\"completion_tokens\":10}}\n\n",
                "data: [DONE]\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n{}",
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.flush().await;
            tokio::time::sleep(Duration::from_secs(10)).await;
        });

        let cfg = LlmClientConfig {
            base_url: format!("http://{addr}/v1"),
            tir_mode: "off".to_string(),
            ..LlmClientConfig::default()
        };
        let client = BasaltClient::new(cfg);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let msgs = vec![ChatMessage {
            role: "user".to_string(),
            content: "calc".to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        }];

        let comp = tokio::time::timeout(
            Duration::from_secs(2),
            client.stream_chat_with_options(
                "local-test",
                ThinkingLevel::Off,
                &msgs,
                &[],
                &BasaltRequestOptions::default(),
                tx,
            ),
        )
        .await
        .expect("stream must terminate promptly on [DONE]")
        .expect("completion should succeed");

        assert_eq!(comp.content, "four");
        // Reported usage says 5 hops, but only 1 marker was parsed — never fabricate records.
        assert_eq!(comp.tir_hops.len(), 1);
        assert_eq!(comp.tir_hops[0].tool, "python_calc");
        // Legacy kiln_loop_passes remains independent from barbatos_loop_passes (3).
        assert_eq!(comp.barbatos_tir_hops, Some(5));
        assert_eq!(comp.barbatos_loop_passes, Some(3));
        assert_eq!(comp.kiln_loop_passes, 270);
    }
}

#[cfg(test)]
mod inline_stream_error_tests {
    use super::{classify_in_stream_error, is_inline_provider_error};
    use crate::error::LlmError;

    #[test]
    fn barbatos_overflow_payload_classifies_as_context_overflow() {
        let content = "[barbatos qwen4 error: Qwen4SlotStateGpu context overflow in prefill: pos=327220 + rows=512 > max_ctx=327680]";
        assert!(is_inline_provider_error(Some("error"), content));
        let err = classify_in_stream_error("basalt", Some("error"), content)
            .expect("overflow payload must be an error");
        assert!(matches!(err, LlmError::ContextOverflow { .. }));

        // Negative: plain assistant prose is never classified as an error.
        assert!(classify_in_stream_error("basalt", Some("stop"), "all done").is_none());
        // finish_reason=error alone is enough even without the Barbatos prefix.
        let e2 = classify_in_stream_error("basalt", Some("error"), "generation failed")
            .expect("finish_reason=error must be surfaced");
        assert!(!e2.is_retryable_transient());
        assert!(matches!(e2, LlmError::HttpStatus { status: 200, .. }));
    }

    #[tokio::test]
    async fn set_base_url_redirects_cloned_handles_and_clears_status_cache() {
        use super::BasaltClient;
        use crate::types::LlmClientConfig;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let l1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a1 = l1.local_addr().unwrap();
        let l2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a2 = l2.local_addr().unwrap();

        let s1 = tokio::spawn(async move {
            let (mut sock, _) = l1.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let body = r#"{"loaded":true,"model":"old-model"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });
        let s2 = tokio::spawn(async move {
            let (mut sock, _) = l2.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let body = r#"{"loaded":true,"model":"new-model"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let client = BasaltClient::new(LlmClientConfig {
            base_url: format!("http://{a1}/v1"),
            ..LlmClientConfig::default()
        });
        let cloned = client.clone_handle();

        let st1 = client.fetch_status().await;
        assert!(st1.reachable);
        assert_eq!(st1.model, "old-model");

        client.set_base_url(&format!("http://{a2}/v1/"));
        assert_eq!(cloned.base_url(), format!("http://{a2}/v1"));

        let st2 = client.fetch_status().await;
        assert!(st2.reachable);
        assert_eq!(st2.model, "new-model");

        s1.await.unwrap();
        s2.await.unwrap();
    }
}

#[cfg(test)]
mod tir_worker_header_tests {
    use super::*;

    fn worker_header_client(
        tir_worker: Option<&str>,
        with_token: bool,
    ) -> (BasaltClient, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let token_file = dir.path().join("kernel_token");
        std::fs::write(&token_file, "worker-token-for-tests\n").unwrap();
        let cfg = LlmClientConfig {
            kernel_token_file: with_token.then(|| token_file.to_string_lossy().to_string()),
            tir_worker: tir_worker.map(str::to_string),
            ..LlmClientConfig::default()
        };
        (BasaltClient::new(cfg), dir)
    }

    fn worker_header_of(req: reqwest::RequestBuilder) -> Option<String> {
        let built = req.build().unwrap();
        built
            .headers()
            .get("X-Barbatos-Tir-Worker")
            .map(|v| v.to_str().unwrap().to_string())
    }

    #[test]
    fn tir_worker_header_is_sent_with_the_kernel_token() {
        let (client, _dir) = worker_header_client(Some(" Laptop "), true);
        let req = client.apply_local_auth(client.http.get("http://127.0.0.1:9/v1/models"));
        assert_eq!(worker_header_of(req).as_deref(), Some("laptop"));
    }

    #[test]
    fn tir_worker_header_is_left_out_without_a_token_or_a_usable_name() {
        let (client, _dir) = worker_header_client(Some("laptop"), false);
        let req = client.apply_local_auth(client.http.get("http://127.0.0.1:9/v1/models"));
        assert_eq!(worker_header_of(req), None);

        for bad in ["lap top", "", "a/b", "x".repeat(33).as_str()] {
            let (client, _dir) = worker_header_client(Some(bad), true);
            let req = client.apply_local_auth(client.http.get("http://127.0.0.1:9/v1/models"));
            assert_eq!(worker_header_of(req), None, "name {bad:?} must not be sent");
        }

        let (client, _dir) = worker_header_client(None, true);
        let req = client.apply_local_auth(client.http.get("http://127.0.0.1:9/v1/models"));
        assert_eq!(worker_header_of(req), None);
    }

    #[test]
    fn a_found_server_gets_no_key_token_or_folder_name() {
        let (client, _dir) = worker_header_client(Some("laptop"), true);
        client.set_local_api_key(Some("not-for-others".to_string()));
        let secret_headers = |client: &BasaltClient| {
            let get = || client.http.get(client.status_url());
            let requests = [
                client.apply_local_auth(get()),
                client.apply_local_auth_no_tir(get()),
            ];
            requests.map(|req| {
                let built = req.build().unwrap();
                let private = [
                    "Authorization",
                    "X-Basalt-Kernel-Token",
                    "X-Basalt-Cwd",
                    "X-Barbatos-Tir-Worker",
                ];
                private
                    .iter()
                    .filter(|name| built.headers().contains_key(**name))
                    .count()
            })
        };
        assert_eq!(secret_headers(&client), [4, 1]);

        client.use_found_server("http://127.0.0.1:11434/v1");
        assert_eq!(secret_headers(&client), [0, 0]);
        assert_eq!(secret_headers(&client.clone_handle()), [0, 0]);

        client.set_base_url("http://127.0.0.1:8010/v1");
        assert_eq!(secret_headers(&client), [4, 1]);
    }

    #[test]
    fn tir_off_requests_carry_neither_token_nor_worker() {
        let (client, _dir) = worker_header_client(Some("laptop"), true);
        let built = client
            .apply_local_auth_no_tir(client.http.get("http://127.0.0.1:9/v1/models"))
            .build()
            .unwrap();
        assert!(built.headers().get("X-Barbatos-Tir-Worker").is_none());
        assert!(built.headers().get("X-Basalt-Kernel-Token").is_none());
        assert_eq!(built.headers().get("X-Basalt-TIR").unwrap(), "off");
    }
}
