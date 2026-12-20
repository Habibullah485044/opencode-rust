use anyhow::{anyhow, Result};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

// F-02: the Anthropic Messages API lives in `src/provider/anthropic.rs`.
mod anthropic;

/// True when `model` is a free OpenCode model (ends with `-free` or is one of
/// the known zero-cost OpenCode catalog models).
pub fn is_free_opencode_model(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    m.ends_with("-free") || m == "big-pickle" || m == "grok-code"
}

/// The OpenCode inference endpoint that serves the free models (no key, or
/// the placeholder key `public`): `POST {OPENCODE_INFERENCE}/chat/completions`,
/// `GET {OPENCODE_INFERENCE}/models`.
pub const OPENCODE_INFERENCE: &str = "https://opencode.ai/inference/openai/v1";

/// Desktop client headers sent to OpenCode inference endpoints.
pub const OPENCODE_USER_AGENT: &str = "opencode/latest/2.2.5/desktop";
pub const OPENCODE_CLIENT_HEADER: &str = "desktop";

/// Add standard non-secret OpenCode desktop headers when talking to an
/// OpenCode inference endpoint.
pub(crate) fn apply_opencode_headers(req: reqwest::RequestBuilder, base_url: &str) -> reqwest::RequestBuilder {
    if is_opencode_provider(base_url) {
        req.header(reqwest::header::USER_AGENT, OPENCODE_USER_AGENT)
            .header("x-opencode-client", OPENCODE_CLIENT_HEADER)
    } else {
        req
    }
}

/// Write `reasoning_effort` (OpenAI / OpenCode inference) or
/// `reasoning.effort` (OpenRouter and other routers) based on `eff_base`.
fn set_reasoning_effort(body: &mut Value, eff_base: &str, effort: &str) {
    if eff_base.contains("api.openai.com") || is_opencode_provider(eff_base) {
        body["reasoning_effort"] = json!(effort);
    } else {
        body["reasoning"] = json!({ "effort": effort });
    }
}

/// True when `base_url` is an OpenCode inference endpoint (any of its
/// sub-endpoints: `…/inference/openai/v1`, `…/inference/anthropic/v1`, …),
/// so the free-model catalogue applies to it. A look-alike host
/// (`opencode.ai.example.com`) or another path on the host does not count.
pub fn is_opencode_provider(base_url: &str) -> bool {
    let u = base_url.trim().to_ascii_lowercase();
    let rest = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://")).unwrap_or(&u);
    match rest.split_once('/') {
        Some((host, path)) => host == "opencode.ai" && (path == "inference" || path.starts_with("inference/")),
        None => false,
    }
}

/// True when a provider answer is the free-usage limit (`provider.free-limit`,
/// a `FreeUsageLimitError` body), not an ordinary rate limit or auth/server
/// error: auth (401/403) and 5xx answers never match; otherwise the catalogue
/// check in [`crate::focuscode::is_free_limit_error`], or a 429 whose body
/// names the free limit. Retrying or waiting cannot fix it; `/reset` (or the
/// auto-reset in the agent loop) is the way out.
pub fn free_limit_error(status: u16, body: &str) -> bool {
    if matches!(status, 401 | 403) || status >= 500 {
        return false;
    }
    if crate::focuscode::is_free_limit_error(body) {
        return true;
    }
    if status != 429 {
        return false;
    }
    let b = body.to_ascii_lowercase();
    b.contains("free") && (b.contains("limit") || b.contains("usage"))
}

/// True when an error message (as the agent loop sees it, hint included) is
/// the free-usage limit. Transport/socket/auth/5xx errors never match.
pub fn free_limit_message(message: &str) -> bool {
    crate::focuscode::is_free_limit_error(message)
}

