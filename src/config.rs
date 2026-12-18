use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Root configuration, loaded from TOML. Where values come from, strongest
/// first:
/// 1. env `OPENCODE_RUST_API_KEY`, `OPENCODE_RUST_BASE_URL`, `OPENCODE_RUST_MODEL`
///    (each only when not empty);
/// 2. the config file: `$OPENCODE_RUST_CONFIG` when set (it must exist),
///    otherwise `~/.config/opencode-rust/config.toml` (skipped when missing);
/// 3. built-in defaults.
///
/// Unknown keys in the file are reported on stderr and ignored.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct Config {
    pub provider: ProviderCfg,
    pub permissions: PermissionsCfg,
    pub server: ServerCfg,
    pub agent: AgentCfg,
    pub mcp: McpCfg,
    pub browser: BrowserCfg,
    pub decision: DecisionCfg,
    pub focuscode: crate::focuscode::FocusCfg,
}

/// The decision model: one cheap call to an OpenRouter decision model
/// (`POST {base_url}/decisions`) before every user message. It answers
/// typed questions with probabilities instead of text: what kind of message
/// it is, whether it needs a plan first, and which skill fits. The main
/// model then does the work. Any failure falls back to the word rule.
///
/// ```toml
/// [decision]
/// enabled = true
/// model = "perplexity/pplx-decider-flash-v1.3:free"
/// fallback_models = ["~perplexity/pplx-decider-flash-latest", "~typesafe/jev-latest"]
/// api_key = "sk-or-..."        # or $OPENROUTER_API_KEY
/// while_typing = true          # ghost run: decide before Enter (desktop app)
/// ```
// Debug by hand, like `ProviderCfg`: the key must not be printed.
#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct DecisionCfg {
    /// On when a key is found (`api_key`, `$OPENROUTER_API_KEY`, or the
    /// provider's key when the provider is OpenRouter). Off = the word rule.
    pub enabled: bool,
    /// Decision model to ask first. The default is the cheapest one
    /// OpenRouter listed on 2026-11-14 (free while Perplexity's offer runs).
    pub model: String,
    /// Tried in order when the model before fails (gone, rate limited).
    pub fallback_models: Vec<String>,
    /// Decisions API base. The request goes to `{base_url}/decisions`.
    pub base_url: String,
    /// OpenRouter key. Empty = `$OPENROUTER_API_KEY`, then the provider's
    /// key when `provider.base_url` is OpenRouter.
    pub api_key: String,
    /// Longest wait for one decision call, in milliseconds. The run never
    /// waits longer than this per model tried.
    pub timeout_ms: u64,
    /// Ghost run: decide while the user is still typing (desktop app), show
    /// the guess under the message box, and reuse it when the same text is
    /// sent, so the run starts without waiting for the decision.
    pub while_typing: bool,
    /// How long typing must pause before the ghost run asks, in ms.
    pub typing_pause_ms: u64,
    /// Habi Code's own decision service (Articul8 Bivia behind it), used when
    /// the provider is the Habi Code gateway and no OpenRouter key is set.
    /// The customer's Habi Code key is sent; the Bivia key stays on the
    /// server. Empty = off.
    pub habi_url: String,
}

/// Habi Code gateway addresses (the provider's `base_url` origin). A
/// provider on one of these gets the Habi decision service. Add more with
/// `$HABI_GATEWAY` (one origin).
pub const HABI_GATEWAYS: &[&str] = &["https://p01--caddy--pjd5xh74ttqd.code.run"];

/// A provider-style model id (`deepseek-ai/DeepSeek-V4-Flash-0731`) as the
/// Habi Code name (`deepseek-v4-flash`): the last path part, lower case,
/// without a date suffix. `None` when `model` is already a plain name.
pub fn habi_model_name(model: &str) -> Option<String> {
    let m = model.trim();
    if !m.contains('/') {
        return None;
    }
    let last = m.rsplit('/').next().unwrap_or(m).to_ascii_lowercase();
    let trimmed = match last.rsplit_once('-') {
        Some((head, tail)) if (tail.len() == 4 || tail.len() == 8) && tail.chars().all(|c| c.is_ascii_digit()) => {
            head.to_string()
        }
        _ => last,
    };
    (!trimmed.is_empty()).then_some(trimmed)
}

/// True when `base_url` is a Habi Code gateway.
pub fn is_habi_gateway(base_url: &str) -> bool {
    let origin = key_origin(base_url);
    if origin.is_empty() {
        return false;
    }
    HABI_GATEWAYS.iter().any(|g| key_origin(g) == origin)
        || env_set("HABI_GATEWAY").is_some_and(|g| key_origin(&g) == origin)
}

impl Default for DecisionCfg {
    fn default() -> Self {
        Self {
            enabled: true,
            model: "perplexity/pplx-decider-flash-v1.3:free".into(),
            fallback_models: vec!["~perplexity/pplx-decider-flash-latest".into(), "~typesafe/jev-latest".into()],
            base_url: "https://openrouter.ai/api/alpha".into(),
            api_key: String::new(),
            timeout_ms: 6000,
            while_typing: true,
            typing_pause_ms: 700,
            habi_url: "https://habicode.vercel.app/api".into(),
        }
    }
}

impl std::fmt::Debug for DecisionCfg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecisionCfg")
            .field("enabled", &self.enabled)
            .field("model", &self.model)
            .field("fallback_models", &self.fallback_models)
            .field("base_url", &self.base_url)
            .field("api_key", &if self.api_key.is_empty() { "" } else { "<redacted>" })
            .field("timeout_ms", &self.timeout_ms)
            .field("while_typing", &self.while_typing)
            .field("typing_pause_ms", &self.typing_pause_ms)
            .field("habi_url", &self.habi_url)
            .finish()
    }
}

impl DecisionCfg {
    /// The key for the decisions call, or `None` (then the call is skipped).
    /// See [`DecisionCfg::route`].
    pub fn key(&self, provider: &ProviderCfg) -> Option<String> {
        self.route(provider).map(|(_, k)| k)
    }