/// The free models' ids, free ones only, in catalogue order, de-duplicated.
/// Empty when the catalogue cannot be read (offline): callers fall back to
/// whatever `/models` said.
pub async fn free_model_ids() -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for m in crate::focuscode::fetch_free_models().await {
        let id = m.id.trim().to_string();
        if m.free && !id.is_empty() && !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// `free` ids first, then the endpoint's own `listed` ids, de-duplicated.
fn merge_free_first(free: Vec<String>, listed: Vec<String>) -> Vec<String> {
    let mut out = free;
    for id in listed {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// OpenAI-compatible chat client (works with OpenRouter, Ollama, vLLM,
/// the user's Cloudflare-tunnel endpoint, etc). Streaming via SSE.
/// Cheap to clone (B-29): the inner reqwest client shares its pool.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base_url: String,
    api_key: String,
    pub model: String,
    /// Wire protocol (`provider.api`).
    api: ProviderApi,
    /// `max_tokens` for Anthropic requests (`provider.max_tokens`).
    max_tokens: u32,
    /// Anthropic only: recent tool-calling replies with their thinking
    /// blocks (F-02). Shared by all clones of this client.
    turns: anthropic::TurnCache,
    /// Max silence allowed between SSE reads before the stream errors out.
    /// Without it a wedged provider (dead tunnel, stuck backend) freezes the
    /// agent loop until the total request timeout fires — or forever.
    stall: std::time::Duration,
    /// `provider.request_timeout_secs`: bounds a whole non-streaming call
    /// (`list_models`) and, for a streamed reply, only the wait for the
    /// response headers. The streamed body has no total limit (a long
    /// reply may stream for more than 10 min); `stall` bounds silence.
    request_timeout: std::time::Duration,
    /// `provider.first_byte_timeout_secs`: longest wait for a streamed
    /// reply's response headers. Routers send them within seconds and then
    /// keep-alives while the model thinks; a provider silent this long has
    /// hung (seen 2026-11-14: 300 s, no answer). Such a wait is retried
    /// once, not `max_retries` times. Never longer than `request_timeout`.
    first_byte: std::time::Duration,
    /// Longest stretch of a stream with only keep-alive comments
    /// (`: OPENROUTER PROCESSING`) and no data. Every comment resets
    /// `stall`, so a stuck upstream behind a router hung the run forever.
    /// Generous: a model that hides its thinking sends nothing else.
    keepalive_idle: std::time::Duration,
    /// Extra tries after a failed request (`provider.max_retries`).
    max_retries: u32,
    /// Wait before the first retry; doubles each time. Tests make it tiny.
    retry_base: std::time::Duration,
    /// Longest total wait for a rate limit (`provider.rate_limit_wait_secs`).
    rate_limit_wait: std::time::Duration,
    /// Shared by all clones: when one request hits a rate limit, every
    /// request of the app waits until it is over.
    gate: std::sync::Arc<RateGate>,
    /// The provider answered a chat request with 401/403: the API key is
    /// wrong, expired or out of credit. Cleared by the next request that
    /// succeeds. Shared by all clones. The status check (`GET /models`)
    /// cannot see this: many providers list their models without a key, so
    /// the header said "connected" while every chat request failed.
    pub key_rejected: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// When to send prompt-caching markers (`provider.prompt_cache`).
    prompt_cache: crate::config::PromptCache,
    /// Ask OpenAI-style servers for usage at the end (`provider.stream_usage`).
    stream_usage: bool,
    /// `provider.reasoning_effort`, sent when set.
    reasoning_effort: Option<String>,
    /// `provider.temperature`, sent when set (Anthropic: clamped to 0..1).
    temperature: Option<f32>,
    /// The model answered 400 naming "temperature" (many reasoning models
    /// reject it): stop sending it. Shared by all clones; cleared when the
    /// temperature or the model changes.
    temperature_rejected: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// `provider.images`: auto / on / off.
    images: String,
    /// The model's context window in tokens as the server reported it
    /// (0 = unknown). Bounds `max_tokens` to the room that is actually
    /// left in the window, so a reply is not cut off mid-text by a full
    /// window (seen with Ollama on a 8K context).
    context: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// A saved key was not sent because it belongs to this other origin
    /// (`ProviderCfg::key_withheld_for`); named when the host answers 401.
    key_withheld_for: Option<String>,
}

/// Token counts of one reply, normalised across providers. `input` is the
/// whole prompt (cached part included); `cached` of it was read from the
/// provider's prompt cache (cheap), `cache_write` was newly stored there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input: u64,
    pub cached: u64,
    pub cache_write: u64,
    pub output: u64,
}

impl Usage {
    /// Read an OpenAI-style `usage` object (OpenAI, OpenRouter, DeepSeek,
    /// vLLM, Ollama). `None` when it carries no counts.
    pub fn from_openai(u: &Value) -> Option<Self> {
        let n = |v: &Value| v.as_u64().unwrap_or(0);
        let input = n(&u["prompt_tokens"]);
        let output = n(&u["completion_tokens"]);
        if input == 0 && output == 0 {
            return None;
        }
        let details = &u["prompt_tokens_details"];
        // DeepSeek reports `prompt_cache_hit_tokens` instead of the details.
        let cached = n(&details["cached_tokens"]).max(n(&u["prompt_cache_hit_tokens"]));
        let cache_write = n(&details["cache_write_tokens"]);
        Some(Self { input, cached, cache_write, output })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMsg {
    pub role: String, // system | user | assistant | tool
    /// B-21: always sent (`null` when empty); some servers reject a missing key.
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCallReq>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallReq {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String, // "function"
    pub function: FunctionCall,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String, // JSON string
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolSpec {
    #[serde(rename = "type")]
    pub kind: String, // "function"
    pub function: ToolFnSpec,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolFnSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value, // JSON Schema
}

/// One streamed event from the model.
#[derive(Debug, Clone)]
pub enum StreamEvent {
    Text(String),
    /// Chain-of-thought (`delta.reasoning_content` — Ollama/vLLM/OpenRouter
    /// style). Displayed to the user but never sent back to the provider.
    Reasoning(String),
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        args_delta: String,
    },
    Done {
        finish_reason: Option<String>,
    },
    /// Token counts for this reply. Always sent before `Done`, which is
    /// where every reader stops.
    Usage(Usage),
}

#[derive(Deserialize)]
struct SseChunk {
    #[serde(default)] // B-21: usage-only chunks have no `choices`
    choices: Vec<SseChoice>,
    #[serde(default)]
    usage: Option<Value>,
}

#[derive(Deserialize)]
struct SseChoice {
    #[serde(default)] // B-21: some servers send the last chunk without `delta`
    delta: SseDelta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct SseDelta {
    #[serde(default)]
    content: Option<String>,
    /// Thinking text. `reasoning_content` is the Ollama/vLLM convention;
    /// `reasoning` is what OpenRouter sends. Both are accepted.
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    tool_calls: Vec<SseToolCallDelta>,
}

#[derive(Deserialize)]
struct SseToolCallDelta {
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<SseFnDelta>,
}

#[derive(Deserialize)]
struct SseFnDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

impl Client {
    pub fn new(base_url: &str, api_key: &str, model: &str, timeout_secs: u64) -> Result<Self> {
        // `timeout_secs` bounds the wait for the response headers (and all
        // of a non-streaming call); `stall` bounds SILENCE on an established
        // stream so a wedged provider surfaces in ≤2 min. No client-wide
        // `.timeout()`: reqwest applies it to the whole streamed body, which
        // cut replies that streamed for longer than 10 min.
        let stall = std::time::Duration::from_secs(timeout_secs.clamp(5, 120));
        let http = reqwest::Client::builder()
            // Split over the host's addresses: a dead one costs 3 s (two
            // addresses) before the next is tried.
            .connect_timeout(std::time::Duration::from_secs(6))
            .build()?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: api_key.to_string(),
            model: model.to_string(),
            api: ProviderApi::OpenAi,
            max_tokens: 8192,
            turns: Default::default(),
            stall,
            request_timeout: std::time::Duration::from_secs(timeout_secs.max(1)),
            first_byte: std::time::Duration::from_secs(timeout_secs.max(1)),
            keepalive_idle: KEEPALIVE_IDLE,
            max_retries: 0,
            retry_base: std::time::Duration::from_secs(1),
            rate_limit_wait: std::time::Duration::ZERO,
            gate: Default::default(),
            key_rejected: Default::default(),
            prompt_cache: crate::config::PromptCache::Auto,
            stream_usage: true,
            reasoning_effort: None,
            temperature: None,
            temperature_rejected: Default::default(),
            images: "auto".into(),
            context: Default::default(),
            key_withheld_for: None,
        })
    }

    /// Change the sampling temperature in place (Settings > Prompt &
    /// Temperature). `None` = the model's default: nothing is sent.
    pub fn set_temperature(&mut self, t: Option<f32>) {
        self.temperature = t;
        self.temperature_rejected.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// The temperature this client is set to (`None` = the model's default).
    pub fn temperature(&self) -> Option<f32> {
        self.temperature
    }

    /// Put `temperature` into a request body when one is set and the model
    /// has not rejected it. Anthropic takes 0..1, OpenAI-style APIs 0..2.
    /// Rounded to 2 places so 0.2 goes out as 0.2, not 0.20000000298.
    fn add_temperature(&self, body: &mut Value) {
        if self.temperature_rejected.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let Some(t) = self.temperature.filter(|t| t.is_finite()) else { return };
        let max = if self.api == ProviderApi::Anthropic { 1.0 } else { 2.0 };
        let t = (t.clamp(0.0, max) as f64 * 100.0).round() / 100.0;
        body["temperature"] = json!(t);
    }

    /// `send_with_retry` for a JSON body. When the body carries a
    /// temperature and the provider answers 400 about it, the request is
    /// sent once more without it, and this client stops sending it.
    async fn send_body(
        &self,
        url: &str,
        mut body: Value,
        build: impl Fn(&Value) -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response> {
        let first = self.send_with_retry(url, || build(&body)).await;
        match first {
            Err(e) if body.get("temperature").is_some() && rejects_temperature(&e.to_string()) => {
                self.temperature_rejected.store(true, std::sync::atomic::Ordering::Relaxed);
                if !cfg!(test) {
                    crate::server::core_log(&format!(
                        "[provider] {} rejected `temperature`; sending requests without it from now on",
                        self.model
                    ));
                }
                if let Some(o) = body.as_object_mut() {
                    o.remove("temperature");
                }
                self.send_with_retry(url, || build(&body)).await
            }
            r => r,
        }
    }

    /// The endpoint requests go to (no trailing slash).
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// The key this client sends (empty = none). For the status check and
    /// the startup probes, which must ask the provider in use, not the one
    /// the app started with.
    pub(crate) fn api_key(&self) -> &str {
        &self.api_key
    }

    /// The wire protocol this client speaks.
    pub fn api(&self) -> ProviderApi {
        self.api
    }

    /// Resolve the effective `(base_url, api_key)` for `model`. Free OpenCode
    /// models on OpenAI-compatible clients route directly to
    /// [`OPENCODE_INFERENCE`] with `"public"` instead of any stale saved
    /// endpoint or key.
    pub(crate) fn effective_endpoint<'a>(&'a self, model: &str) -> (&'a str, &'a str) {
        if self.api == ProviderApi::OpenAi && is_free_opencode_model(model) {
            (OPENCODE_INFERENCE, "public")
        } else {
            (self.base_url.as_str(), self.api_key.as_str())
        }
    }

    /// The origin of a saved key that was NOT sent to this provider
    /// (it belongs to another one), when this client has no key.
    pub fn key_withheld_for(&self) -> Option<&str> {
        self.key_withheld_for.as_deref().filter(|_| self.api_key.is_empty())
    }

    /// Record the model's context window (from `/models` or Ollama's
    /// `/api/ps`); 0 = unknown.
    pub fn set_context_limit(&self, n: usize) {
        self.context.store(n, std::sync::atomic::Ordering::Relaxed);
    }

    /// Build the client from the `[provider]` config section.
    pub fn from_cfg(base_url: &str, p: &crate::config::ProviderCfg) -> Result<Self> {
        let mut c = Self::new(base_url, &p.api_key, &p.model, p.request_timeout_secs)?;
        c.max_retries = p.max_retries;
        if p.first_byte_timeout_secs > 0 {
            c.first_byte = c.request_timeout.min(std::time::Duration::from_secs(p.first_byte_timeout_secs));
        }
        c.rate_limit_wait = std::time::Duration::from_secs(p.rate_limit_wait_secs);
        c.api = p.api;
        c.max_tokens = p.max_tokens;
        c.prompt_cache = p.prompt_cache;
        c.stream_usage = p.stream_usage;
        c.reasoning_effort = p.reasoning_effort.clone().filter(|e| !e.trim().is_empty());
        c.temperature = p.temperature;
        c.images = p.images.clone();
        c.key_withheld_for = p.key_withheld_for.clone();
        Ok(c)
    }

    /// Send a request; return the response once its status is 2xx.
    /// Temporary failures (connection errors, 429/500/502/503/504/529) are
    /// sent again up to `max_retries` times, after 1s, 2s, 4s … (max 30s)
    /// plus jitter, or after the `Retry-After` seconds the server asked for.
    /// `build` makes a fresh request each time (a request is sent only once).
    /// Never prints: stderr output would corrupt the TUI.
    async fn send_with_retry(
        &self,
        url: &str,
        build: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response> {
        let attempts = self.max_retries.saturating_add(1);
        let mut attempt: u32 = 0;
        // Header waits that ran out: a hung provider is tried twice at most.
        let mut silent: u32 = 0;
        let started = std::time::Instant::now();
        loop {
            // Another request of the app hit a rate limit: wait it out too.
            self.gate.wait().await;
            attempt += 1;
            // Only the headers are waited for here (see `request_timeout`).
            // A wait that ran out is retried like a failed send (T-040).
            let sent = tokio::time::timeout(self.first_byte, build().send()).await.ok();
            // Each arm gives: error text, "worth retrying?", server's wait,
            // "rate limited?".
            let (mut msg, retryable, retry_after, limited) = match sent {
                None => {
                    silent += 1;
                    let setting = if self.first_byte < self.request_timeout {
                        "provider.first_byte_timeout_secs"
                    } else {
                        "provider.request_timeout_secs"
                    };
                    let msg = format!(
                        "provider request to {url} timed out: no response within {}s ({setting})",
                        self.first_byte.as_secs()
                    );
                    (msg, silent < 2, None, false)
                }
                Some(Ok(resp)) if resp.status().is_success() => {
                    self.key_rejected.store(false, std::sync::atomic::Ordering::Relaxed);
                    return Ok(resp);
                }
                Some(Ok(resp)) => {
                    let status = resp.status();
                    if matches!(status.as_u16(), 401 | 403) {
                        self.key_rejected.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    let retry_after = retry_after_secs(resp.headers());
                    let text = error_body(resp, self.request_timeout).await;
                    let mut msg = format!("provider returned {status}: {}", text.chars().take(400).collect::<String>());
                    // The free-usage limit is not a rate limit: waiting or
                    // retrying the same identity cannot fix it, so it is
                    // neither retried nor waited out below. The marker lets
                    // the agent loop (auto-reset) and the UIs recognise it.
                    let free_limit = free_limit_error(status.as_u16(), &text);
                    if free_limit {
                        msg = format!(
                            "provider.free-limit: the free usage limit is reached ({msg}) — run /reset to \
                             reset the free usage, or wait for it to refill"
                        );
                    }
                    if status.as_u16() == 404 {
                        msg.push_str(" (check provider.model and that base_url ends in /v1)");
                    }
                    if let Some(other) = self.key_withheld_for.as_ref().filter(|_| self.api_key.is_empty()) {
                        if matches!(status.as_u16(), 401 | 403) {
                            msg.push_str(&format!(
                                " (no API key was sent to {}: the saved key is for {other}. Enter a key \
                                 for this provider in Settings, or set OPENCODE_RUST_API_KEY)",
                                crate::config::key_origin(&self.base_url)
                            ));
                        }
                    }
                    (
                        msg,
                        !free_limit && is_retryable_status(status.as_u16()),
                        retry_after,
                        !free_limit && status.as_u16() == 429,
                    )
                }
                Some(Err(e)) => {
                    let detail = send_error_text(&e);
                    let socket_forbidden = is_socket_permission_error(&detail);
                    let hint = if socket_forbidden {
                        "socket access blocked by firewall, antivirus, or VPN/WARP — allow this app or wait for reconnect"
                    } else {
                        "tunnel down or endpoint unreachable — check the base URL / heartbeat in the header"
                    };
                    let msg = format!("provider request to {url} failed: {detail} ({hint})");
                    (msg, !socket_forbidden && is_retryable_send_error(&e), None, false)
                }
            };
            // A rate limit is waited out (all requests together) for up to
            // `rate_limit_wait` in total, however many tries that takes.
            if limited && !self.rate_limit_wait.is_zero() {
                let wait = retry_after
                    .map(std::time::Duration::from_secs)
                    .unwrap_or_else(|| backoff_delay(self.retry_base, attempt) + jitter());
                let waited = started.elapsed();
                if waited + wait > self.rate_limit_wait {
                    msg.push_str(&format!(
                        " (rate limited: the provider needs {}s more; waited {}s of the \
                         {}s allowed by provider.rate_limit_wait_secs. Try again later, \
                         or use another model or provider)",
                        wait.as_secs(),
                        waited.as_secs(),
                        self.rate_limit_wait.as_secs()
                    ));
                    return Err(anyhow!(msg));
                }
                self.gate.pause(wait);
                continue;
            }
            if !retryable || attempt >= attempts {
                if attempt > 1 {
                    msg.push_str(&format!(" (gave up after {attempt} attempts)"));
                }
                return Err(anyhow!(msg));
            }
            let wait = match retry_after {
                Some(secs) if secs > MAX_RETRY_WAIT.as_secs() => {
                    msg.push_str(&format!(
                        " (the provider asked to wait {secs}s before retrying; \
                         not waiting that long; gave up after {attempt} attempt(s))"
                    ));
                    return Err(anyhow!(msg));
                }
                Some(secs) => std::time::Duration::from_secs(secs),
                None => backoff_delay(self.retry_base, attempt) + jitter(),
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// Locate a locally installed `opencode-cli.exe` so free OpenCode models can
/// run through the user's own official CLI backend when present.
fn find_opencode_cli() -> Option<std::path::PathBuf> {
    for var in ["OPENCODE_CLI_BIN", "FOCUSCODE_CLI_BIN"] {
        if let Some(p) = std::env::var_os(var) {
            let pb = std::path::PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
    }
    let known = std::path::PathBuf::from(r"G:\build2\resources\opencode-cli.exe");
    if known.is_file() {
        return Some(known);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("opencode-cli.exe");
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    None
}

/// Format `ChatMsg` history (including `system` instructions, tool results,
/// and optional `ToolSpec`s) into a prompt for `opencode-cli.exe run` via stdin.
fn flatten_messages_for_cli(messages: &[ChatMsg], tools: &[ToolSpec]) -> String {
    let sys_parts: Vec<&str> = messages
        .iter()
        .filter(|m| m.role == "system")
        .filter_map(|m| m.content.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let non_sys: Vec<&ChatMsg> = messages.iter().filter(|m| m.role != "system").collect();

    if sys_parts.is_empty() && tools.is_empty() && non_sys.len() == 1 && non_sys[0].role == "user" {
        let raw = non_sys[0].content.as_deref().unwrap_or("").trim();
        return raw.strip_prefix("/company ").unwrap_or(raw).to_string();
    }

    let mut out = String::new();
    if !sys_parts.is_empty() {
        out.push_str("[system instructions — follow strictly]\n");
        for s in sys_parts {
            out.push_str(s);
            out.push_str("\n\n");
        }
    }
    if !tools.is_empty() {
        out.push_str(
            "[tool bridge instructions]\n\
             Do NOT invoke your own built-in tools or claim `/company` is a missing skill. \
             You are acting as the model backend for HABI CODE. When you need to call one of \
             the tools below, output one or more XML blocks in this exact format:\n\
             <tool_call><function=TOOL_NAME><parameter=PARAM>VALUE</parameter></function></tool_call>\n\
             Available tools:\n",
        );
        for t in tools {
            out.push_str(&format!(
                "- {}: {} | params: {}\n",
                t.function.name, t.function.description, t.function.parameters
            ));
        }
        out.push('\n');
    }
    for m in &non_sys {
        let role = m.role.as_str();
        if let Some(c) = m.content.as_deref() {
            let trimmed = c.trim();
            if !trimmed.is_empty() {
                let clean = if role == "user" {
                    trimmed.strip_prefix("/company ").unwrap_or(trimmed)
                } else {
                    trimmed
                };
                if let Some(id) = m.tool_call_id.as_deref() {
                    out.push_str(&format!("[tool_result id={id}]\n{clean}\n\n"));
                } else {
                    out.push_str(&format!("[{role}]\n{clean}\n\n"));
                }
            }
        }
        if let Some(tcs) = &m.tool_calls {
            for tc in tcs {
                out.push_str(&format!(
                    "[assistant tool_call id={} name={}] {}\n\n",
                    tc.id, tc.function.name, tc.function.arguments
                ));
            }
        }
    }
    out.trim().to_string()
}

/// Parse one NDJSON event line from `opencode-cli.exe run --format json --thinking`.
fn parse_cli_json_line(line: &str) -> Vec<StreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
        return Vec::new();
    };
    let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
    let part = v.get("part");
    match kind {
        "reasoning" => part
            .and_then(|p| p.get("text"))
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(|t| vec![StreamEvent::Reasoning(t.to_string())])
            .unwrap_or_default(),
        "text" => part
            .and_then(|p| p.get("text"))
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(|t| vec![StreamEvent::Text(t.to_string())])
            .unwrap_or_default(),
        "tool_use" | "tool" => {
            let tool = part
                .and_then(|p| p.get("tool").or_else(|| p.get("name")))
                .and_then(Value::as_str)
                .unwrap_or("tool");
            vec![StreamEvent::Reasoning(format!("Using {tool}…\n"))]
        }
        "step_finish" => {
            if let Some(tok) = part.and_then(|p| p.get("tokens")) {
                let input = tok.get("input").and_then(Value::as_u64).unwrap_or(0);
                let output = tok.get("output").and_then(Value::as_u64).unwrap_or(0);
                let cache = tok.get("cache");
                let cached = cache.and_then(|c| c.get("read")).and_then(Value::as_u64).unwrap_or(0);
                let cache_write = cache.and_then(|c| c.get("write")).and_then(Value::as_u64).unwrap_or(0);
                if input > 0 || output > 0 || cached > 0 || cache_write > 0 {
                    return vec![StreamEvent::Usage(Usage { input, cached, cache_write, output })];
                }
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

/// Run a free OpenCode model through the local `opencode-cli.exe` binary,
/// passing the full system/history/tool prompt over `stdin` and streaming
/// NDJSON events (`--format json --thinking`) so thinking blocks, tool calls,
/// text, and token usage work natively in HABI CODE (including Company mode).
async fn stream_via_opencode_cli(
    cli_path: std::path::PathBuf,
    model: &str,
    messages: &[ChatMsg],
    tools: &[ToolSpec],
) -> Result<futures::stream::BoxStream<'static, Result<StreamEvent>>> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let prompt = Self::flatten_messages_for_cli(messages, tools);
    let cli_model = format!("opencode/{model}");
    let log_line = format!(
        "[provider] CLI bridge {} run --standalone --format json --thinking --model {} (prompt={}B tools={})",
        cli_path.display(),
        cli_model,
        prompt.len(),
        tools.len()
    );
    eprintln!("{log_line}");
    crate::server::core_log(&log_line);

    let mut child = tokio::process::Command::new(&cli_path)
        .args(["run", "--standalone", "--format", "json", "--thinking", "--model", &cli_model])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| anyhow!("failed to spawn {}: {e}", cli_path.display()))?;

    if let Some(mut stdin) = child.stdin.take() {
        let bytes = prompt.into_bytes();
        tokio::spawn(async move {
            let _ = stdin.write_all(&bytes).await;
            let _ = stdin.shutdown().await;
        });
    }

    let stdout = child.stdout.take().ok_or_else(|| anyhow!("opencode-cli stdout unavailable"))?;
    let stderr = child.stderr.take();
    let lines = tokio::io::BufReader::new(stdout).lines();

    struct CliState {
        child: tokio::process::Child,
        lines: tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
        stderr: Option<tokio::process::ChildStderr>,
        pending: std::collections::VecDeque<StreamEvent>,
        saw_text: bool,
        done: bool,
    }

    let state = CliState {
        child,
        lines,
        stderr,
        pending: std::collections::VecDeque::new(),
        saw_text: false,
        done: false,
    };

    let stream = futures::stream::unfold(state, |mut st| async move {
        loop {
            if let Some(ev) = st.pending.pop_front() {
                return Some((Ok(ev), st));
            }
            if st.done {
                return None;
            }
            match st.lines.next_line().await {
                Ok(Some(line)) => {
                    for ev in Self::parse_cli_json_line(&line) {
                        if matches!(ev, StreamEvent::Text(_)) {
                            st.saw_text = true;
                        }
                        st.pending.push_back(ev);
                    }
                }
                Ok(None) => {
                    st.done = true;
                    let status = st.child.wait().await;
                    let err_msg = if let Some(mut se) = st.stderr.take() {
                        use tokio::io::AsyncReadExt;
                        let mut buf = String::new();
                        let _ = se.read_to_string(&mut buf).await;
                        buf.trim().to_string()
                    } else {
                        String::new()
                    };
                    if let Ok(s) = status {
                        if !s.success() && !st.saw_text {
                            return Some((Err(anyhow!("opencode-cli exited {s}: {err_msg}")), st));
                        }
                    } else if let Err(e) = status {
                        if !st.saw_text {
                            return Some((Err(anyhow!("opencode-cli wait failed: {e}")), st));
                        }
                    }
                    return Some((Ok(StreamEvent::Done { finish_reason: Some("stop".into()) }), st));
                }
                Err(e) => {
                    st.done = true;
                    return Some((Err(anyhow!("reading opencode-cli stream: {e}")), st));
                }
            }
        }
    });

    Ok(Box::pin(stream))
}

/// Stream a chat completion. `tools` may be empty for plain chat.
    pub async fn stream(
        &self,
        model: &str,
        messages: &[ChatMsg],
        tools: &[ToolSpec],
    ) -> Result<futures::stream::BoxStream<'static, Result<StreamEvent>>> {
        if self.api == ProviderApi::Anthropic {
            return self.stream_anthropic(model, messages, tools).await;
        }
        let route_model = if model.trim().is_empty() { self.model.as_str() } else { model };
        let (eff_base, eff_key) = self.effective_endpoint(route_model);
        if !cfg!(test)
            && is_free_opencode_model(route_model)
            && std::env::var_os("OPENCODE_DISABLE_CLI_BRIDGE").is_none()
        {
            if let Some(cli_path) = Self::find_opencode_cli() {
                return Self::stream_via_opencode_cli(cli_path, route_model, messages, tools).await;
            }
        }
        let mut body = json!({ "model": route_model, "messages": messages, "stream": true });
        if !tools.is_empty() {
            body["tools"] = serde_json::to_value(tools)?;
        }
        if self.stream_usage {
            body["stream_options"] = json!({ "include_usage": true });
        }
        // (A rule here once forced reasoning_effort="none" for gpt-6-luna
        // with tools; lumoncode answers that with 400 on every request.
        // Checked live: no effort, or "low", works.)
        if let Some(effort) = &self.reasoning_effort {
            // OpenAI's own API and OpenCode inference take `reasoning_effort`;
            // OpenRouter and most routers take `reasoning.effort`.
            set_reasoning_effort(&mut body, eff_base, effort);
        }
        self.add_temperature(&mut body);
        if crate::attachments::model_sees_images(&self.images, route_model) {
            crate::attachments::attach_images(&mut body);
        }
        if self.cache_markers(route_model) {
            add_openai_cache_markers(&mut body);
        }
        // Bound the reply to the room the context window has left. Sending
        // nothing lets a small server generate until the window is full and
        // cut the reply off mid-text; sending the raw config value could
        // overshoot the window and get the request rejected. Only sent when
        // the window is known — a strict server would otherwise reject a
        // max_tokens that does not fit.
        let limit = self.context.load(std::sync::atomic::Ordering::Relaxed);
        if limit > 0 {
            let est = estimate_prompt_tokens(&body);
            let room = limit.saturating_sub(est).saturating_sub(256);
            if room > 0 {
                body["max_tokens"] = json!((self.max_tokens as usize).min(room));
            }
        }
        let url = format!("{eff_base}/chat/completions");
        let key_src = if eff_key == "public" {
            "opencode-public"
        } else if eff_key.is_empty() {
            "none"
        } else {
            "configured-key"
        };
        let log_line = format!("[provider] POST {url} model={route_model} api_key_source={key_src}");
        eprintln!("{log_line}");
        if !cfg!(test) {
            crate::server::core_log(&log_line);
        }
        let resp = self
            .send_body(&url, body, |body| {
                let req = with_auth(self.http.post(&url), self.api, eff_key);
                apply_opencode_headers(req, eff_base).json(body)
            })
            .await?;
        Ok(Box::pin(sse_event_stream_idle(resp.bytes_stream(), self.stall, self.keepalive_idle)))
    }

    /// Send prompt-caching markers for this model? (`provider.prompt_cache`)
    /// "auto": always for Anthropic's API; on OpenAI-style routers only for
    /// Claude models (others cache a repeated prompt start on their own).
    fn cache_markers(&self, model: &str) -> bool {
        use crate::config::PromptCache;
        match self.prompt_cache {
            PromptCache::On => true,
            PromptCache::Off => false,
            PromptCache::Auto => {
                let m = model.to_ascii_lowercase();
                self.api == ProviderApi::Anthropic || m.contains("claude") || m.contains("anthropic/")
            }
        }
    }

    /// Switch the active model in place (used by `/model <id>`). The client is
    /// shared behind a mutex, so every later call — agent loop, one-shot
    /// helpers, team workers — picks up the new model.
    pub fn set_model(&mut self, model: &str) {
        self.model = model.to_string();
        // The new model may take the temperature the old one rejected.
        self.temperature_rejected.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// Do the free models belong in this client's model list? Yes for the
    /// OpenCode inference endpoint, and for a client with no key (or the
    /// placeholder `public` key), which can use the free tier as it is.
    pub fn wants_free_models(&self) -> bool {
        let key = self.api_key.trim();
        is_opencode_provider(&self.base_url) || key.is_empty() || key.eq_ignore_ascii_case("public")
    }

    /// `GET {base}/models` — the ids the endpoint advertises. Best-effort:
    /// endpoints that do not implement it (or answer with a different shape)
    /// simply yield an empty list instead of erroring the caller. When
    /// [`Client::wants_free_models`], the free catalogue's ids come first,
    /// merged with the endpoint's own list. A refused listing still errors
    /// (the caller may fall back to the free ids alone).
    pub async fn list_models(&self) -> Result<Vec<String>> {
        let req = with_auth(self.http.get(format!("{}/models", self.base_url)), self.api, &self.api_key)
            .timeout(self.request_timeout);
        let url = format!("{}/models", self.base_url);
        let resp = req.send().await.map_err(|e| anyhow::anyhow!("listing models at {url}: {}", send_error_text(&e)))?;
        // T-052: say why (a 401 or 404 with the server's words), instead of
        // an empty list that looks like "this server has no models".
        let status = resp.status();
        if !status.is_success() {
            let text = error_body(resp, self.request_timeout).await;
            let excerpt: String = text.trim().chars().take(200).collect();
            anyhow::bail!("listing models at {url}: the provider returned {status}: {excerpt}");
        }
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        // OpenAI shape: { data: [{ id }] }. Ollama-ish: { models: [{ name }] }.
        let mut ids: Vec<String> = Vec::new();
        if let Some(arr) = body.get("data").and_then(Value::as_array) {
            for m in arr {
                if let Some(id) = m.get("id").and_then(Value::as_str) {
                    ids.push(id.to_string());
                }
            }
        } else if let Some(arr) = body.get("models").and_then(Value::as_array) {
            for m in arr {
                let id = m.get("id").or_else(|| m.get("name")).and_then(Value::as_str);
                if let Some(id) = id {
                    ids.push(id.to_string());
                }
            }
        } else if let Some(arr) = body.as_array() {
            for m in arr {
                if let Some(id) = m.as_str() {
                    ids.push(id.to_string());
                }
            }
        }
        ids.sort();
        ids.dedup();
        if self.wants_free_models() {
            // Fetched only once the endpoint answered: a refused listing
            // keeps its error (and pays no catalogue fetch).
            ids = merge_free_first(free_model_ids().await, ids);
        }
        Ok(ids)
    }
}

/// Convert the raw SSE byte stream into StreamEvents, handling partial lines.
/// A single `data:` line can yield several events (e.g. a tool_call delta *and*
/// a finish_reason), so we buffer parsed events in a queue and emit one per poll.
/// Mark where an OpenAI-style request may be cached (`cache_control`, the
/// form OpenRouter passes on to Anthropic): the system prompt, the last user
/// message (where this turn started) and the newest message. Each later
/// request repeats all of that unchanged, so it is read from the cache
/// instead of being paid in full. Anthropic allows 4 markers; this uses 3.
fn add_openai_cache_markers(body: &mut Value) {
    let Some(msgs) = body["messages"].as_array_mut() else { return };
    let mut marks: Vec<usize> = Vec::new();
    if let Some(i) = msgs.iter().position(|m| m["role"] == "system") {
        marks.push(i);
    }
    if let Some(i) = msgs.iter().rposition(|m| m["role"] == "user") {
        marks.push(i);
    }
    if !msgs.is_empty() {
        marks.push(msgs.len() - 1);
    }
    marks.sort_unstable();
    marks.dedup();
    for i in marks {
        let m = &mut msgs[i];
        // Only plain text can carry the marker; empty text is rejected.
        let Some(text) = m["content"].as_str().filter(|t| !t.trim().is_empty()) else { continue };
        let text = text.to_string();
        m["content"] = json!([{ "type": "text", "text": text, "cache_control": { "type": "ephemeral" } }]);
    }
}

/// What one attached image costs in prompt tokens, roughly (a ~1 MP
/// screenshot on OpenAI's and Anthropic's tilings).
const IMAGE_TOKENS: usize = 1_600;

/// Rough prompt size of a request body in tokens: 4 bytes of JSON per
/// token, but an attached image counts `IMAGE_TOKENS` instead of its base64
/// (a 1 MB screenshot is not 250K tokens; counting it so dropped or
/// omitted `max_tokens` whenever a picture went along).
fn estimate_prompt_tokens(body: &Value) -> usize {
    let total = serde_json::to_string(body).map(|s| s.len()).unwrap_or(0);
    let (mut images, mut image_bytes) = (0usize, 0usize);
    for m in body["messages"].as_array().into_iter().flatten() {
        for part in m["content"].as_array().into_iter().flatten() {
            if let Some(url) = part["image_url"]["url"].as_str() {
                images += 1;
                image_bytes += url.len();
            }
        }
    }
    total.saturating_sub(image_bytes) / 4 + images * IMAGE_TOKENS
}

/// How long to wait for the usage chunk after a finish_reason when the
/// server sends no `[DONE]`.
const USAGE_GRACE: std::time::Duration = std::time::Duration::from_millis(1500);

/// One read from `SseLines::next`.
pub(crate) enum SseRead {
    /// A complete line, trimmed.
    Line(String),
    /// No bytes arrived within the wait.
    Stalled,
    /// The transport failed mid-stream.
    Failed(reqwest::Error),
    /// The server closed the stream; whatever followed the last newline
    /// (trimmed, often empty).
    Closed(String),
}

/// Splits an SSE byte stream into lines, waiting at most `wait` for each
/// read. Shared by the OpenAI and Anthropic parsers, which differ only in
/// what a line means and how long they wait. Remembers how far the buffer
/// was already searched for a newline, so one long line arriving in many
/// small chunks is not rescanned from the start each time.
pub(crate) struct SseLines {
    src: futures::stream::BoxStream<'static, reqwest::Result<bytes::Bytes>>,
    buf: Vec<u8>,
    /// `buf[..scanned]` holds no newline.
    scanned: usize,
    /// When the last line that was not a keep-alive comment arrived (kept
    /// up to date by the parser that reads the lines).
    pub(crate) last_data: std::time::Instant,
}

impl SseLines {
    pub(crate) fn new(
        byte_stream: impl futures::Stream<Item = reqwest::Result<bytes::Bytes>> + Send + 'static,
    ) -> Self {
        Self { src: Box::pin(byte_stream), buf: Vec::new(), scanned: 0, last_data: std::time::Instant::now() }
    }

    pub(crate) async fn next(&mut self, wait: std::time::Duration) -> SseRead {
        loop {
            if let Some(off) = self.buf[self.scanned..].iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=self.scanned + off).collect();
                self.scanned = 0;
                return SseRead::Line(String::from_utf8_lossy(&line).trim().to_string());
            }
            self.scanned = self.buf.len();
            match tokio::time::timeout(wait, self.src.next()).await {
                Err(_) => return SseRead::Stalled,
                Ok(Some(Ok(bytes))) => self.buf.extend_from_slice(&bytes),
                Ok(Some(Err(e))) => return SseRead::Failed(e),
                Ok(None) => {
                    let rest = String::from_utf8_lossy(&self.buf).trim().to_string();
                    self.buf.clear();
                    self.scanned = 0;
                    return SseRead::Closed(rest);
                }
            }
        }
    }
}

/// Note a `data:` line whose JSON could not be read (the first few only,
/// in core.log): silently dropping them hid a server sending a shape the
/// parser does not know.
pub(crate) fn log_unparsed_sse(data: &str) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEEN: AtomicUsize = AtomicUsize::new(0);
    if cfg!(test) || SEEN.fetch_add(1, Ordering::Relaxed) >= 5 {
        return;
    }
    let head: String = data.chars().take(200).collect();
    crate::server::core_log(&format!("[provider] unreadable SSE data line ({} bytes): {head}", data.len()));
}

/// Default for [`Client::keepalive_idle`].
const KEEPALIVE_IDLE: std::time::Duration = std::time::Duration::from_secs(300);

#[cfg(test)]
fn sse_event_stream(
    byte_stream: impl futures::Stream<Item = reqwest::Result<bytes::Bytes>> + Send + 'static,
    stall: std::time::Duration,
) -> impl futures::Stream<Item = Result<StreamEvent>> + Send + 'static {
    sse_event_stream_idle(byte_stream, stall, KEEPALIVE_IDLE)
}

fn sse_event_stream_idle(
    byte_stream: impl futures::Stream<Item = reqwest::Result<bytes::Bytes>> + Send + 'static,
    stall: std::time::Duration,
    keepalive_idle: std::time::Duration,
) -> impl futures::Stream<Item = Result<StreamEvent>> + Send + 'static {
    // State: (line reader, pending parsed events, the `Done` held back while
    // the usage chunk may still come, the newest usage seen, terminal seen).
    //
    // Usage is held to the end and sent once: some servers (a minimax proxy,
    // seen live) put the running total on EVERY chunk, and passing each one
    // on saved one 13.6K-token request 48 times (~650K phantom tokens).
    // The totals are cumulative, so the last one is the request's.
    futures::stream::unfold(
        (SseLines::new(byte_stream), std::collections::VecDeque::new(), None::<StreamEvent>, None::<Usage>, false),
        move |(mut lines, mut pending, mut held, mut usage, mut done)| async move {
            // The held usage, then the held `Done`: readers stop at `Done`.
            fn finish(
                pending: &mut std::collections::VecDeque<StreamEvent>,
                usage: &mut Option<Usage>,
                held: &mut Option<StreamEvent>,
            ) {
                pending.extend(usage.take().map(StreamEvent::Usage));
                pending.extend(held.take());
            }
            loop {
                // 1) Emit any already-parsed event first.
                if let Some(ev) = pending.pop_front() {
                    return Some((Ok(ev), (lines, pending, held, usage, done)));
                }
                // 2) If we saw terminal [DONE] and drained pending, stop.
                if done {
                    return None;
                }
                // 3) Next line. Bound the wait: a silent stream means a dead
                //    provider/tunnel — surface an error instead of hanging
                //    the agent loop forever. After a finish_reason, wait only
                //    briefly for the usage chunk.
                let wait = if held.is_some() { USAGE_GRACE } else { stall };
                match lines.next(wait).await {
                    // A keep-alive comment, or the blank line that ends any
                    // event (after a comment too): not reply data.
                    SseRead::Line(line) if line.is_empty() || line.starts_with(':') => {
                        if lines.last_data.elapsed() > keepalive_idle {
                            pending.extend(usage.take().map(StreamEvent::Usage));
                            return Some((
                                Err(anyhow!(
                                    "provider stream stalled: only keep-alive messages for {}s, no reply data",
                                    keepalive_idle.as_secs()
                                )),
                                (lines, pending, held, usage, true),
                            ));
                        }
                    }
                    SseRead::Line(line) => {
                        lines.last_data = std::time::Instant::now();
                        // B-21: an `error` frame fails the stream loudly.
                        if let Some(msg) = sse_error_message(&line) {
                            pending.extend(usage.take().map(StreamEvent::Usage));
                            // A free-limit error frame gets the same marker
                            // and `/reset` hint as an HTTP free-limit answer.
                            let err = if free_limit_message(&msg) {
                                anyhow!(
                                    "provider.free-limit: the free usage limit is reached ({msg}) — run /reset \
                                     to reset the free usage, or wait for it to refill"
                                )
                            } else {
                                anyhow!("provider error: {msg}")
                            };
                            return Some((Err(err), (lines, pending, held, usage, true)));
                        }
                        if let Some((events, line_done)) = parse_sse_line(&line) {
                            // B-21: `[DONE]` or a finish_reason ends the reply. A
                            // finish_reason is held back until `[DONE]` (or a short
                            // quiet spell): the usage chunk comes after it.
                            for ev in events {
                                match ev {
                                    StreamEvent::Done { .. } if held.is_none() => held = Some(ev),
                                    StreamEvent::Usage(u) => usage = Some(u),
                                    _ if held.is_some() => {} // nothing else after the finish
                                    _ => pending.push_back(ev),
                                }
                            }
                            if line_done {
                                finish(&mut pending, &mut usage, &mut held);
                                done = true;
                            }
                        }
                    }
                    SseRead::Stalled if held.is_some() => {
                        finish(&mut pending, &mut usage, &mut held);
                        done = true;
                    }
                    SseRead::Stalled => {
                        pending.extend(usage.take().map(StreamEvent::Usage));
                        return Some((
                            Err(anyhow!("provider stream stalled: no data for {}s", stall.as_secs())),
                            (lines, pending, held, usage, true),
                        ));
                    }
                    SseRead::Failed(e) => {
                        pending.extend(usage.take().map(StreamEvent::Usage));
                        return Some((Err(anyhow!("stream error: {e}")), (lines, pending, held, usage, true)));
                    }
                    SseRead::Closed(rest) if held.is_some() => {
                        // Closed after a finish_reason: the reply is complete.
                        if let Some((events, _)) = parse_sse_line(&rest) {
                            for ev in events {
                                if let StreamEvent::Usage(u) = ev {
                                    usage = Some(u);
                                }
                            }
                        }
                        finish(&mut pending, &mut usage, &mut held);
                        done = true;
                    }
                    SseRead::Closed(rest) => {
                        // B-21: closed before `[DONE]` and before any finish_reason.
                        // A last line without its newline still counts.
                        if let Some((events, line_done)) = parse_sse_line(&rest) {
                            if line_done || events.iter().any(|e| matches!(e, StreamEvent::Done { .. })) {
                                for ev in events {
                                    match ev {
                                        StreamEvent::Usage(u) => usage = Some(u),
                                        StreamEvent::Done { .. } if held.is_none() => held = Some(ev),
                                        StreamEvent::Done { .. } => {}
                                        _ => pending.push_back(ev),
                                    }
                                }
                                finish(&mut pending, &mut usage, &mut held);
                                done = true;
                                continue;
                            }
                        }
                        pending.extend(usage.take().map(StreamEvent::Usage));
                        return Some((
                            Err(anyhow!(
                                "provider stream ended early: the connection closed before \
                                 the reply was finished"
                            )),
                            (lines, pending, held, usage, true),
                        ));
                    }
                }
            }
        },
    )
}

// The message of a mid-stream error frame such as
/// `data: {"error": {"message": "..."}}` (B-21), or `None` for other lines.
fn sse_error_message(line: &str) -> Option<String> {
    let data = line.strip_prefix("data:")?.trim();
    if !data.starts_with('{') || !data.contains("\"error\"") {
        return None;
    }
    let v: Value = serde_json::from_str(data).ok()?;
    let err = v.get("error").filter(|e| !e.is_null())?;
    let msg = err.get("message").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| err.to_string());
    // The code/type tells a bad key or a filter from an overload (retry or not).
    let kind = ["code", "type"].iter().find_map(|k| err.get(*k).and_then(Value::as_str)).filter(|k| !msg.contains(k));
    let msg = match kind {
        Some(kind) => format!("{kind}: {msg}"),
        None => msg,
    };
    Some(msg.chars().take(400).collect())
}

/// Parse one SSE line. Returns the events it produced (possibly empty) and
/// whether this was the terminal `[DONE]` sentinel. `None` = not a data line.
fn parse_sse_line(line: &str) -> Option<(Vec<StreamEvent>, bool)> {
    let data = line.strip_prefix("data:")?.trim();
    if data.is_empty() {
        return Some((Vec::new(), false));
    }
    if data == "[DONE]" {
        return Some((Vec::new(), true));
    }
    let chunk: SseChunk = match serde_json::from_str(data) {
        Ok(c) => c,
        Err(_) => {
            log_unparsed_sse(data);
            return None;
        }
    };
    let mut events = Vec::new();
    for choice in &chunk.choices {
        // Thinking first: reasoning precedes content within a turn, and on the
        // rare line carrying both, the order must stay reasoning → text.
        let reasoning = choice.delta.reasoning_content.as_ref().or(choice.delta.reasoning.as_ref());
        if let Some(text) = reasoning {
            if !text.is_empty() {
                events.push(StreamEvent::Reasoning(text.clone()));
            }
        }
        if let Some(text) = &choice.delta.content {
            if !text.is_empty() {
                events.push(StreamEvent::Text(text.clone()));
            }
        }
        for tc in &choice.delta.tool_calls {
            let (name, args_delta) = tc
                .function
                .as_ref()
                .map(|f| (f.name.clone(), f.arguments.clone().unwrap_or_default()))
                .unwrap_or((None, String::new()));
            events.push(StreamEvent::ToolCallDelta { index: tc.index, id: tc.id.clone(), name, args_delta });
        }
        if let Some(fr) = choice.finish_reason.as_ref().filter(|f| !f.is_empty()) {
            // Emitted AFTER any deltas on this same line so nothing is lost.
            events.push(StreamEvent::Done { finish_reason: Some(fr.clone()) });
        }
    }
    // Usage comes in its own chunk after the finish_reason (or on the same
    // line); it always goes before `Done`, where readers stop.
    if let Some(u) = chunk.usage.as_ref().and_then(Usage::from_openai) {
        let at = events.iter().position(|e| matches!(e, StreamEvent::Done { .. })).unwrap_or(events.len());
        events.insert(at, StreamEvent::Usage(u));
    }
    Some((events, false))
}

/// Accumulates streamed tool-call fragments into final calls.
#[derive(Default)]
pub struct ToolCallAccumulator {
    calls: std::collections::BTreeMap<usize, (String, String, String)>, // slot -> (id, name, args)
    /// B-21: provider `index` -> slot in `calls`.
    slot_of: std::collections::HashMap<usize, usize>,
    next_slot: usize,
}

impl ToolCallAccumulator {
    pub fn push(&mut self, ev: &StreamEvent) {
        if let StreamEvent::ToolCallDelta { index, id, name, args_delta } = ev {
            let new_id = id.as_deref().filter(|s| !s.is_empty());
            // B-21: some servers send every call as `index: 0`. A different id
            // on a known index means a new call, not more of the old one.
            let slot = match self.slot_of.get(index).copied() {
                Some(s) => {
                    let known = self.calls.get(&s).map(|c| c.0.as_str()).unwrap_or("");
                    let other_call = matches!(new_id, Some(n) if !known.is_empty() && known != n);
                    if other_call {
                        self.new_slot(*index)
                    } else {
                        s
                    }
                }
                None => self.new_slot(*index),
            };
            let entry = self.calls.entry(slot).or_default();
            if let Some(n) = new_id {
                entry.0 = n.to_string();
            }
            if let Some(name) = name {
                if !name.is_empty() {
                    entry.1 = name.clone();
                }
            }
            entry.2.push_str(args_delta);
        }
    }

    /// B-21: start a new call slot for provider `index`.
    fn new_slot(&mut self, index: usize) -> usize {
        let slot = self.next_slot;
        self.next_slot += 1;
        self.slot_of.insert(index, slot);
        slot
    }

    /// No call fragments arrived at all.
    pub fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }

    /// Returns final calls; args parsed as JSON (falls back to {"raw": args}).
    /// See also [`calls_in_text`] for models that write calls as text.
    /// B-21: empty args become `{}`; a missing id gets a generated one.
    pub fn finish(self) -> Vec<(String, String, Value)> {
        self.calls
            .into_values()
            .map(|(id, name, args)| {
                let v = if args.trim().is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(&args)
                        .ok()
                        .or_else(|| repair_cut_args(&name, &args))
                        .unwrap_or_else(|| json!({ "raw": args }))
                };
                let id = if id.is_empty() { crate::db::new_id("call") } else { id };
                (id, name, v)
            })
            .collect()
    }
}

/// Some servers drop the last stream chunk, so args arrive as
/// `{"question": "What next?` with the closing quote and braces missing.
/// Close them, but only for tools where a lost tail is harmless: a cut
/// `write` or `edit` must still fail rather than save half a file.
fn repair_cut_args(name: &str, args: &str) -> Option<Value> {
    const SAFE: [&str; 5] = ["ask_user", "read", "list", "glob", "grep"];
    if !SAFE.contains(&name) {
        return None;
    }
    let (mut in_str, mut escaped) = (false, false);
    let mut open = Vec::new();
    for c in args.chars() {
        if in_str {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' => open.push('}'),
            '[' => open.push(']'),
            '}' | ']' => {
                open.pop();
            }
            _ => {}
        }
    }
    if !in_str && open.is_empty() {
        return None;
    }
    let mut fixed = args.to_string();
    if escaped {
        fixed.pop();
    }
    if in_str {
        fixed.push('"');
    }
    let trimmed = fixed.trim_end().strip_suffix(',').unwrap_or(fixed.trim_end()).to_string();
    let closed: String = trimmed.chars().chain(open.iter().rev().copied()).collect();
    serde_json::from_str::<Value>(&closed).ok().filter(Value::is_object)
}

/// When the app may send its next request (B: shared rate-limit wait).
#[derive(Default)]
pub struct RateGate {
    until: std::sync::Mutex<Option<std::time::Instant>>,
}

impl RateGate {
    /// Hold every request for `wait` from now (a longer pause stays).
    fn pause(&self, wait: std::time::Duration) {
        let mut until = self.until.lock().unwrap_or_else(|e| e.into_inner());
        let end = std::time::Instant::now() + wait;
        if until.is_none_or(|u| u < end) {
            *until = Some(end);
        }
    }

    /// Return once no pause is in force.
    async fn wait(&self) {
        loop {
            let until = *self.until.lock().unwrap_or_else(|e| e.into_inner());
            match until {
                Some(u) if u > std::time::Instant::now() => tokio::time::sleep_until(u.into()).await,
                _ => return,
            }
        }
    }
}

/// Longest wait between two retries. A longer `Retry-After` is not waited
/// out: the request fails at once and the error says why.
const MAX_RETRY_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// "Busy, try again soon": rate limit, server errors, Anthropic's 529.
/// Anything else (400, 401, 404 …) means the request itself is wrong.
fn is_retryable_status(code: u16) -> bool {
    matches!(code, 429 | 500 | 502 | 503 | 504 | 529)
}

/// Is this request error the provider refusing the `temperature` field?
/// (HTTP 400 whose body names it, e.g. "Unsupported parameter:
/// 'temperature' is not supported with this model.")
fn rejects_temperature(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    e.contains("provider returned 400") && e.contains("temperature")
}

/// Most of an error body that is kept (only 400 characters are shown).
const ERROR_BODY_MAX: usize = 4096;

/// The start of an error response's body, read for at most `limit`: a
/// server that sends the status and then stalls must not hang the request
/// (T-041). Whatever arrived in time is kept.
async fn error_body(resp: reqwest::Response, limit: std::time::Duration) -> String {
    let deadline = tokio::time::Instant::now() + limit;
    let mut stream = resp.bytes_stream();
    let mut buf = Vec::new();
    while buf.len() < ERROR_BODY_MAX {
        match tokio::time::timeout_at(deadline, stream.next()).await {
            Ok(Some(Ok(chunk))) => buf.extend_from_slice(&chunk),
            _ => break,
        }
    }
    buf.truncate(ERROR_BODY_MAX);
    String::from_utf8_lossy(&buf).into_owned()
}

/// A failed request in plain words: what happened and the innermost cause
/// ("could not connect: No connection could be made…"), not reqwest's
/// Debug dump or just its outermost "error sending request". Used for the
/// heartbeat and for chat requests (T-049).
pub fn send_error_text(e: &reqwest::Error) -> String {
    let kind = if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "could not connect"
    } else {
        "request failed"
    };
    let mut cause = String::new();
    let mut src = std::error::Error::source(e);
    while let Some(s) = src {
        cause = s.to_string();
        src = s.source();
    }
    if cause.is_empty() {
        kind.to_string()
    } else {
        format!("{kind}: {cause}")
    }
}

/// True when a send error is an OS socket permission/firewall denial
/// (e.g. Windows WSAEACCES / `os error 10013`) where blind retrying only
/// stalls before failing with the same error.
fn is_socket_permission_error(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("os error 10013") || lower.contains("forbidden by its access permissions")
}

/// The connection failed or broke before the response headers. Not
/// retried: a full request timeout (it already waited), a bad URL, or an OS
/// socket permission/firewall denial (e.g. `os error 10013`).
fn is_retryable_send_error(e: &reqwest::Error) -> bool {
    if is_socket_permission_error(&send_error_text(e)) {
        return false;
    }
    e.is_connect() || (e.is_request() && !e.is_timeout())
}

/// `Retry-After: <seconds>`. The rare HTTP-date form is ignored.
fn retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim().parse::<u64>().ok()
}

/// Wait before retry number `attempt` (1, 2, 3 …): base, 2×base, 4×base …
fn backoff_delay(base: std::time::Duration, attempt: u32) -> std::time::Duration {
    let factor = 1u32 << attempt.saturating_sub(1).min(16);
    base.saturating_mul(factor).min(MAX_RETRY_WAIT)
}

/// 0–249 ms extra, so many clients do not retry at the same moment.
/// `RandomState` is randomly keyed per process: enough for jitter.
fn jitter() -> std::time::Duration {
    use std::hash::BuildHasher;
    let n = std::collections::hash_map::RandomState::new().hash_one(std::time::SystemTime::now());
    std::time::Duration::from_millis(n % 250)
}

use crate::config::ProviderApi;

/// Value of the `anthropic-version` header.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Put the API key on a request the way the configured API expects it.
/// OpenAI-compatible: `Authorization: Bearer <key>` (skipped for an empty
/// key, e.g. local Ollama). Anthropic: `x-api-key` plus `anthropic-version`.
pub fn with_auth(req: reqwest::RequestBuilder, api: ProviderApi, api_key: &str) -> reqwest::RequestBuilder {
    match api {
        ProviderApi::OpenAi if api_key.is_empty() => req,
        ProviderApi::OpenAi => req.bearer_auth(api_key),
        ProviderApi::Anthropic => {
            let req = req.header("anthropic-version", ANTHROPIC_VERSION);
            if api_key.is_empty() {
                req
            } else {
                req.header("x-api-key", api_key)
            }
        }
    }
}

/// Tool calls a model wrote into its reply text instead of the API's
/// `tool_calls` field (Qwen and Hermes-style chat templates served without
/// a tool parser, e.g. some Ollama/llama.cpp setups). Two forms:
///
/// ```text
/// <tool_call><function=list><parameter=path>.</parameter></function></tool_call>
/// <tool_call>{"name": "list", "arguments": {"path": "."}}</tool_call>
/// ```
///
/// Returns the text with the calls taken out, and the calls (id, name,
/// arguments). No `<tool_call>` = the text unchanged and no calls.
pub fn calls_in_text(text: &str) -> (String, Vec<(String, String, Value)>) {
    let mut calls = Vec::new();
    let mut rest = String::new();
    let mut s = text;
    while let Some(start) = s.find("<tool_call>") {
        rest.push_str(&s[..start]);
        let after = &s[start + "<tool_call>".len()..];
        let (body, next) = match after.find("</tool_call>") {
            Some(end) => (&after[..end], &after[end + "</tool_call>".len()..]),
            None => (after, ""), // cut off: take what is there
        };
        if let Some(call) = parse_one_text_call(body) {
            let id = text_call_id(calls.len());
            calls.push((id, call.0, call.1));
        } else {
            rest.push_str(&s[start..start + "<tool_call>".len()]);
            rest.push_str(body);
        }
        s = next;
    }
    rest.push_str(s);
    if calls.is_empty() {
        // No wrapper anywhere: the one-line `CALL {…}` the guide teaches
        // with its marker or the wrapper lost, or a reply that is nothing
        // but the JSON object. Without this the turn ends with JSON on
        // screen and no tool ran (seen 2026-10-26 with a 32B coder model,
        // which answered with three such lines at once).
        let mut work = rest;
        while let Some((clean, call)) = unwrapped_call(&work) {
            calls.push((text_call_id(calls.len()), call.0, call.1));
            work = clean;
        }
        if calls.is_empty() {
            return (text.to_string(), calls);
        }
        return (work.trim().to_string(), calls);
    }
    (rest.trim().to_string(), calls)
}

/// Ids for calls read out of reply text: a per-reply index alone made every
/// reply's first call `txt_0_<pid>`, so a chat full of text calls repeated the
/// same ids and the results no longer paired with their calls (seen live in a
/// saved session).
fn text_call_id(index: usize) -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!("txt_{}_{}_{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed), index)
}

/// A call written without any `<tool_call> …` wrapper: the `CALL {…}` line
/// the guide teaches, or a reply that is exactly one JSON object. Returns the
/// text with the call taken out and the call (name, arguments).
fn unwrapped_call(text: &str) -> Option<(String, (String, Value))> {
    // 1. The taught marker, on one line.
    let mut from = 0;
    while let Some(rel) = text[from..].find("CALL") {
        let start = from + rel;
        let at = start + "CALL".len();
        from = at.max(from + 1);
        let after = &text[at..];
        let line = &after[..after.find('\n').unwrap_or(after.len())];
        let Some(brace) = line.find('{') else { continue };
        let Some(obj) = json_object_at(text, at + brace) else { continue };
        let Some(call) = parse_one_text_call(obj) else { continue };
        let mut clean = String::new();
        clean.push_str(&text[..start]);
        clean.push_str(&text[at + brace + obj.len()..]);
        return Some((clean, call));
    }
    // 2. Nothing but the object (the model dropped the marker too).
    let t = text.trim();
    let obj = json_object_at(t, 0)?;
    if obj.len() != t.len() {
        return None;
    }
    parse_one_text_call(obj).map(|call| (String::new(), call))
}

/// The balanced `{…}` object starting at `start` — string- and escape-aware,
/// so an argument containing a brace does not end it early.
fn json_object_at(s: &str, start: usize) -> Option<&str> {
    let b = s.as_bytes();
    if b.get(start) != Some(&b'{') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    for (i, &c) in b.iter().enumerate().skip(start) {
        let ch = c as char;
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[start..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_one_text_call(body: &str) -> Option<(String, Value)> {
    let b = body.trim();
    // JSON form. The name is under `name` (OpenAI's shape), or `tool` /
    // `function`: writing a call by hand this model picked `tool` and put
    // the arguments next to it (seen live 2026-10-26), and a call that is
    // not read leaves the turn ending with the XML as the answer.
    if b.starts_with('{') {
        let v: Value = serde_json::from_str(b).ok()?;
        let name = ["name", "tool", "function"].iter().find_map(|k| v.get(*k)?.as_str())?.to_string();
        let args = match v.get("arguments").or_else(|| v.get("parameters")) {
            Some(Value::String(s)) => serde_json::from_str(s).unwrap_or_else(|_| serde_json::json!({ "raw": s })),
            Some(a) => a.clone(),
            // Flat form: the arguments are the object's other keys.
            None => {
                let mut flat = v.clone();
                if let Some(o) = flat.as_object_mut() {
                    for k in ["name", "tool", "function"] {
                        o.remove(k);
                    }
                }
                flat
            }
        };
        return Some((name, args));
    }
    // XML form: <function=NAME> <parameter=KEY>VALUE</parameter> ... </function>
    // Weak models drop pieces of it (seen: `function=bash>` without `<`, a
    // value with no `</parameter>`), so only `function=` / `parameter=`
    // and the `>` after the name are required.
    let f = b.find("function=")?;
    let after = &b[f + "function=".len()..];
    let name_end = after.find('>')?;
    let name = after[..name_end].trim().trim_matches(['"', '\'']).to_string();
    if name.is_empty() || name.contains(char::is_whitespace) {
        return None;
    }
    let mut args = serde_json::Map::new();
    let mut p = &after[name_end + 1..];
    while let Some(ps) = p.find("parameter=") {
        let a = &p[ps + "parameter=".len()..];
        let Some(ke) = a.find('>') else { break };
        let key = a[..ke].trim().trim_matches(['"', '\'']).to_string();
        let v = &a[ke + 1..];
        // The value ends at `</parameter>`, else at the next parameter or
        // the end of the function, whichever comes first.
        let ends = [v.find("</parameter>"), v.find("<parameter="), v.find("\nparameter="), v.find("</function>")];
        let end = ends.iter().flatten().min().copied().unwrap_or(v.len());
        let raw = &v[..end];
        let next = if v[end..].starts_with("</parameter>") { &v[end + "</parameter>".len()..] } else { &v[end..] };
        // One newline around the value belongs to the template, not the value.
        let raw = raw.strip_prefix('\n').unwrap_or(raw);
        let raw = raw.strip_suffix('\n').unwrap_or(raw);
        let value = match serde_json::from_str::<Value>(raw.trim()) {
            Ok(v @ (Value::Number(_) | Value::Bool(_) | Value::Array(_) | Value::Object(_))) => v,
            _ => Value::String(raw.to_string()),
        };
        args.insert(key, value);
        p = next;
    }
    Some((name, Value::Object(args)))
}

#[cfg(test)]
mod text_call_tests {
    use super::*;

    #[test]
    fn qwen_xml_calls_in_text_are_read() {
        let t =
            "Let me look.\n<tool_call>\n<function=list>\n<parameter=path>\n.\n</parameter>\n</function>\n</tool_call>";
        let (rest, calls) = calls_in_text(t);
        assert_eq!(rest, "Let me look.");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, "list");
        assert_eq!(calls[0].2, serde_json::json!({"path": "."}));
        let t = "<tool_call><function=read><parameter=path>src/a.rs</parameter><parameter=limit>40</parameter></function></tool_call>\n<tool_call><function=write><parameter=path>b.txt</parameter><parameter=content>\nline1\nline2\n</parameter></function></tool_call>";
        let (_, calls) = calls_in_text(t);
        assert_eq!(calls[0].2, serde_json::json!({"path": "src/a.rs", "limit": 40}));
        assert_eq!(calls[1].2, serde_json::json!({"path": "b.txt", "content": "line1\nline2"}));
    }

    /// Seen live: the `<` before `function=` missing, and a value without
    /// its closing tag.
    #[test]
    fn broken_xml_calls_are_still_read() {
        let t = "<tool_call>\nfunction=bash>\n<parameter=command>\ncd C:\\x && git status\n</parameter>\n<parameter=description>\nCheck git\n</parameter>\n</function>\n</tool_call>";
        let (rest, calls) = calls_in_text(t);
        assert_eq!(rest, "");
        assert_eq!(calls[0].1, "bash");
        assert_eq!(calls[0].2["command"], "cd C:\\x && git status");
        let t = "<tool_call><function=read><parameter=path>a.txt<parameter=limit>5</function></tool_call>";
        let (_, calls) = calls_in_text(t);
        assert_eq!(calls[0].2, serde_json::json!({"path": "a.txt", "limit": 5}));
    }

    #[test]
    fn text_call_ids_are_unique_across_replies() {
        // The call marker is spelled with escapes here so this payload
        // never contains it.
        let t = "\x3ctool_call\x3e\x3cfunction=list\x3e\x3cparameter=path\x3e.\x3c/parameter\x3e\x3c/function\x3e\x3c/tool_call\x3e";
        let (_, a) = calls_in_text(t);
        let (_, b) = calls_in_text(t);
        assert_eq!(a.len(), 1, "{a:?}");
        assert_ne!(a[0].0, b[0].0, "a second reply's call must not reuse the first reply's id");
    }

    #[test]
    fn a_call_written_as_a_plain_line_is_read() {
        // The form the guide teaches, and the one a 32B coder model actually
        // copies (seen 2026-10-26): no `<tool_call> …` wrapper around it.
        let t = "Sure.\nCALL {\"name\":\"read\",\"arguments\":{\"path\":\"a.txt\"}}\nDone.";
        let (rest, calls) = calls_in_text(t);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].1, "read");
        assert_eq!(calls[0].2, serde_json::json!({"path": "a.txt"}));
        assert!(!rest.contains("CALL {"), "the call is taken out of the reply: {rest}");
    }

    #[test]
    fn a_reply_that_is_only_the_json_object_is_read() {
        // Same call with the marker dropped as well — a model that loses the
        // wrapper entirely would otherwise end the turn with JSON on screen.
        let t = "{\"name\":\"write\",\"arguments\":{\"path\":\"SUMMARY.md\",\"content\":\"# s\"}}";
        let (rest, calls) = calls_in_text(t);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].1, "write");
        assert_eq!(rest, "");
    }

    #[test]
    fn prose_that_is_not_a_call_is_left_alone() {
        let t = "I would CALL the read tool if I could.";
        let (rest, calls) = calls_in_text(t);
        assert!(calls.is_empty(), "{calls:?}");
        assert_eq!(rest, t);
        let jsonish = "The config is {\"a\": 1} — nothing to run here.";
        let (rest, calls) = calls_in_text(jsonish);
        assert!(calls.is_empty(), "{calls:?}");
        assert_eq!(rest, jsonish);
    }

    #[test]
    fn json_calls_in_text_are_read_and_plain_text_is_left_alone() {
        let (rest, calls) =
            calls_in_text("<tool_call>{\"name\": \"glob\", \"arguments\": {\"pattern\": \"**/*.rs\"}}</tool_call>");
        assert_eq!((rest.as_str(), calls[0].1.as_str()), ("", "glob"));
        assert_eq!(calls[0].2, serde_json::json!({"pattern": "**/*.rs"}));
        let (rest, calls) = calls_in_text("Plain answer, no calls.");
        assert!(calls.is_empty() && rest == "Plain answer, no calls.");
    }

    /// The flat form: the tool under `tool`, its arguments beside it, no
    /// `arguments` wrapper. Read live off this model, and unread it made a
    /// whole run end with the XML printed as the answer.
    #[test]
    fn flat_json_calls_are_read() {
        let t = "\x3ctool_call\x3e\n{\"tool\":\"read\",\"path\":\"notes/a.md\"}\n\x3c/tool_call\x3e";
        let (rest, calls) = calls_in_text(t);
        assert_eq!(rest, "");
        assert_eq!((calls.len(), calls[0].1.as_str()), (1, "read"));
        assert_eq!(calls[0].2, serde_json::json!({"path": "notes/a.md"}));
        // A bare name with no arguments stays an empty call.
        let (_, calls) = calls_in_text("\x3ctool_call\x3e{\"tool\":\"list\"}\x3c/tool_call\x3e");
        assert_eq!(calls[0].2, serde_json::json!({}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_inference_is_recognised_and_lookalikes_are_not() {
        assert!(is_opencode_provider(OPENCODE_INFERENCE));
        assert!(is_opencode_provider("https://opencode.ai/inference/anthropic/v1/"));
        assert!(!is_opencode_provider("https://opencode.ai/console"));
        assert!(!is_opencode_provider("https://opencode.ai.example.com/inference/openai/v1"));
        assert!(!is_opencode_provider("https://openrouter.ai/api/v1"));
        assert!(!is_opencode_provider(""));
    }

    #[test]
    fn free_limit_is_told_apart_from_an_ordinary_rate_limit() {
        assert!(free_limit_error(429, r#"{"error":{"type":"FreeUsageLimitError"}}"#));
        assert!(free_limit_error(429, "free usage limit reached"));
        assert!(!free_limit_error(429, "rate limit exceeded, retry later"));
        assert!(!free_limit_error(401, "free usage limit"));
        assert!(!free_limit_error(403, r#"{"error":{"type":"FreeUsageLimitError"}}"#));
        assert!(!free_limit_error(500, "provider.free-limit"));
        assert!(!free_limit_error(503, "free-limit exceeded"));
        assert!(free_limit_message("provider.free-limit: … run /reset"));
        assert!(!free_limit_message("provider returned 429: slow down"));
        assert!(!free_limit_message(
            "provider request to https://opencode.ai/inference/openai/v1/chat/completions failed: \
             could not connect: An attempt was made to access a socket in a way forbidden by its access permissions. (os error 10013)"
        ));
        assert!(!free_limit_message("provider returned 401 Unauthorized: free-limit"));
        assert!(!free_limit_message("provider returned 403 Forbidden: free usage limit"));
        assert!(!free_limit_message("provider returned 502 Bad Gateway: FreeUsageLimitError"));
        assert!(is_socket_permission_error(
            "could not connect: An attempt was made to access a socket in a way forbidden by its access permissions. (os error 10013)"
        ));
        assert!(!is_socket_permission_error("could not connect: Connection refused"));
        assert!(!is_socket_permission_error("timed out: operation timed out"));
    }

    /// A free-limit answer is not retried (waiting cannot fix it) and says
    /// how to get out: `/reset`.
    #[tokio::test]
    async fn a_free_limit_answer_names_reset_and_is_not_retried() {
        use axum::{http::StatusCode, routing::post, Router};
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async { (StatusCode::TOO_MANY_REQUESTS, r#"{"error":{"type":"FreeUsageLimitError"}}"#) }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let mut client = Client::new(&format!("http://{addr}/v1"), "public", "stub", 30).unwrap();
        client.max_retries = 3;
        client.retry_base = std::time::Duration::from_millis(1);
        let err = client.stream("stub", &[], &[]).await.err().expect("fails").to_string();
        assert!(err.contains("provider.free-limit") && err.contains("/reset"), "{err}");
        assert!(!err.contains("gave up after"), "not retried: {err}");
    }

    #[test]
    fn free_models_come_first_and_nothing_is_listed_twice() {
        let merged = merge_free_first(
            vec!["free-a".into(), "free-b".into()],
            vec!["free-b".into(), "paid-c".into(), "aaa".into()],
        );
        assert_eq!(merged, ["free-a", "free-b", "paid-c", "aaa"]);
    }

    /// `max_tokens` bounds the reply to the room the context window has
    /// left (a small server otherwise generates until the window is full
    /// and cuts the reply off mid-text) — but is only sent when the window
    /// is known, because a strict server rejects a max_tokens that does
    /// not fit.
    #[tokio::test]
    async fn max_tokens_is_bounded_by_the_known_context_window() {
        use axum::{routing::post, Router};
        use futures::StreamExt;
        use std::sync::{Arc, Mutex};
        let got: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let got2 = got.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |body: axum::extract::Json<Value>| {
                let got = got2.clone();
                async move {
                    *got.lock().unwrap() = Some(body.0);
                    let payload = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        payload.to_string(),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = Client::new(&format!("http://{addr}/v1"), "", "stub", 10).unwrap();
        let msgs =
            vec![ChatMsg { role: "user".into(), content: Some("hi".into()), tool_calls: None, tool_call_id: None }];

        // Unknown context: nothing sent.
        let mut s = client.stream("stub", &msgs, &[]).await.unwrap();
        let _ = s.next().await;
        assert!(got.lock().unwrap().take().unwrap().get("max_tokens").is_none());

        // Known context: bounded to the room that is left.
        client.set_context_limit(4_000);
        let mut s = client.stream("stub", &msgs, &[]).await.unwrap();
        let _ = s.next().await;
        let body = got.lock().unwrap().take().unwrap();
        let max = body["max_tokens"].as_u64().expect("max_tokens sent");
        assert!(max > 0 && max <= 4_000 - 256, "bounded to the window's room: {max}");
    }

    /// Build an SSE `data:` line from a real JSON value — no hand-escaping.
    fn sse_data(v: &Value) -> String {
        format!("data: {}\n\n", serde_json::to_string(v).unwrap())
    }

    /// One streamed chunk as OpenAI sends it.
    fn chunk(delta: Value, finish: Value) -> Value {
        json!({ "choices": [{ "delta": delta, "finish_reason": finish }] })
    }

    #[test]
    fn sse_text_line_parses() {
        let line = sse_data(&chunk(json!({"content": "hi"}), Value::Null));
        let (events, done) = parse_sse_line(line.trim()).unwrap();
        assert!(!done);
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], StreamEvent::Text(t) if t == "hi"));
    }

    #[test]
    fn sse_reasoning_content_parses_as_reasoning() {
        let line = sse_data(&chunk(json!({"reasoning_content": "let me think…"}), Value::Null));
        let (events, done) = parse_sse_line(line.trim()).unwrap();
        assert!(!done);
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], StreamEvent::Reasoning(t) if t == "let me think…"));
    }

    #[test]
    fn sse_openrouter_reasoning_field_and_order() {
        // OpenRouter uses `reasoning`; if one line carries reasoning AND
        // content, reasoning must be emitted first.
        let line = sse_data(&chunk(json!({"reasoning": "hmm", "content": "answer"}), Value::Null));
        let (events, _) = parse_sse_line(line.trim()).unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[0], StreamEvent::Reasoning(t) if t == "hmm"));
        assert!(matches!(&events[1], StreamEvent::Text(t) if t == "answer"));
    }

    #[test]
    fn sse_done_sentinel() {
        let (_, done) = parse_sse_line("data: [DONE]").unwrap();
        assert!(done);
    }

    #[test]
    fn finish_reason_does_not_clobber_tool_call() {
        // The critical regression: one line carrying BOTH a tool_call delta and
        // finish_reason must yield the delta AND a Done, not just Done.
        let line = sse_data(&chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_1", "function": {"name": "write", "arguments": "{}"}}]}),
            json!("tool_calls"),
        ));
        let (events, done) = parse_sse_line(line.trim()).unwrap();
        assert!(!done, "per-choice finish_reason must not terminate the stream");
        assert_eq!(events.len(), 2, "expected tool_call delta + Done");
        assert!(matches!(&events[0], StreamEvent::ToolCallDelta { name, .. } if name.as_deref() == Some("write")));
        assert!(matches!(&events[1], StreamEvent::Done { finish_reason: Some(fr) } if fr == "tool_calls"));
    }

    #[tokio::test]
    async fn unfold_parses_real_tool_call_payload() {
        // Two chunks that split the write-tool arguments, then [DONE].
        let payload = format!(
            "{}{}{}",
            sse_data(&chunk(
                json!({"tool_calls": [{"index": 0, "id": "call_1", "function": {"name": "write", "arguments": "{\"path\":\"e2e-marker.txt\","}}]}),
                Value::Null,
            )),
            sse_data(&chunk(
                json!({"tool_calls": [{"index": 0, "function": {"arguments": "\"content\":\"hello\"}"}}]}),
                json!("tool_calls"),
            )),
            "data: [DONE]\n\n",
        );
        let byte_stream = futures::stream::iter(vec![Ok::<_, reqwest::Error>(bytes::Bytes::from(payload))]);
        let mut s = Box::pin(sse_event_stream(byte_stream, std::time::Duration::from_secs(5)));
        let mut acc = ToolCallAccumulator::default();
        while let Some(ev) = s.next().await {
            acc.push(&ev.unwrap());
        }
        let calls = acc.finish();
        assert_eq!(calls.len(), 1, "expected one tool call from direct byte stream");
        assert_eq!(calls[0].1, "write");
        assert_eq!(calls[0].2["path"], "e2e-marker.txt");
        assert_eq!(calls[0].2["content"], "hello");
    }

    #[tokio::test]
    async fn stalled_transport_errors_instead_of_hanging() {
        use axum::{body::Body, routing::post, Router};
        // Emits one real SSE event, then the connection stays open but the
        // body never yields another byte — a wedged provider / dead tunnel.
        let event = sse_data(&chunk(json!({"content": "hi"}), Value::Null));
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move || {
                let event = event.clone();
                async move {
                    let body = futures::stream::once(async move { Ok::<_, std::io::Error>(bytes::Bytes::from(event)) })
                        .chain(futures::stream::pending());
                    ([(axum::http::header::CONTENT_TYPE, "text/event-stream")], Body::from_stream(body))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut client = Client::new(&format!("http://{addr}/v1"), "", "stub", 30).unwrap();
        client.stall = std::time::Duration::from_millis(300);
        let mut s = client.stream(&client.model, &[], &[]).await.unwrap();

        // First event arrives fine…
        let ev = tokio::time::timeout(std::time::Duration::from_secs(5), s.next())
            .await
            .expect("first event should arrive")
            .expect("stream should be open")
            .unwrap();
        assert!(matches!(ev, StreamEvent::Text(t) if t == "hi"));

        // …then the silence must surface as an error, not a hang.
        let stalled = tokio::time::timeout(std::time::Duration::from_secs(5), s.next())
            .await
            .expect("stall error should fire inside the stream, not hang the caller");
        let stalled = stalled.expect("stream item");
        assert!(stalled.is_err(), "expected a stall error after the silence");
    }

    /// `request_timeout_secs` bounds the wait for the headers, not the
    /// streamed body: a reply that keeps streaming for longer than the
    /// timeout must arrive whole (it was cut at 10 min before).
    #[tokio::test]
    async fn reply_streaming_longer_than_the_request_timeout_is_not_cut() {
        use axum::{body::Body, routing::post, Router};
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                let body = futures::stream::iter(0..6).then(|i| async move {
                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                    let line = if i < 5 {
                        sse_data(&chunk(json!({"content": format!("{i}")}), Value::Null))
                    } else {
                        sse_data(&chunk(json!({}), json!("stop"))) + "data: [DONE]\n\n"
                    };
                    Ok::<_, std::io::Error>(bytes::Bytes::from(line))
                });
                ([(axum::http::header::CONTENT_TYPE, "text/event-stream")], Body::from_stream(body))
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        // 1 s timeout; the reply takes ~1.8 s.
        let client = Client::new(&format!("http://{addr}/v1"), "", "stub", 1).unwrap();
        let s = client.stream(&client.model, &[], &[]).await.unwrap();
        let evs: Vec<_> = s.collect().await;
        let text: String = evs
            .iter()
            .map(|e| match e {
                Ok(StreamEvent::Text(t)) => t.clone(),
                Ok(_) => String::new(),
                Err(e) => panic!("stream failed: {e}"),
            })
            .collect();
        assert_eq!(text, "01234");
        assert!(matches!(evs.last(), Some(Ok(StreamEvent::Done { .. }))));
    }

    /// ...but a server that never sends the headers still times out.
    #[tokio::test]
    async fn no_response_headers_times_out() {
        use axum::{routing::post, Router};
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                "late"
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = Client::new(&format!("http://{addr}/v1"), "", "stub", 1).unwrap();
        let started = std::time::Instant::now();
        let err = client.stream(&client.model, &[], &[]).await.err().expect("timed out");
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    /// An image's base64 is not counted as prompt tokens: a 400 KB data URL
    /// with a 32K window still leaves room for a normal `max_tokens`.
    #[test]
    fn image_data_is_not_counted_as_prompt_tokens() {
        let url = format!("data:image/png;base64,{}", "A".repeat(400_000));
        let body = json!({ "messages": [
            { "role": "user", "content": [
                { "type": "text", "text": "look" },
                { "type": "image_url", "image_url": { "url": url } }
            ] }
        ] });
        let est = estimate_prompt_tokens(&body);
        assert!((IMAGE_TOKENS..IMAGE_TOKENS + 200).contains(&est), "{est}");
    }

    /// A long line arriving in many small chunks is split correctly (the
    /// reader remembers how far it searched).
    #[tokio::test]
    async fn sse_lines_joins_a_line_split_over_many_chunks() {
        let line = format!("data: {}\n", "x".repeat(10_000));
        let pieces: Vec<reqwest::Result<bytes::Bytes>> = line
            .as_bytes()
            .chunks(7)
            .map(|c| Ok(bytes::Bytes::copy_from_slice(c)))
            .chain(std::iter::once(Ok(bytes::Bytes::from_static(b"tail"))))
            .collect();
        let mut lines = SseLines::new(futures::stream::iter(pieces));
        let wait = std::time::Duration::from_secs(5);
        assert!(matches!(lines.next(wait).await, SseRead::Line(l) if l == line.trim()));
        assert!(matches!(lines.next(wait).await, SseRead::Closed(r) if r == "tail"));
    }

    #[test]
    fn accumulator_builds_call() {
        let mut acc = ToolCallAccumulator::default();
        for ev in [
            StreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call_1".into()),
                name: Some("bash".into()),
                args_delta: "{\"comm".into(),
            },
            StreamEvent::ToolCallDelta { index: 0, id: None, name: None, args_delta: "and\":\"ls\"}".into() },
        ] {
            acc.push(&ev);
        }
        let calls = acc.finish();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, "bash");
        assert_eq!(calls[0].2["command"], "ls");
    }
}

#[cfg(test)]
mod b21_stream_tests {
    use super::*;

    async fn collect(body: &str) -> Vec<Result<StreamEvent>> {
        let src = futures::stream::iter(vec![Ok::<_, reqwest::Error>(bytes::Bytes::from(body.to_string()))]);
        let mut s = Box::pin(sse_event_stream(src, std::time::Duration::from_secs(5)));
        let mut out = Vec::new();
        while let Some(ev) = s.next().await {
            let stop = ev.is_err();
            out.push(ev);
            if stop {
                break;
            }
        }
        out
    }

    #[tokio::test]
    async fn error_frame_fails_the_stream() {
        let out = collect("data: {\"error\":{\"message\":\"upstream overloaded\",\"code\":502}}\n\n").await;
        let err = out.last().unwrap().as_ref().unwrap_err().to_string();
        assert!(err.contains("upstream overloaded"), "{err}");
    }

    #[tokio::test]
    async fn early_close_is_an_error() {
        let out = collect("data: {\"choices\":[{\"delta\":{\"content\":\"hal\"}}]}\n\n").await;
        assert!(matches!(out[0], Ok(StreamEvent::Text(ref t)) if t == "hal"));
        let err = out.last().unwrap().as_ref().unwrap_err().to_string();
        assert!(err.contains("ended early"), "{err}");
    }

    #[tokio::test]
    async fn finish_without_done_and_missing_delta_are_fine() {
        // The last chunk has no `delta`, no newline, and there is no `[DONE]`.
        let out = collect(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
             data: {\"choices\":[{\"finish_reason\":\"stop\"}]}",
        )
        .await;
        assert_eq!(out.len(), 2, "text + done, no error");
        assert!(matches!(out[1], Ok(StreamEvent::Done { finish_reason: Some(ref f) }) if f == "stop"));
    }
}

#[cfg(test)]
mod b21_calls_tests {
    use super::*;

    fn delta(index: usize, id: Option<&str>, args: &str) -> StreamEvent {
        StreamEvent::ToolCallDelta {
            index,
            id: id.map(str::to_string),
            name: Some("read".into()),
            args_delta: args.into(),
        }
    }

    #[test]
    fn calls_that_reuse_index_zero_stay_separate() {
        let mut acc = ToolCallAccumulator::default();
        acc.push(&delta(0, Some("a"), "{\"path\":\"x\"}"));
        acc.push(&delta(0, Some("b"), "{\"path\":\"y\"}"));
        let calls = acc.finish();
        assert_eq!(calls.len(), 2);
        assert_eq!((calls[0].0.as_str(), calls[0].2["path"].as_str()), ("a", Some("x")));
        assert_eq!((calls[1].0.as_str(), calls[1].2["path"].as_str()), ("b", Some("y")));
    }

    #[test]
    fn missing_ids_and_empty_args_are_filled_in() {
        let mut acc = ToolCallAccumulator::default();
        acc.push(&delta(0, None, ""));
        acc.push(&delta(1, None, ""));
        let calls = acc.finish();
        assert_eq!(calls.len(), 2);
        assert!(!calls[0].0.is_empty() && calls[0].0 != calls[1].0, "{calls:?}");
        assert_eq!(calls[0].2, json!({}));
    }

    #[test]
    fn cut_args_are_closed_for_safe_tools_only() {
        let cut = "{\"options\": [\"Fix a bug\", \"Write tests\"], \"question\": \"What next?";
        let call = |name: &str| {
            let mut acc = ToolCallAccumulator::default();
            acc.push(&StreamEvent::ToolCallDelta {
                index: 0,
                id: Some("a".into()),
                name: Some(name.into()),
                args_delta: cut.into(),
            });
            acc.finish().remove(0).2
        };
        let asked = call("ask_user");
        assert_eq!(asked["question"], "What next?");
        assert_eq!(asked["options"][1], "Write tests");
        // A cut write keeps the raw marker, so it errors instead of saving half a file.
        assert!(call("write").get("raw").is_some());
        // A dangling key cannot be repaired.
        assert_eq!(repair_cut_args("read", "{\"path\": \"x\", \"lim"), None);
        // An escaped backslash before the cut does not end the string early.
        assert_eq!(repair_cut_args("read", "{\"path\": \"a\\\\b"), Some(json!({"path": "a\\b"})));
    }

    #[test]
    fn assistant_tool_call_message_sends_null_content() {
        let msg = ChatMsg { role: "assistant".into(), content: None, tool_calls: Some(vec![]), tool_call_id: None };
        let v = serde_json::to_value(&msg).unwrap();
        assert!(v.as_object().unwrap().contains_key("content"), "{v}");
        assert!(v["content"].is_null());
    }
}

#[cfg(test)]
mod f01_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn retry_rules() {
        let s = Duration::from_secs;
        assert_eq!(backoff_delay(s(1), 1), s(1));
        assert_eq!(backoff_delay(s(1), 3), s(4));
        assert_eq!(backoff_delay(s(1), 6), s(30), "capped at 30s");
        assert_eq!(backoff_delay(s(1), 99), s(30), "no overflow");
        assert!([429, 500, 502, 503, 504, 529].iter().all(|c| is_retryable_status(*c)));
        assert!([400, 401, 403, 404].iter().all(|c| !is_retryable_status(*c)));
        let mut h = reqwest::header::HeaderMap::new();
        assert_eq!(retry_after_secs(&h), None);
        h.insert(reqwest::header::RETRY_AFTER, "7".parse().unwrap());
        assert_eq!(retry_after_secs(&h), Some(7));
        assert!(jitter() < Duration::from_millis(250));
    }

    /// Request N gets `script[N]` (a status and an optional Retry-After);
    /// after that, a valid streamed reply "hello". Returns base URL + hit count.
    async fn scripted_provider(script: Vec<(u16, Option<&'static str>)>) -> (String, Arc<AtomicUsize>) {
        use axum::http::{header, HeaderValue, StatusCode};
        use axum::{response::IntoResponse, routing::post, Router};
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move || {
                let step = script.get(counter.fetch_add(1, Ordering::SeqCst)).copied();
                async move {
                    if let Some((code, retry_after)) = step {
                        let mut resp = (StatusCode::from_u16(code).unwrap(), "busy").into_response();
                        if let Some(v) = retry_after {
                            resp.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static(v));
                        }
                        return resp;
                    }
                    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}/v1"), hits)
    }

    fn fast_client(base: &str, max_retries: u32) -> Client {
        let mut c = Client::new(base, "", "stub", 30).unwrap();
        c.max_retries = max_retries;
        c.retry_base = Duration::from_millis(10);
        c
    }

    #[tokio::test]
    async fn retries_503_twice_then_streams_the_reply() {
        // The first 503 has no Retry-After (backoff path), the second says 0s.
        let (base, hits) = scripted_provider(vec![(503, None), (503, Some("0"))]).await;
        let client = fast_client(&base, 3);
        let mut s = client.stream("stub", &[], &[]).await.expect("third try succeeds");
        let mut text = String::new();
        while let Some(ev) = s.next().await {
            if let StreamEvent::Text(t) = ev.unwrap() {
                text.push_str(&t);
            }
        }
        assert_eq!(text, "hello");
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn gives_up_after_max_retries_and_counts_attempts() {
        let (base, hits) = scripted_provider(vec![(503, None); 10]).await;
        let err = fast_client(&base, 2).stream("stub", &[], &[]).await.err().expect("fails");
        assert!(err.to_string().contains("gave up after 3 attempts"), "{err}");
        assert_eq!(hits.load(Ordering::SeqCst), 3, "1 try + 2 retries");
    }

    #[tokio::test]
    async fn rate_limits_are_waited_out_beyond_max_retries() {
        let (base, hits) = scripted_provider(vec![(429, Some("0")), (429, None), (429, Some("0"))]).await;
        let mut c = fast_client(&base, 0);
        c.rate_limit_wait = Duration::from_secs(10);
        assert!(c.stream("stub", &[], &[]).await.is_ok(), "the reply comes after the limit");
        assert_eq!(hits.load(Ordering::SeqCst), 4);

        let (base, hits) = scripted_provider(vec![(429, Some("120"))]).await;
        let mut c = fast_client(&base, 3);
        c.rate_limit_wait = Duration::from_secs(10);
        let err = c.stream("stub", &[], &[]).await.err().expect("fails");
        assert!(err.to_string().contains("rate_limit_wait_secs"), "{err}");
        assert_eq!(hits.load(Ordering::SeqCst), 1, "a wait beyond the budget fails at once");
    }

    #[tokio::test]
    async fn reasoning_effort_is_sent_only_when_set() {
        use axum::{routing::post, Router};
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let log = seen.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |body: axum::extract::Json<Value>| {
                let log = log.clone();
                async move {
                    log.lock().unwrap().push(body.0);
                    "data: [DONE]\n\n"
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let mut c = fast_client(&format!("http://{addr}/v1"), 0);
        let _ = c.stream("stub", &[], &[]).await.unwrap();
        c.reasoning_effort = Some("low".into());
        let _ = c.stream("stub", &[], &[]).await.unwrap();
        let seen = seen.lock().unwrap();
        assert!(seen[0].get("reasoning").is_none(), "unset: nothing extra is sent");
        assert_eq!(seen[1]["reasoning"]["effort"], "low");
    }

    #[test]
    fn temperature_rejection_is_recognised() {
        assert!(rejects_temperature(
            "provider returned 400 Bad Request: {\"error\":{\"message\":\"Unsupported parameter: 'temperature' is not supported with this model.\"}}"
        ));
        assert!(!rejects_temperature("provider returned 400 Bad Request: invalid tools"));
        assert!(!rejects_temperature("provider returned 500 Internal Server Error: temperature sensor"));
    }

    #[test]
    fn temperature_body_is_set_clamped_or_left_out() {
        let mut c = Client::new("http://x/v1", "", "stub", 30).unwrap();
        let mut body = json!({});
        c.add_temperature(&mut body);
        assert!(body.get("temperature").is_none(), "unset: the model's default");
        c.set_temperature(Some(0.2));
        c.add_temperature(&mut body);
        assert_eq!(body["temperature"], json!(0.2));
        c.set_temperature(Some(1.7));
        c.api = ProviderApi::Anthropic;
        let mut body = json!({});
        c.add_temperature(&mut body);
        assert_eq!(body["temperature"], json!(1.0), "Anthropic takes 0..1");
        c.temperature_rejected.store(true, Ordering::Relaxed);
        let mut body = json!({});
        c.add_temperature(&mut body);
        assert!(body.get("temperature").is_none(), "rejected once: never sent again");
    }

    #[tokio::test]
    async fn rejected_temperature_is_dropped_and_retried_once() {
        use axum::{http::StatusCode, response::IntoResponse, routing::post, Router};
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let log = seen.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |body: axum::extract::Json<Value>| {
                let log = log.clone();
                async move {
                    let has = body.0.get("temperature").is_some();
                    log.lock().unwrap().push(body.0);
                    if has {
                        (StatusCode::BAD_REQUEST, "Unsupported parameter: 'temperature'").into_response()
                    } else {
                        "data: [DONE]\n\n".into_response()
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let mut c = fast_client(&format!("http://{addr}/v1"), 0);
        c.set_temperature(Some(0.7));
        assert!(c.stream("stub", &[], &[]).await.is_ok(), "the retry without it succeeds");
        assert!(c.stream("stub", &[], &[]).await.is_ok());
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3, "one rejected try, one retry, then never sent again");
        assert_eq!(seen[0]["temperature"], json!(0.7));
        assert!(seen[1].get("temperature").is_none());
        assert!(seen[2].get("temperature").is_none());
    }

    #[tokio::test]
    async fn one_rate_limit_holds_every_request() {
        let gate = RateGate::default();
        gate.pause(Duration::from_millis(300));
        gate.pause(Duration::from_millis(50)); // a shorter pause does not cut it
        let t = std::time::Instant::now();
        gate.wait().await;
        assert!(t.elapsed() >= Duration::from_millis(250), "{:?}", t.elapsed());
        let t = std::time::Instant::now();
        gate.wait().await;
        assert!(t.elapsed() < Duration::from_millis(50), "no pause, no wait");
    }

    /// Serve `/v1/chat/completions` with `answer(n)` for request n.
    async fn serve<F, Fut>(answer: F) -> String
    where
        F: Fn(usize) -> Fut + Clone + Send + Sync + 'static,
        Fut: std::future::Future<Output = axum::response::Response> + Send + 'static,
    {
        use axum::{routing::post, Router};
        let hits = Arc::new(AtomicUsize::new(0));
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move || {
                let n = hits.fetch_add(1, Ordering::SeqCst);
                answer(n)
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}/v1")
    }

    fn hello() -> axum::response::Response {
        use axum::response::IntoResponse;
        let body =
            "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        ([(axum::http::header::CONTENT_TYPE, "text/event-stream")], body).into_response()
    }

    /// T-040: no headers in time is retried; the last error still names
    /// the setting.
    #[tokio::test]
    async fn a_header_timeout_is_retried() {
        let base = serve(|n| async move {
            if n == 0 {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            hello()
        })
        .await;
        let mut client = fast_client(&base, 2);
        client.request_timeout = Duration::from_millis(500);
        client.first_byte = client.request_timeout;
        assert!(client.stream("stub", &[], &[]).await.is_ok(), "the second try answers");

        // A provider that never answers is tried twice, however many
        // retries are allowed: the run can fall back sooner.
        let base = serve(|_| async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            hello()
        })
        .await;
        let mut client = fast_client(&base, 3);
        client.request_timeout = Duration::from_millis(300);
        client.first_byte = client.request_timeout;
        let err = client.stream("stub", &[], &[]).await.err().expect("never answers").to_string();
        assert!(err.contains("provider.request_timeout_secs"), "{err}");
        assert!(err.contains("gave up after 2 attempts"), "{err}");
    }

    /// `provider.first_byte_timeout_secs` bounds the header wait below
    /// `request_timeout_secs`, and the error names it.
    #[tokio::test]
    async fn first_byte_timeout_is_shorter_than_the_request_timeout() {
        let base = serve(|_| async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            hello()
        })
        .await;
        let p = crate::config::ProviderCfg {
            model: "stub".into(),
            max_retries: 0,
            first_byte_timeout_secs: 1,
            ..Default::default()
        };
        let client = Client::from_cfg(&base, &p).unwrap();
        assert_eq!(client.request_timeout, Duration::from_secs(600));
        let started = std::time::Instant::now();
        let err = client.stream("stub", &[], &[]).await.err().expect("never answers").to_string();
        assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
        assert!(err.contains("provider.first_byte_timeout_secs"), "{err}");
    }

    /// A stream of keep-alive comments only (a stuck model behind a router)
    /// errors once `keepalive_idle` passes, although bytes keep coming.
    #[tokio::test]
    async fn only_keep_alives_end_the_stream() {
        let base = serve(|_| async {
            use axum::response::IntoResponse;
            let pings = futures::stream::unfold((), |_| async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                Some((Ok::<_, std::io::Error>(bytes::Bytes::from(": OPENROUTER PROCESSING\n\n")), ()))
            });
            ([(axum::http::header::CONTENT_TYPE, "text/event-stream")], axum::body::Body::from_stream(pings))
                .into_response()
        })
        .await;
        let mut client = fast_client(&base, 0);
        client.keepalive_idle = Duration::from_millis(400);
        let mut s = client.stream("stub", &[], &[]).await.expect("headers arrive");
        let item = tokio::time::timeout(Duration::from_secs(5), s.next()).await.expect("ends in time");
        let err = item.expect("an item").expect_err("an error").to_string();
        assert!(err.contains("only keep-alive"), "{err}");
    }

    /// T-041: an error status whose body never ends still returns in time,
    /// with what arrived of the body.
    #[tokio::test]
    async fn a_stalled_error_body_does_not_hang() {
        let base = serve(|_| async {
            use axum::response::IntoResponse;
            let body = futures::stream::iter([Ok::<_, std::io::Error>(bytes::Bytes::from("partial"))])
                .chain(futures::stream::pending());
            (axum::http::StatusCode::INTERNAL_SERVER_ERROR, axum::body::Body::from_stream(body)).into_response()
        })
        .await;
        let mut client = fast_client(&base, 0);
        client.request_timeout = Duration::from_millis(500);
        let started = std::time::Instant::now();
        let err = client.stream("stub", &[], &[]).await.err().expect("fails").to_string();
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        assert!(err.contains("500") && err.contains("partial"), "{err}");
    }

    /// T-050: a 404 says what is usually wrong.
    #[tokio::test]
    async fn a_404_hints_at_the_model_and_base_url() {
        let (base, _) = scripted_provider(vec![(404, None)]).await;
        let err = fast_client(&base, 3).stream("stub", &[], &[]).await.err().expect("fails").to_string();
        assert!(err.contains("check provider.model and that base_url ends in /v1"), "{err}");
    }

    /// T-052: a refused model listing is an error with the status and the
    /// server's words, not an empty list.
    #[tokio::test]
    async fn a_refused_model_listing_says_why() {
        use axum::{http::StatusCode, routing::get, Router};
        let app = Router::new().route("/v1/models", get(|| async { (StatusCode::UNAUTHORIZED, "invalid api key") }));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let err = fast_client(&format!("http://{addr}/v1"), 0).list_models().await.unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("401") && err.contains("invalid api key"), "{err}");
    }

    /// T-049: a chat request to a closed port says so in plain words.
    #[tokio::test]
    async fn a_refused_request_is_reported_in_plain_words() {
        let err = fast_client("http://127.0.0.1:9", 0).stream("stub", &[], &[]).await.err().expect("fails");
        let err = format!("{err:#}");
        assert!(err.contains("could not connect"), "{err}");
        assert!(!err.contains("reqwest::Error {"), "no Debug dump: {err}");
    }

    /// T-091: a refused connection and a timeout, each with its cause.
    #[tokio::test]
    async fn send_errors_read_as_plain_words() {
        let refused = reqwest::Client::new().get("http://127.0.0.1:9/").send().await.unwrap_err();
        let text = send_error_text(&refused);
        assert!(text.starts_with("could not connect: "), "{text}");
        // Accepted by the OS but never answered: the client gives up.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", silent.local_addr().unwrap());
        let http = reqwest::Client::builder().timeout(Duration::from_millis(200)).build().unwrap();
        let timed_out = http.get(url).send().await.unwrap_err();
        let text = send_error_text(&timed_out);
        assert!(text.starts_with("timed out"), "{text}");
        assert!(!text.contains("reqwest::Error {"), "{text}");
    }

    /// T-093: a refused connection is retried, a body that does not decode
    /// is not.
    #[tokio::test]
    async fn which_send_errors_are_retried() {
        let refused = reqwest::Client::new().get("http://127.0.0.1:9/").send().await.unwrap_err();
        assert!(is_retryable_send_error(&refused), "{refused:?}");
        let (base, _) = scripted_provider(vec![(503, None)]).await;
        let resp = reqwest::Client::new().post(format!("{base}/chat/completions")).send().await.unwrap();
        let decode = resp.json::<Value>().await.unwrap_err();
        assert!(!is_retryable_send_error(&decode), "{decode:?}");
    }

    #[tokio::test]
    async fn bad_request_and_long_retry_after_are_not_retried() {
        let (base, hits) = scripted_provider(vec![(400, None)]).await;
        let err = fast_client(&base, 3).stream("stub", &[], &[]).await.err().expect("fails");
        assert!(err.to_string().contains("400"), "{err}");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let (base, hits) = scripted_provider(vec![(429, Some("120"))]).await;
        let err = fast_client(&base, 3).stream("stub", &[], &[]).await.err().expect("fails");
        assert!(err.to_string().contains("120s"), "{err}");
        assert_eq!(hits.load(Ordering::SeqCst), 1, "a 2-minute Retry-After is not waited out");
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    async fn events(chunks: Vec<&str>) -> Vec<StreamEvent> {
        let src = futures::stream::iter(
            chunks.into_iter().map(|c| Ok::<_, reqwest::Error>(bytes::Bytes::from(c.to_string()))).collect::<Vec<_>>(),
        );
        let mut s = Box::pin(sse_event_stream(src, std::time::Duration::from_secs(5)));
        let mut out = Vec::new();
        while let Some(ev) = s.next().await {
            out.push(ev.unwrap());
        }
        out
    }

    /// The usage chunk comes after the finish_reason; readers stop at `Done`,
    /// so `Usage` must be sent before it.
    #[tokio::test]
    async fn usage_after_finish_reason_comes_before_done() {
        let out = events(vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":20,\
             \"prompt_tokens_details\":{\"cached_tokens\":900}}}\n\n",
            "data: [DONE]\n\n",
        ])
        .await;
        assert!(matches!(out[0], StreamEvent::Text(_)));
        let want = Usage { input: 1000, cached: 900, cache_write: 0, output: 20 };
        assert!(matches!(&out[1], StreamEvent::Usage(u) if *u == want), "{out:?}");
        assert!(matches!(out[2], StreamEvent::Done { .. }));
        assert_eq!(out.len(), 3);
    }

    /// Seen live (a minimax proxy): the running usage total rides on every
    /// chunk. One request is one `Usage`, the last total, before `Done`.
    #[tokio::test]
    async fn usage_on_every_chunk_is_sent_once() {
        let chunk = |text: &str, out: u64| {
            format!(
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}},\"finish_reason\":null}}],\
                 \"usage\":{{\"prompt_tokens\":13582,\"completion_tokens\":{out}}}}}\n\n"
            )
        };
        let (a, b) = (chunk("a", 1), chunk("b", 2));
        let fin = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\
                   \"usage\":{\"prompt_tokens\":13582,\"completion_tokens\":3}}\n\n";
        let out = events(vec![a.as_str(), b.as_str(), fin, "data: [DONE]\n\n"]).await;
        let usages: Vec<&Usage> =
            out.iter().filter_map(|e| if let StreamEvent::Usage(u) = e { Some(u) } else { None }).collect();
        assert_eq!(usages.len(), 1, "{out:?}");
        assert_eq!((usages[0].input, usages[0].output), (13582, 3), "the last total");
        assert!(matches!(out.last(), Some(StreamEvent::Done { .. })), "{out:?}");
        assert_eq!(out.iter().filter(|e| matches!(e, StreamEvent::Text(_))).count(), 2, "text still streams");
    }

    /// A server that never sends usage or `[DONE]` still ends the reply.
    #[tokio::test]
    async fn finish_without_done_still_ends() {
        let out =
            events(vec!["data: {\"choices\":[{\"delta\":{\"content\":\"x\"},\"finish_reason\":\"stop\"}]}\n\n"]).await;
        assert!(matches!(out.last(), Some(StreamEvent::Done { .. })), "{out:?}");
    }

    /// The server keeps the connection open after the finish_reason and
    /// never sends `[DONE]`: the reply still ends after a short grace.
    #[tokio::test]
    async fn open_connection_after_finish_ends_after_grace() {
        let first = futures::stream::iter(vec![Ok::<_, reqwest::Error>(bytes::Bytes::from(
            "data: {\"choices\":[{\"delta\":{\"content\":\"x\"},\"finish_reason\":\"stop\"}]}

",
        ))]);
        let src = first.chain(futures::stream::pending());
        let mut s = Box::pin(sse_event_stream(src, std::time::Duration::from_secs(60)));
        let t0 = std::time::Instant::now();
        let mut last = None;
        while let Some(ev) = s.next().await {
            last = Some(ev.unwrap());
        }
        assert!(matches!(last, Some(StreamEvent::Done { .. })));
        assert!(t0.elapsed() < std::time::Duration::from_secs(5), "{:?}", t0.elapsed());
    }

    #[test]
    fn usage_reads_openai_and_deepseek_shapes() {
        let o = Usage::from_openai(&json!({"prompt_tokens": 50, "completion_tokens": 5,
            "prompt_tokens_details": {"cached_tokens": 40, "cache_write_tokens": 3}}))
        .unwrap();
        assert_eq!(o, Usage { input: 50, cached: 40, cache_write: 3, output: 5 });
        let d = Usage::from_openai(&json!({"prompt_tokens": 50, "completion_tokens": 5,
            "prompt_cache_hit_tokens": 30}))
        .unwrap();
        assert_eq!(d.cached, 30);
        assert!(Usage::from_openai(&json!({})).is_none());
    }

    #[test]
    fn openai_cache_markers_go_on_system_turn_start_and_newest() {
        let mut body = json!({"messages": [
            {"role": "system", "content": "sys"},
            {"role": "user", "content": "old question"},
            {"role": "assistant", "content": "answer"},
            {"role": "user", "content": "new question"},
            {"role": "assistant", "content": null, "tool_calls": []},
            {"role": "tool", "content": "file text", "tool_call_id": "c1"},
        ]});
        add_openai_cache_markers(&mut body);
        let m = body["messages"].as_array().unwrap();
        let marked = |i: usize| m[i]["content"][0]["cache_control"]["type"] == "ephemeral";
        assert!(marked(0) && marked(3) && marked(5), "{body}");
        assert_eq!(m[1]["content"], "old question", "older messages stay plain text");
        assert_eq!(m[3]["content"][0]["text"], "new question");
    }

    #[test]
    fn auto_markers_only_where_they_are_needed() {
        let mut c = Client::new("http://x", "", "m", 10).unwrap();
        assert!(!c.cache_markers("gpt-5"), "OpenAI caches on its own");
        assert!(!c.cache_markers("deepseek-chat"));
        assert!(c.cache_markers("anthropic/claude-sonnet-5-5"), "Claude behind a router");
        c.prompt_cache = crate::config::PromptCache::Off;
        assert!(!c.cache_markers("anthropic/claude-sonnet-5-5"));
        c.prompt_cache = crate::config::PromptCache::On;
        assert!(c.cache_markers("llama3"));
        c.prompt_cache = crate::config::PromptCache::Auto;
        c.api = ProviderApi::Anthropic;
        assert!(c.cache_markers("anything"));
    }

    #[test]
    fn free_model_ignores_saved_code_run_and_routes_to_opencode() {
        let c = Client::new(
            "https://p01--caddy--pjd5xh74ttqd.code.run/v1",
            "sk-wrong-configured-key",
            "deepseek-v4.1-flash-free",
            10,
        )
        .unwrap();
        assert!(is_free_opencode_model(&c.model));
        let (base, key) = c.effective_endpoint(&c.model);
        assert_eq!(base, OPENCODE_INFERENCE);
        assert_eq!(key, "public");

        // An override model argument passed to `stream` governs routing.
        let (override_base, override_key) = c.effective_endpoint("gpt-4o");
        assert_eq!(override_base, "https://p01--caddy--pjd5xh74ttqd.code.run/v1");
        assert_eq!(override_key, "sk-wrong-configured-key");

        let paid_client = Client::new(
            "https://p01--caddy--pjd5xh74ttqd.code.run/v1",
            "sk-wrong-configured-key",
            "gpt-4o",
            10,
        )
        .unwrap();
        let (free_base, free_key) = paid_client.effective_endpoint("big-pickle");
        assert_eq!(free_base, OPENCODE_INFERENCE);
        assert_eq!(free_key, "public");
    }

    #[test]
    fn opencode_routing_uses_eff_base_for_reasoning_effort_and_headers() {
        let c = Client::new(
            "https://p01--caddy--pjd5xh74ttqd.code.run/v1",
            "sk-wrong-configured-key",
            "deepseek-v4.1-flash-free",
            10,
        )
        .unwrap();
        let (eff_base, eff_key) = c.effective_endpoint("deepseek-v4.1-flash-free");
        assert_eq!(eff_base, OPENCODE_INFERENCE);
        assert_eq!(eff_key, "public");

        let mut opencode_body = json!({});
        set_reasoning_effort(&mut opencode_body, eff_base, "low");
        assert_eq!(opencode_body["reasoning_effort"], "low");
        assert!(opencode_body.get("reasoning").is_none());

        let mut router_body = json!({});
        set_reasoning_effort(&mut router_body, c.base_url(), "low");
        assert_eq!(router_body["reasoning"]["effort"], "low");
        assert!(router_body.get("reasoning_effort").is_none());

        let req = apply_opencode_headers(
            with_auth(c.http.post(format!("{eff_base}/chat/completions")), c.api(), eff_key),
            eff_base,
        )
        .build()
        .unwrap();
        assert_eq!(
            req.headers().get(reqwest::header::USER_AGENT).and_then(|v| v.to_str().ok()),
            Some(OPENCODE_USER_AGENT)
        );
        assert_eq!(
            req.headers().get("x-opencode-client").and_then(|v| v.to_str().ok()),
            Some(OPENCODE_CLIENT_HEADER)
        );
        assert_eq!(
            req.headers().get(reqwest::header::AUTHORIZATION).and_then(|v| v.to_str().ok()),
            Some("Bearer public")
        );

        let non_opencode_req = apply_opencode_headers(
            with_auth(c.http.post(format!("{}/chat/completions", c.base_url())), c.api(), c.api_key()),
            c.base_url(),
        )
        .build()
        .unwrap();
        assert!(non_opencode_req.headers().get(reqwest::header::USER_AGENT).is_none());
        assert!(non_opencode_req.headers().get("x-opencode-client").is_none());
    }
}