    /// Where the decision call goes and with which key, or `None` (then the
    /// word rule is used). In order:
    /// 1. `[decision] api_key`: to `base_url` (OpenRouter unless changed);
    /// 2. `$OPENROUTER_API_KEY`: only when `base_url` is OpenRouter's;
    /// 3. the provider's key when the provider is OpenRouter itself;
    /// 4. the provider's key when the provider is a Habi Code gateway: to
    ///    the Habi decision service (`habi_url`, model "bivia").
    ///
    /// A key is never sent to a host it was not made for.
    pub fn route(&self, provider: &ProviderCfg) -> Option<(DecisionCfg, String)> {
        let openrouter = key_origin("https://openrouter.ai/api/v1");
        let own = self.api_key.trim();
        if !own.is_empty() {
            return Some((self.clone(), own.to_string()));
        }
        if key_origin(&self.base_url) == openrouter {
            if let Some(k) = env_set("OPENROUTER_API_KEY") {
                return Some((self.clone(), k));
            }
        }
        let pkey = provider.api_key.trim();
        if pkey.is_empty() {
            return None;
        }
        if key_origin(&provider.base_url) == openrouter && key_origin(&self.base_url) == openrouter {
            return Some((self.clone(), pkey.to_string()));
        }
        if is_habi_gateway(&provider.base_url) && !self.habi_url.trim().is_empty() {
            let habi = DecisionCfg {
                base_url: self.habi_url.trim().trim_end_matches('/').to_string(),
                model: "bivia".into(),
                fallback_models: Vec::new(),
                ..self.clone()
            };
            return Some((habi, pkey.to_string()));
        }
        None
    }
}

/// One `[[provider.fallback]]` entry: another provider the run switches to
/// when the main one keeps failing. Everything else (timeouts, retries,
/// reasoning effort, temperature) is taken from `[provider]`.
// Debug by hand: never print the key.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct FallbackProvider {
    pub base_url: String,
    pub model: String,
    /// Empty = `$OPENROUTER_API_KEY` or the `[decision]` key, and only when
    /// `base_url` is OpenRouter's.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_key: String,
}

impl std::fmt::Debug for FallbackProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let key = if self.api_key.is_empty() { "" } else { "<redacted>" };
        f.debug_struct("FallbackProvider")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &key)
            .finish()
    }
}

impl FallbackProvider {
    /// The key to send to this fallback: its own, else for OpenRouter the
    /// decision model's OpenRouter key, else none (a local server such as
    /// Ollama). `None` = OpenRouter with no key found: skip it.
    pub fn key(&self, decision: &DecisionCfg) -> Option<String> {
        let own = self.api_key.trim();
        if !own.is_empty() {
            return Some(own.to_string());
        }
        let on_openrouter = key_origin(&self.base_url) == key_origin("https://openrouter.ai/api/v1");
        if !on_openrouter {
            return Some(String::new());
        }
        // An empty provider: `DecisionCfg::key` then never hands over the
        // main provider's key.
        decision.key(&ProviderCfg::default())
    }
}

/// Goal A: the embedded preview panel.
///
/// ```toml
/// [browser]
/// enabled = true
/// home_url = "http://localhost:5173"
/// allow_remote = true          # false = dev-server-only surface
/// profile_dir = "C:/profiles/agent"   # reserved for C2
/// ```
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct BrowserCfg {
    /// Master switch for the native child webview. Off = chrome only.
    pub enabled: bool,
    /// Page offered when the panel opens with nothing loaded.
    pub home_url: String,
    /// Whether non-loopback URLs may load. `false` makes the panel a
    /// dev-server-only surface (the safest configuration).
    pub allow_remote: bool,
    /// Reserved for Goal C2: a dedicated WebView2 user-data directory.
    pub profile_dir: Option<String>,
}

impl Default for BrowserCfg {
    fn default() -> Self {
        Self { enabled: true, home_url: String::new(), allow_remote: true, profile_dir: None }
    }
}

/// M2: MCP servers to launch over stdio at boot.
///
/// ```toml
/// [[mcp.servers]]
/// name = "files"
/// command = "node"
/// args = ["/path/to/server.js"]
/// ```
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct McpCfg {
    pub servers: Vec<McpServerCfg>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
#[derive(Default)]
pub struct McpServerCfg {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// F-03: Streamable HTTP endpoint, e.g. "https://example.com/mcp".
    /// When set, `command` and `args` are ignored and nothing is spawned.
    pub url: Option<String>,
    /// F-03: extra HTTP headers for `url`, e.g. an Authorization token.
    pub headers: HashMap<String, String>,
}

/// Which wire protocol the provider speaks (`provider.api`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderApi {
    /// OpenAI-compatible `POST {base_url}/chat/completions`. The default.
    #[default]
    OpenAi,
    /// Anthropic Messages API: `POST {base_url}/messages`.
    Anthropic,
}

// Debug by hand: the derived one printed `api_key` in plain text.
#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct ProviderCfg {
    /// OpenAI-compatible base, e.g. "https://xyz.trycloudflare.com/v1" or "http://127.0.0.1:11434/v1"
    pub base_url: String,
    /// Can also come from $OPENCODE_RUST_API_KEY (never stored in the file if set there).
    pub api_key: String,
    pub model: String,
    /// "openai" (default) or "anthropic".
    pub api: ProviderApi,
    /// Longest reply in tokens. Anthropic requires it. OpenAI-style servers
    /// get it as `max_tokens`, bounded to the room the context window has
    /// left (when its size is known), so a small window cannot cut replies
    /// off mid-text.
    pub max_tokens: u32,
    /// Optional cheaper model for hidden tasks (compaction, planning).
    pub small_model: Option<String>,
    /// Models of the same provider to switch to, in order, when a request
    /// to `model` still fails after its retries (down, overloaded, rate
    /// limited, gone). A rejected key is not retried with another model.
    /// The switch lasts for the rest of that run and is said in the chat.
    pub fallback_models: Vec<String>,
    /// Other providers to switch to, in order, once `model` and every
    /// `fallback_models` entry failed (`[[provider.fallback]]`). The main
    /// key is never sent to them: each has its own key, or (for
    /// OpenRouter) the `[decision]` key / `$OPENROUTER_API_KEY`.
    pub fallback: Vec<FallbackProvider>,
    pub request_timeout_secs: u64,
    /// Longest wait in seconds for a reply to start (its response headers).
    /// A provider silent this long has hung; it is asked once more, then
    /// the run moves to a fallback. 0 = only `request_timeout_secs`.
    pub first_byte_timeout_secs: u64,
    /// Extra tries for a failed provider request (connection error,
    /// HTTP 429/500/502/503/504/529). 0 = no retries.
    pub max_retries: u32,
    /// How long to keep waiting out a rate limit (HTTP 429) before a
    /// request fails, in seconds. Every agent of the app waits together, so
    /// parallel agents do not keep hitting the limit. 0 = treat 429 like
    /// any other retryable error (`max_retries`).
    pub rate_limit_wait_secs: u64,
    /// How hard a reasoning model thinks before it answers: "low",
    /// "medium" or "high" (OpenAI-style servers; OpenRouter passes it on).
    /// Thinking is billed as output. Unset = the model's default.
    pub reasoning_effort: Option<String>,
    /// Sampling temperature, 0.0 (focused, repeatable) to 2.0 (varied).
    /// Unset = the model's default: nothing is sent. Anthropic accepts
    /// 0..1, so the value is clamped there. A model that rejects it (many
    /// reasoning models do) gets the request again without it, and the
    /// client stops sending it.
    pub temperature: Option<f32>,
    /// Send the images attached to a message to the model: "auto" (when
    /// the model name says it can see, e.g. -vl, gpt-4o, claude, gemini),
    /// "on" or "off".
    pub images: String,
    /// Prompt caching markers: "auto" (default), "on" or "off". Most
    /// providers (OpenAI, DeepSeek, Gemini, Ollama, llama.cpp) reuse a
    /// repeated prompt start on their own; Anthropic models need markers
    /// that say where to cache. "auto" sends them for `api = "anthropic"`
    /// and for Claude models behind an OpenAI-style router (OpenRouter).
    pub prompt_cache: PromptCache,
    /// Ask OpenAI-style servers for token counts at the end of each reply
    /// (`stream_options.include_usage`), so `/usage` can show cache hits.
    /// Turn off for a server that rejects the field.
    pub stream_usage: bool,
    /// The origin (`scheme://host:port`) `api_key` is bound to: the address
    /// it was saved for. `None` = from `OPENCODE_RUST_API_KEY`, sent to any
    /// host. Set by `Config::load`, never read from or written to the file.
    #[serde(skip)]
    pub api_key_origin: Option<String>,
    /// A key was found but not sent, because it belongs to this other
    /// origin than `base_url`'s. Lets a 401 say why no key went along.
    #[serde(skip)]
    pub key_withheld_for: Option<String>,
}

impl std::fmt::Debug for ProviderCfg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let key = if self.api_key.is_empty() { "" } else { "<redacted>" };
        f.debug_struct("ProviderCfg")
            .field("base_url", &self.base_url)
            .field("api_key", &key)
            .field("model", &self.model)
            .field("api", &self.api)
            .field("max_tokens", &self.max_tokens)
            .field("small_model", &self.small_model)
            .field("fallback_models", &self.fallback_models)
            .field("fallback", &self.fallback)
            .field("request_timeout_secs", &self.request_timeout_secs)
            .field("first_byte_timeout_secs", &self.first_byte_timeout_secs)
            .field("max_retries", &self.max_retries)
            .field("rate_limit_wait_secs", &self.rate_limit_wait_secs)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("temperature", &self.temperature)
            .field("images", &self.images)
            .field("prompt_cache", &self.prompt_cache)
            .field("stream_usage", &self.stream_usage)
            .field("api_key_origin", &self.api_key_origin)
            .field("key_withheld_for", &self.key_withheld_for)
            .finish()
    }
}

/// The origin of a provider address (`https://api.example.com:443` style,
/// lowercased), which an API key is bound to. An address that does not
/// parse is its own origin.
pub fn key_origin(base_url: &str) -> String {
    let u = base_url.trim();
    match reqwest::Url::parse(u) {
        Ok(url) if url.has_host() => url.origin().ascii_serialization().to_ascii_lowercase(),
        _ => u.trim_end_matches('/').to_ascii_lowercase(),
    }
}

/// Which API key to send to `base_url`. `OPENCODE_RUST_API_KEY` (`env`)
/// always wins and goes to any host. Otherwise the first of `candidates`
/// (key, origin it was saved for) whose origin is `base_url`'s: a key
/// saved for one provider is never sent to another one after the address
/// changed (in Settings, the file or `OPENCODE_RUST_BASE_URL`). Returns
/// the key (maybe empty), its origin, and the origin of a key that was
/// held back.
pub fn choose_api_key(
    base_url: &str,
    env: Option<&str>,
    candidates: &[(String, String)],
) -> (String, Option<String>, Option<String>) {
    if let Some(k) = env.map(str::trim).filter(|k| !k.is_empty()) {
        return (k.to_string(), None, None);
    }
    let want = key_origin(base_url);
    let mut withheld = None;
    for (key, origin) in candidates {
        if key.trim().is_empty() {
            continue;
        }
        if *origin == want {
            return (key.trim().to_string(), Some(want), None);
        }
        withheld.get_or_insert_with(|| origin.clone());
    }
    (String::new(), None, withheld)
}

/// `provider.prompt_cache`: when to send prompt-caching markers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PromptCache {
    /// Markers for Anthropic's API and Claude models on routers.
    #[default]
    Auto,
    /// Markers on every request (for a router or proxy that supports them).
    On,
    /// No markers. Providers that cache on their own still do.
    Off,
}

impl Default for ProviderCfg {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            api_key: String::new(),
            model: String::new(),
            api: ProviderApi::OpenAi,
            max_tokens: 8192,
            small_model: None,
            fallback_models: Vec::new(),
            fallback: Vec::new(),
            request_timeout_secs: 600,
            first_byte_timeout_secs: 90,
            max_retries: 3,
            rate_limit_wait_secs: 300,
            reasoning_effort: None,
            temperature: None,
            images: "auto".into(),
            prompt_cache: PromptCache::Auto,
            stream_usage: true,
            api_key_origin: None,
            key_withheld_for: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct PermissionsCfg {
    /// Per-tool default action when no rule matches: "allow" | "ask" | "deny".
    /// Tools you do not list keep their built-in default (see
    /// `builtin_permission_defaults`); a listed tool overrides it.
    #[serde(deserialize_with = "merge_with_builtin_defaults")]
    pub defaults: HashMap<String, String>,
    /// Ordered rules; first match wins.
    /// `tool` supports `*` wildcards; `pattern` is glob-matched against the
    /// detail (command for bash, path for file tools, url for webfetch).
    pub rules: Vec<RuleCfg>,
    /// Seconds an approval may wait before being auto-denied (serve mode safety).
    pub approval_timeout_secs: u64,
}

impl Default for PermissionsCfg {
    fn default() -> Self {
        let mut defaults = HashMap::new();
        // Safe reads (including web reads): allow. Anything that mutates the
        // machine or the project: ask. A webfetch / browser_navigate URL
        // that carries data to another machine (a query string, user:pass@)
        // asks anyway (`permissions::carries_data`) unless a rule allows it.
        for t in ["read", "list", "glob", "grep", "check_page", "mcp_search", "ask_user", "todo", "webfetch"] {
            defaults.insert(t.to_string(), "allow".to_string());
        }
        for t in ["bash", "write", "edit"] {
            defaults.insert(t.to_string(), "ask".to_string());
        }
        // Goal B: reading the page and waiting are safe; clicking and typing
        // can submit forms, so they go through the approval modal (D1).
        for t in [
            "browser_navigate",
            "browser_snapshot",
            "browser_wait",
            "browser_screenshot",
            "browser_scroll",
            "browser_console",
        ] {
            defaults.insert(t.to_string(), "allow".to_string());
        }
        for t in ["browser_click", "browser_type", "browser_press", "browser_eval"] {
            defaults.insert(t.to_string(), "ask".to_string());
        }
        // Starting and managing subagents is safe by itself: each child still
        // asks before its own writes and commands.
        for t in ["spawn", "agent"] {
            defaults.insert(t.to_string(), "allow".to_string());
        }
        Self { defaults, rules: Vec::new(), approval_timeout_secs: 300 }
    }
}

/// The defaults every config starts from (the list in
/// `impl Default for PermissionsCfg`). A user's `[permissions.defaults]`
/// table is merged on top of this list; it does not replace it.
pub fn builtin_permission_defaults() -> HashMap<String, String> {
    PermissionsCfg::default().defaults
}

/// serde helper for `PermissionsCfg::defaults`: user entries on top of the
/// built-in ones.
fn merge_with_builtin_defaults<'de, D>(d: D) -> std::result::Result<HashMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let user = HashMap::<String, String>::deserialize(d)?;
    let mut merged = builtin_permission_defaults();
    merged.extend(user);
    Ok(merged)
}

impl PermissionsCfg {
    /// Every action word must be "allow", "ask" or "deny" (any letter case).
    /// The error lists every bad entry at once.
    pub fn validate(&self) -> Result<()> {
        let ok = |s: &str| matches!(s.trim().to_ascii_lowercase().as_str(), "allow" | "ask" | "deny");
        let mut bad = Vec::new();
        let mut names: Vec<&String> = self.defaults.keys().collect();
        names.sort();
        for tool in names {
            let action = &self.defaults[tool];
            if !ok(action) {
                bad.push(format!("permissions.defaults.{tool} = {action:?}"));
            }
        }
        for (i, r) in self.rules.iter().enumerate() {
            if !ok(&r.action) {
                bad.push(format!(
                    "permissions.rules[{i}].action = {:?} (tool {:?}, pattern {:?})",
                    r.action, r.tool, r.pattern
                ));
            }
        }
        if bad.is_empty() {
            Ok(())
        } else {
            anyhow::bail!("invalid permission action (use \"allow\", \"ask\" or \"deny\"): {}", bad.join("; "))
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RuleCfg {
    pub tool: String,
    pub pattern: String,
    pub action: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
#[derive(Default)]
pub struct ServerCfg {
    /// Loopback only, by design. 0 = ephemeral port (tests).
    pub port: u16,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct AgentCfg {
    pub max_steps: usize,
    pub system_prompt: Option<String>,
    /// The user's own instructions added after Habi's (Settings → System
    /// prompt, "add to Habi's"). `system_prompt` replaces Habi's base instead.
    pub extra_prompt: Option<String>,
    /// Vendor the Ponytail (lazy senior dev) discipline into every system
    /// prompt: smallest complete change, reuse over rewrite, never cut safety.
    pub ponytail: bool,
    /// Automatically run a ponytail review after runs that changed files.
    pub auto_review: bool,
    /// Company mode without `/company`: a message the decision model judges
    /// large build work (a whole app or site with several parts) runs as a
    /// company: a CEO, directors and workers. Questions, chat and smaller work
    /// go to one agent as before. Needs the decision model. Off by default
    /// (F-ceo-5): the Company button and /company start one instead.
    pub auto_company: bool,
    /// Before a run, turn the request into a spec (goal, output, done-when
    /// checks) with one plain model call, shown to the user and the worker.
    /// Off by default since 16 Nov 2026: the spec's guess of what the user
    /// wanted overrode what they asked for. Without it the worker gets the
    /// request itself plus the picked skill's guide (`skill_hint`), and there
    /// is no final check (it proves spec items).
    pub sharpen: bool,
    /// After a run with a spec, make the model prove each done-when item
    /// with tool calls and fix what fails (one fix round at most).
    pub final_check: bool,
    /// After a run that changed a web page: show the model desktop and phone
    /// screenshots of it and have it judge and fix the design by eye. Needs a
    /// model that takes images (`provider.images`).
    pub design_review: bool,
    /// F-05: give each `worker` subagent and team worker its own git
    /// worktree. Their changes come back as a patch file instead of landing
    /// in the workspace. Off by default.
    pub isolate_workers: bool,
    /// Most subagents one chat runs at the same time; more spawns wait in
    /// line for a free place.
    pub max_subagents: usize,
    /// Deep mode (`/deep`): how many attempts at one task, each in its own
    /// git worktree; the best checked one is kept. At most 5.
    pub deep_attempts: usize,
    /// Project map in the system prompt: the project's files and their main
    /// parts, most relevant first, in about this many tokens. 0 = off.
    pub repo_map_tokens: usize,
    /// Mission mode: most step runs one `/mission` makes before it pauses
    /// (`/mission resume` carries on). 0 = no limit.
    pub mission_max_steps: usize,
    /// F-08: command that checks the work after a run that changed files,
    /// for example "cargo test". Unset (the default) = no check.
    pub verify_command: Option<String>,
    /// No `verify_command` set: find the project's check (Cargo.toml →
    /// `cargo check`, package.json test script, pytest tests, go.mod).
    pub auto_verify: bool,
    /// After a run that changed a web page, open it in a headless browser
    /// at phone and desktop width and hand the problems back to the agent.
    pub check_pages: bool,
    /// F-08: how many fix rounds the agent gets when the check fails.
    pub verify_max_rounds: u32,
    /// F-08: seconds before a check that hangs is stopped.
    pub verify_timeout_secs: u64,
    /// Laziness Meter: hint the model when a write duplicates something the
    /// repo already has, and flag overbuilt writes.
    pub reuse_gate: bool,
    /// Post-edit check: right after each `write`/`edit`, check the changed
    /// file (JSON/TOML parse, Python `ast`, `node --check`, bracket balance)
    /// and put a problem in that tool result. Runs nothing of the project.
    pub edit_check: bool,
    /// F-07: the model's context window in tokens. When the next request
    /// would use about 80% of it, older messages are compacted first.
    /// 0 = off (default).
    pub context_tokens: usize,
    /// Longest wait for the model-written spec (used when the decision model
    /// is off or did not choose an output), in seconds. Past it the run goes
    /// on without a spec.
    pub spec_timeout_secs: u64,
}

impl Default for AgentCfg {
    fn default() -> Self {
        Self {
            max_steps: 40,
            system_prompt: None,
            extra_prompt: None,
            ponytail: true,
            isolate_workers: false,
            max_subagents: 8,
            deep_attempts: 3,
            repo_map_tokens: 1000,
            mission_max_steps: 50,
            verify_command: None,
            auto_verify: true,
            check_pages: true,
            verify_max_rounds: 2,
            verify_timeout_secs: 600,
            auto_review: true,
            // New (F-ceo-5): off by default; a company starts from the Company
            // button or /company, with the owner intake first. A guess from the
            // decision model must not start a dozen agents nobody asked for.
            auto_company: false,
            sharpen: false,
            final_check: true,
            design_review: true,
            reuse_gate: true,
            edit_check: true,
            context_tokens: 0,
            spec_timeout_secs: 90,
        }
    }
}

impl Config {
    pub fn load(workspace: &Path) -> Result<Self> {
        let explicit = std::env::var("OPENCODE_RUST_CONFIG").ok().filter(|p| !p.trim().is_empty());
        let path = match &explicit {
            Some(p) => PathBuf::from(p),
            None => default_config_path(),
        };
        // A path the user set on purpose must exist; silently using the
        // defaults instead hides the mistake.
        if explicit.is_some() && !path.is_file() {
            anyhow::bail!("OPENCODE_RUST_CONFIG points to {}, which is not a file", path.display());
        }
        let mut cfg = if path.is_file() {
            let text = std::fs::read_to_string(&path).with_context(|| format!("reading config {}", path.display()))?;
            let cfg: Config = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
            for key in unknown_config_keys(&text, &cfg) {
                eprintln!("warning: {}: unknown key `{key}` (ignored)", path.display());
            }
            for w in cfg.value_warnings() {
                eprintln!("warning: {}: {w}", path.display());
            }
            cfg.check_ranges().with_context(|| format!("checking {}", path.display()))?;
            cfg
        } else {
            Config::default()
        };
        // The file's key is bound to the file's address: when the
        // environment points elsewhere, it is not sent there.
        let file_key = std::mem::take(&mut cfg.provider.api_key);
        // (A file with no address binds its key to the one in use.)
        let file_base = cfg.provider.base_url.trim().to_string();
        if let Ok(u) = std::env::var("OPENCODE_RUST_BASE_URL") {
            if !u.is_empty() {
                cfg.provider.base_url = u;
            }
        }
        if let Ok(m) = std::env::var("OPENCODE_RUST_MODEL") {
            if !m.is_empty() {
                cfg.provider.model = m;
            }
        }
        if let Ok(e) = std::env::var("OPENCODE_RUST_REASONING_EFFORT") {
            if !e.is_empty() {
                cfg.provider.reasoning_effort = Some(e);
            }
        }
        // Key precedence: environment > file > the key saved from the
        // desktop app's Settings (encrypted). File and saved keys only go
        // to the origin they were saved for. A saved key from before keys
        // were bound counts as saved for the file's address.
        let file_origin = key_origin(if file_base.is_empty() { &cfg.provider.base_url } else { &file_base });
        let mut candidates = vec![(file_key, file_origin.clone())];
        for (k, origin) in crate::settings::load_api_keys() {
            candidates.push((k, origin.unwrap_or_else(|| file_origin.clone())));
        }
        let env_key = std::env::var("OPENCODE_RUST_API_KEY").ok();
        let (key, origin, withheld) = choose_api_key(&cfg.provider.base_url, env_key.as_deref(), &candidates);
        cfg.provider.api_key = key;
        cfg.provider.api_key_origin = origin;
        cfg.provider.key_withheld_for = withheld;
        cfg.permissions.validate().with_context(|| format!("checking [permissions] in {}", path.display()))?;
        // The friends' test version: its fixed address and key win over the
        // file, the environment and Settings (crate::tester).
        crate::tester::apply(&mut cfg);
        // The customer build ignores its own prompts and temperature: they
        // come from the gateway, per model (crate::habi_site::provider_locked).
        crate::habi_site::apply_lock(&mut cfg, crate::habi_site::provider_locked());
        // On Habi Code, a provider's own model id (left from another
        // provider) becomes the Habi name, e.g. deepseek-ai/DeepSeek-V4-Flash-0731
        // -> deepseek-v4-flash. The gateway only knows the Habi names.
        if is_habi_gateway(&cfg.provider.base_url) {
            if let Some(m) = habi_model_name(&cfg.provider.model) {
                cfg.provider.model = m;
            }
        }
        let _ = workspace; // unused: there is no project-level config file yet
        Ok(cfg)
    }

    /// Values that parse but mean nothing to this version: shown as
    /// warnings at load, the config still loads.
    pub fn value_warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        let images = self.provider.images.trim().to_ascii_lowercase();
        if !matches!(images.as_str(), "auto" | "on" | "off") {
            out.push(format!(
                "provider.images = {:?} is not \"auto\", \"on\" or \"off\" (\"auto\" is used)",
                self.provider.images
            ));
        }
        if self.browser.profile_dir.is_some() {
            out.push("browser.profile_dir is not used yet and has no effect".to_string());
        }
        out
    }

    /// Values out of range: an error naming the key, so startup stops.
    pub fn check_ranges(&self) -> Result<()> {
        if let Some(t) = self.provider.temperature {
            if !(0.0..=2.0).contains(&t) {
                anyhow::bail!("provider.temperature = {t} is out of range (use 0.0 to 2.0)");
            }
        }
        Ok(())
    }

    pub fn effective_base_url(&self) -> Result<String> {
        let u = self.provider.base_url.trim().trim_end_matches('/').to_string();
        if u.is_empty() {
            anyhow::bail!(
                "no provider configured — set provider.base_url + provider.model in \
                 ~/.config/opencode-rust/config.toml or OPENCODE_RUST_BASE_URL / OPENCODE_RUST_MODEL"
            );
        }
        Ok(u)
    }
}

/// Keys in the config text that this version does not know (typos, old
/// names), as dotted paths like `provider.modle` or `mcp.servers[0].argz`.
pub fn unknown_config_keys(text: &str, cfg: &Config) -> Vec<String> {
    fn walk(user: &toml::Value, known: &toml::Value, path: &str, out: &mut Vec<String>) {
        match (user, known) {
            (toml::Value::Table(u), toml::Value::Table(k)) => {
                for (key, v) in u {
                    let here = if path.is_empty() { key.clone() } else { format!("{path}.{key}") };
                    match k.get(key) {
                        Some(kv) => walk(v, kv, &here, out),
                        None => out.push(here),
                    }
                }
            }
            (toml::Value::Array(u), toml::Value::Array(k)) => {
                for (i, (uv, kv)) in u.iter().zip(k).enumerate() {
                    walk(uv, kv, &format!("{path}[{i}]"), out);
                }
            }
            _ => {}
        }
    }
    let (Ok(user), Ok(known)) = (text.parse::<toml::Table>(), toml::Value::try_from(cfg)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    walk(&toml::Value::Table(user), &known, "", &mut out);
    out
}

/// Stand-in provider address while the desktop app has no provider yet:
/// the app starts and opens Settings instead of failing (nothing listens).
pub const SETUP_PLACEHOLDER_URL: &str = "http://127.0.0.1:9/v1";

/// An environment variable, `None` when unset or empty: the XDG spec says
/// an empty value counts as unset (else the path would be relative).
fn env_set(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

pub fn default_config_path() -> PathBuf {
    config_path_from(env_set)
}

fn config_path_from(env: impl Fn(&str) -> Option<String>) -> PathBuf {
    let base = env("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| {
        let home = env("USERPROFILE").or_else(|| env("HOME")).unwrap_or_else(|| ".".into());
        PathBuf::from(home).join(".config")
    });
    base.join("opencode-rust").join("config.toml")
}

pub fn default_state_dir() -> PathBuf {
    state_dir_from(env_set)
}

fn state_dir_from(env: impl Fn(&str) -> Option<String>) -> PathBuf {
    // Windows: %APPDATA%\opencode-rust; elsewhere XDG data dir.
    if let Some(appdata) = env("APPDATA") {
        return PathBuf::from(appdata).join("opencode-rust");
    }
    let base = env("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| {
        let home = env("HOME").unwrap_or_else(|| ".".into());
        PathBuf::from(home).join(".local").join("share")
    });
    base.join("opencode-rust")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_permissions_ask_on_mutations() {
        let c = Config::default();
        assert_eq!(c.permissions.defaults.get("bash").unwrap(), "ask");
        assert_eq!(c.permissions.defaults.get("read").unwrap(), "allow");
        // Web reads are safe: allowed without asking (deep attempts and
        // missions run with nobody around to approve).
        assert_eq!(c.permissions.defaults.get("webfetch").unwrap(), "allow");
        // Goal B: reading the page is free, acting on it asks.
        assert_eq!(c.permissions.defaults.get("browser_snapshot").unwrap(), "allow");
        assert_eq!(c.permissions.defaults.get("browser_click").unwrap(), "ask");
        assert_eq!(c.permissions.defaults.get("browser_type").unwrap(), "ask");
    }

    #[test]
    fn browser_defaults_are_sane_and_configurable() {
        let c = Config::default();
        assert!(c.browser.enabled, "the panel is the point of Goal A");
        assert!(c.browser.allow_remote, "general browsing by default, dev-only opt-in");
        assert!(c.browser.home_url.is_empty());
        let c: Config =
            toml::from_str("[browser]\nenabled = false\nhome_url = 'http://localhost:3000'\nallow_remote = false\n")
                .unwrap();
        assert!(!c.browser.enabled);
        assert!(!c.browser.allow_remote);
        assert_eq!(c.browser.home_url, "http://localhost:3000");
    }

    #[test]
    fn empty_base_url_is_error() {
        assert!(Config::default().effective_base_url().is_err());
    }

    #[test]
    fn toml_roundtrip() {
        let text = r#"
            [provider]
            base_url = "https://x.example/v1"
            model = "m1"
            [agent]
            max_steps = 7
            [[mcp.servers]]
            name = "files"
            command = "node"
            args = ["srv.js", "--flag"]
        "#;
        let c: Config = toml::from_str(text).unwrap();
        assert_eq!(c.provider.model, "m1");
        assert_eq!(c.agent.max_steps, 7);
        assert_eq!(c.mcp.servers.len(), 1);
        assert_eq!(c.mcp.servers[0].name, "files");
        assert_eq!(c.mcp.servers[0].command, "node");
        assert_eq!(c.mcp.servers[0].args, vec!["srv.js", "--flag"]);
        // Default config has no MCP servers.
        assert!(Config::default().mcp.servers.is_empty());
    }

    #[test]
    fn user_defaults_merge_with_builtins() {
        let c: Config = toml::from_str("[permissions.defaults]\nbash = \"allow\"\n").unwrap();
        assert_eq!(c.permissions.defaults.get("bash").unwrap(), "allow", "user value wins");
        assert_eq!(c.permissions.defaults.get("read").unwrap(), "allow", "built-in kept");
        assert_eq!(c.permissions.defaults.get("write").unwrap(), "ask", "built-in kept");
    }

    #[test]
    fn invalid_permission_actions_are_rejected() {
        let c: Config = toml::from_str(
            "[permissions.defaults]\nwrite = \"alow\"\n\
             [[permissions.rules]]\ntool = \"bash\"\npattern = \"rm *\"\naction = \"denny\"\n",
        )
        .unwrap();
        let err = c.permissions.validate().unwrap_err().to_string();
        assert!(err.contains("permissions.defaults.write"), "{err}");
        assert!(err.contains("permissions.rules[0]"), "{err}");
        // Letter case does not matter.
        let c: Config =
            toml::from_str("[[permissions.rules]]\ntool = \"bash\"\npattern = \"rm *\"\naction = \"Deny\"\n").unwrap();
        assert!(c.permissions.validate().is_ok());
    }

    #[test]
    fn automatic_compaction_is_off_by_default() {
        assert_eq!(Config::default().agent.context_tokens, 0);
        let c: Config = toml::from_str("[agent]\ncontext_tokens = 8192\n").unwrap();
        assert_eq!(c.agent.context_tokens, 8192);
    }

    #[test]
    fn unknown_keys_are_reported() {
        let text = "[provider]\nmodel = \"m\"\nmodle = \"typo\"\n\
                    [[mcp.servers]]\nname = \"x\"\ncommand = \"node\"\nargz = []\n\
                    [colour]\nx = 1\n";
        let cfg: Config = toml::from_str(text).unwrap();
        let mut keys = unknown_config_keys(text, &cfg);
        keys.sort();
        assert_eq!(keys, ["colour", "mcp.servers[0].argz", "provider.modle"]);
        let clean = "[provider]\nmodel = \"m\"\nsmall_model = \"s\"\n";
        let cfg: Config = toml::from_str(clean).unwrap();
        assert!(unknown_config_keys(clean, &cfg).is_empty());
    }
}

#[cfg(test)]
mod f01_tests {
    use super::*;

    #[test]
    fn provider_max_retries_defaults_to_3() {
        assert_eq!(Config::default().provider.max_retries, 3);
        let c: Config = toml::from_str("[provider]\nmax_retries = 0\n").unwrap();
        assert_eq!(c.provider.max_retries, 0);
        let c: Config = toml::from_str("[provider]\nmodel = 'm'\n").unwrap();
        assert_eq!(c.provider.max_retries, 3, "a missing key keeps the default");
    }
}

#[cfg(test)]
mod f02_tests {
    use super::*;

    #[test]
    fn provider_api_and_max_tokens() {
        let c = Config::default();
        assert_eq!((c.provider.api, c.provider.max_tokens), (ProviderApi::OpenAi, 8192));
        let c: Config = toml::from_str("[provider]\napi = 'anthropic'\nmax_tokens = 4096\n").unwrap();
        assert_eq!((c.provider.api, c.provider.max_tokens), (ProviderApi::Anthropic, 4096));
        assert!(toml::from_str::<Config>("[provider]\napi = 'gemini'\n").is_err());
    }
}

#[cfg(test)]
mod f03_tests {
    use super::*;

    #[test]
    fn mcp_server_url_and_headers_parse() {
        let text = "[[mcp.servers]]\nname = 'docs'\nurl = 'https://example.com/mcp'\nheaders = { Authorization = 'Bearer t' }\n";
        let c: Config = toml::from_str(text).unwrap();
        let s = &c.mcp.servers[0];
        assert_eq!(s.url.as_deref(), Some("https://example.com/mcp"));
        assert_eq!(s.headers.get("Authorization").map(String::as_str), Some("Bearer t"));
        assert!(s.command.is_empty());
        assert!(McpServerCfg::default().url.is_none(), "stdio stays the default");
    }
}

#[cfg(test)]
mod key_binding_tests {
    use super::*;

    fn c(k: &str, url: &str) -> (String, String) {
        (k.to_string(), key_origin(url))
    }

    #[test]
    fn a_key_only_goes_to_the_origin_it_was_saved_for() {
        let saved = [c("sk-or", "https://openrouter.ai/api/v1")];
        let (k, o, w) = choose_api_key("https://openrouter.ai/api/v1/", None, &saved);
        assert_eq!((k.as_str(), o.as_deref(), w), ("sk-or", Some("https://openrouter.ai"), None));
        // Another host (Settings changed, or OPENCODE_RUST_BASE_URL): not sent.
        let (k, _, w) = choose_api_key("https://evil.example/v1", None, &saved);
        assert_eq!(k, "");
        assert_eq!(w.as_deref(), Some("https://openrouter.ai"));
        // Same host, other port: another origin.
        assert_eq!(choose_api_key("https://openrouter.ai:8443/v1", None, &saved).0, "");
    }

    #[test]
    fn the_environment_key_wins_then_the_file_then_the_saved_key() {
        let cands = [c("file", "https://a.example/v1"), c("saved", "https://a.example/v1")];
        assert_eq!(choose_api_key("https://a.example/v1", Some("env"), &cands).0, "env");
        assert_eq!(choose_api_key("https://a.example/v1", Some(" "), &cands).0, "file");
        let cands = [c("", "https://a.example/v1"), c("saved", "https://a.example/v1")];
        assert_eq!(choose_api_key("https://a.example/v1", None, &cands).0, "saved");
        // A file key for another host does not block a matching saved key.
        let cands = [c("file", "https://b.example/v1"), c("saved", "https://a.example/v1")];
        assert_eq!(choose_api_key("https://a.example/v1", None, &cands).0, "saved");
    }

    /// T-092: the origin a key is bound to.
    #[test]
    fn key_origin_keeps_scheme_host_and_port_only() {
        assert_eq!(key_origin("https://API.Example.com/v1/chat?x=1#f"), "https://api.example.com");
        assert_eq!(key_origin("https://api.example.com:443/v1"), "https://api.example.com", "default port dropped");
        assert_eq!(key_origin("http://localhost:8080/v1"), "http://localhost:8080");
        assert_eq!(key_origin("  https://a.example/  "), "https://a.example");
        // No host: the address itself, lower case, without a trailing slash.
        assert_eq!(key_origin("Not A URL/"), "not a url");
    }

    #[test]
    fn debug_output_does_not_show_the_api_key() {
        let p = ProviderCfg { api_key: "sk-very-secret".into(), ..Default::default() };
        let shown = format!("{p:?}");
        assert!(!shown.contains("sk-very-secret"), "{shown}");
        assert!(shown.contains("<redacted>"));
    }
}

#[cfg(test)]
mod value_tests {
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string()).filter(|v| !v.is_empty())
    }

    /// T-032: an empty XDG/APPDATA value counts as unset, never as "" (a
    /// path relative to the working folder).
    #[test]
    fn empty_xdg_values_fall_back_to_home() {
        let vars = [("XDG_CONFIG_HOME", ""), ("HOME", "/home/u"), ("APPDATA", ""), ("XDG_DATA_HOME", "")];
        assert_eq!(
            config_path_from(env(&vars)),
            Path::new("/home/u").join(".config").join("opencode-rust").join("config.toml")
        );
        assert_eq!(state_dir_from(env(&vars)), Path::new("/home/u").join(".local").join("share").join("opencode-rust"));
        let set = [("XDG_CONFIG_HOME", "/x"), ("APPDATA", "C:/AppData")];
        assert_eq!(config_path_from(env(&set)), Path::new("/x").join("opencode-rust").join("config.toml"));
        assert_eq!(state_dir_from(env(&set)), Path::new("C:/AppData").join("opencode-rust"));
    }

    /// T-033/T-048: unknown `provider.images` values and the unused
    /// `browser.profile_dir` are warned about.
    #[test]
    fn odd_values_are_warned_about() {
        let mut c = Config::default();
        assert!(c.value_warnings().is_empty());
        c.provider.images = "ON".into();
        assert!(c.value_warnings().is_empty(), "letter case does not matter");
        c.provider.images = "yes".into();
        let w = c.value_warnings();
        assert!(w.len() == 1 && w[0].contains("provider.images = \"yes\""), "{w:?}");
        c.provider.images = "auto".into();
        c.browser.profile_dir = Some("C:/p".into());
        let w = c.value_warnings();
        assert!(w.len() == 1 && w[0].contains("browser.profile_dir"), "{w:?}");
    }

    /// T-034: a temperature outside 0..=2 stops startup, naming the key.
    #[test]
    fn temperature_out_of_range_is_an_error() {
        let c: Config = toml::from_str("[provider]\ntemperature = 5\n").unwrap();
        let err = c.check_ranges().unwrap_err().to_string();
        assert!(err.contains("provider.temperature"), "{err}");
        for ok in [0.0, 0.7, 2.0] {
            let c =
                Config { provider: ProviderCfg { temperature: Some(ok), ..Default::default() }, ..Default::default() };
            assert!(c.check_ranges().is_ok(), "{ok}");
        }
        assert!(Config::default().check_ranges().is_ok(), "unset is fine");
    }
}

#[cfg(test)]
mod decision_route_tests {
    use super::*;

    fn provider(base: &str, key: &str) -> ProviderCfg {
        ProviderCfg { base_url: base.into(), api_key: key.into(), ..ProviderCfg::default() }
    }
    // A decision base that is not OpenRouter, so $OPENROUTER_API_KEY on the
    // test machine cannot change the outcome.
    fn cfg() -> DecisionCfg {
        DecisionCfg { base_url: "https://decisions.example.invalid/api".into(), ..DecisionCfg::default() }
    }

    #[test]
    fn habi_gateway_customers_get_the_habi_decision_service() {
        let p = provider("https://p01--caddy--pjd5xh74ttqd.code.run/v1", "sk-customer");
        let (route, key) = cfg().route(&p).expect("a route");
        assert_eq!(key, "sk-customer");
        assert_eq!(route.base_url, "https://habicode.vercel.app/api");
        assert_eq!(route.model, "bivia");
        assert!(route.fallback_models.is_empty());
    }

    #[test]
    fn another_providers_key_goes_nowhere() {
        assert!(cfg().route(&provider("https://api.groq.com/openai/v1", "gsk-x")).is_none());
        assert!(cfg().route(&provider("https://p01--caddy--pjd5xh74ttqd.code.run/v1", "")).is_none());
        // Habi service switched off: the word rule.
        let off = DecisionCfg { habi_url: String::new(), ..cfg() };
        assert!(off.route(&provider("https://p01--caddy--pjd5xh74ttqd.code.run/v1", "sk-c")).is_none());
    }

    #[test]
    fn an_own_decision_key_wins_and_keeps_its_address() {
        let own = DecisionCfg { api_key: "sk-or-mine".into(), ..DecisionCfg::default() };
        let (route, key) = own.route(&provider("https://p01--caddy--pjd5xh74ttqd.code.run/v1", "sk-c")).unwrap();
        assert_eq!(key, "sk-or-mine");
        assert_eq!(key_origin(&route.base_url), key_origin("https://openrouter.ai/api/alpha"));
    }

    #[test]
    fn an_openrouter_provider_key_only_goes_to_openrouter() {
        let p = provider("https://openrouter.ai/api/v1", "sk-or-p");
        if env_set("OPENROUTER_API_KEY").is_none() {
            let (route, key) = DecisionCfg::default().route(&p).unwrap();
            assert_eq!((key.as_str(), key_origin(&route.base_url)), ("sk-or-p", key_origin("https://openrouter.ai")));
        }
        // Decision base moved elsewhere: the OpenRouter key is not sent there.
        assert!(cfg().route(&p).is_none());
    }
}

#[cfg(test)]
mod habi_model_name_tests {
    use super::habi_model_name;

    #[test]
    fn provider_ids_become_habi_names() {
        assert_eq!(habi_model_name("deepseek-ai/DeepSeek-V4-Flash-0731").as_deref(), Some("deepseek-v4-flash"));
        assert_eq!(habi_model_name("MiniMaxAI/MiniMax-M2.7").as_deref(), Some("minimax-m2.7"));
        assert_eq!(habi_model_name("zai-org/GLM-5.3-Flash").as_deref(), Some("glm-5.3-flash"));
        assert_eq!(habi_model_name("gonka/MiniMaxAI/MiniMax-M2.7").as_deref(), Some("minimax-m2.7"));
        assert_eq!(habi_model_name("deepseek-v4-flash"), None);
        assert_eq!(habi_model_name("openai/gpt-oss-120b").as_deref(), Some("gpt-oss-120b"));
    }
}
