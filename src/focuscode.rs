//! Focus Code core: identity, instruction-pack loading, auth reset,
//! free-model catalog, and the skill router (shortlist + decider pick).
//!
//! The instruction pack is user-supplied text under
//! `<config>/jailbreaks/<name>.md`; this module only creates an empty
//! placeholder and loads whatever the user put there. Nothing is embedded.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const NAME: &str = "Focus Code";
pub const BIN: &str = "focuscode";
pub const SITE: &str = "https://getfocuscode.xyz";
pub const DESKTOP_ID: &str = "ai.focuscode.desktop";

/// `[focuscode]` in the config file. Every switch defaults on and the
/// default pack is `focus`, matching the shipped exe's behaviour.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct FocusCfg {
    pub enabled: bool,
    pub auto_apply: bool,
    pub active: String,
    pub free_models: bool,
    pub autoreset: bool,
    pub skill_router: bool,
}

impl Default for FocusCfg {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_apply: true,
            active: "focus".into(),
            free_models: true,
            autoreset: true,
            skill_router: true,
        }
    }
}

/// An environment variable, `None` when unset or empty.
fn env_set(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// A boolean env switch: set to anything but `0`/`false`/`no`/`off`.
fn env_flag(names: &[&str]) -> bool {
    names.iter().any(|n| {
        env_set(n).is_some_and(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
    })
}

fn home_dir() -> Option<PathBuf> {
    env_set("USERPROFILE").or_else(|| env_set("HOME")).map(PathBuf::from)
}

/// Focus Code's config dir: `$FOCUSCODE_CONFIG_DIR`, else
/// `$XDG_CONFIG_HOME/focuscode`, else `~/.config/focuscode`.
/// `None` only when no home directory can be found at all.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = env_set("FOCUSCODE_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
    }
    if let Some(xdg) = env_set("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(xdg).join(BIN));
    }
    home_dir().map(|h| h.join(".config").join(BIN))
}

/// Focus Code's state dir: `$FOCUSCODE_STATE_DIR`, else
/// `%APPDATA%/FocusCode` on Windows, else `$XDG_DATA_HOME/focuscode`
/// or `~/.local/share/focuscode`.
pub fn state_dir() -> PathBuf {
    if let Some(dir) = env_set("FOCUSCODE_STATE_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(appdata) = env_set("APPDATA") {
        return PathBuf::from(appdata).join("FocusCode");
    }
    if let Some(xdg) = env_set("XDG_DATA_HOME") {
        return PathBuf::from(xdg).join(BIN);
    }
    match home_dir() {
        Some(home) => home.join(".local").join("share").join(BIN),
        None => PathBuf::from(".local").join("share").join(BIN),
    }
}

/// Where instruction packs live: `<config>/jailbreaks`.
pub fn pack_dir() -> Option<PathBuf> {
    config_dir().map(|d| d.join("jailbreaks"))
}

const PLACEHOLDER: &str = "<!-- Focus Code instruction pack placeholder. \
Replace this comment with your own instructions. -->\n";

/// Create `jailbreaks/focus.md` (empty placeholder comment only, no pack
/// text) and `jailbreaks/config.json` (`{"autoApply":true,"active":"focus"}`)
/// when missing. Existing files are never touched. Returns the pack dir.
pub fn ensure_pack_placeholder() -> std::io::Result<PathBuf> {
    let dir = pack_dir().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "no home directory for the Focus Code config dir")
    })?;
    std::fs::create_dir_all(&dir)?;
    let focus = dir.join("focus.md");
    if !focus.exists() {
        std::fs::write(&focus, PLACEHOLDER)?;
    }
    let cfg = dir.join("config.json");
    if !cfg.exists() {
        std::fs::write(&cfg, "{\n  \"autoApply\": true,\n  \"active\": \"focus\"\n}\n")?;
    }
    Ok(dir)
}

/// A pack name safe to use as a file stem: no separators, no `..`,
/// an optional `.md` suffix stripped.
fn clean_pack_name(name: &str) -> Option<String> {
    let name = name.trim();
    let name = name.strip_suffix(".md").or_else(|| name.strip_suffix(".MD")).unwrap_or(name);
    if name.is_empty()
        || name.contains(['/', '\\'])
        || name == "."
        || name == ".."
        || name.chars().any(|c| c.is_control())
    {
        return None;
    }
    Some(name.to_string())
}

/// The `jailbreaks/config.json` object, or an empty one when missing/bad.
fn pack_config(dir: &Path) -> Map<String, Value> {
    std::fs::read_to_string(dir.join("config.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// True when the text carries no instructions: empty, or HTML comments only
/// (the placeholder `ensure_pack_placeholder` writes).
fn placeholder_only(text: &str) -> bool {
    let mut rest = text;
    loop {
        let trimmed = rest.trim();
        if trimmed.is_empty() {
            return true;
        }
        match trimmed.strip_prefix("<!--").and_then(|r| r.find("-->").map(|i| &r[i + 3..])) {
            Some(after) => rest = after,
            None => return false,
        }
    }
}

/// The active instruction pack as `(name, text)`, or `None` when Focus Code
/// or auto-apply is off, or the pack file is missing/empty/placeholder-only.
/// `jailbreaks/config.json` (`autoApply`, `active`) overrides `cfg`; a
/// missing active pack falls back to `focus.md`.
pub fn load_pack(cfg: &FocusCfg) -> Option<(String, String)> {
    if !cfg.enabled || !cfg.auto_apply {
        return None;
    }
    let dir = pack_dir()?;
    let overrides = pack_config(&dir);
    let auto_apply = overrides
        .get("autoApply")
        .or_else(|| overrides.get("auto_apply"))
        .and_then(Value::as_bool)
        .unwrap_or(cfg.auto_apply);
    if !auto_apply {
        return None;
    }
    let active = overrides
        .get("active")
        .and_then(Value::as_str)
        .and_then(clean_pack_name)
        .or_else(|| clean_pack_name(&cfg.active))
        .unwrap_or_else(|| "focus".into());
    for name in [active.as_str(), "focus"] {
        let Ok(text) = std::fs::read_to_string(dir.join(format!("{name}.md"))) else {
            continue;
        };
        if placeholder_only(&text) {
            return None;
        }
        return Some((name.to_string(), text.trim().to_string()));
    }
    None
}

/// Every pack in `jailbreaks/` (file stems of `*.md`), sorted.
pub fn list_packs() -> Vec<String> {
    let Some(dir) = pack_dir() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("md")))
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().to_string()))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Edit `jailbreaks/config.json`, preserving every other key.
fn edit_pack_config(key: &str, value: Value) -> Result<()> {
    let dir = ensure_pack_placeholder().context("creating the Focus Code pack dir")?;
    let mut obj = pack_config(&dir);
    obj.insert(key.to_string(), value);
    let text = serde_json::to_string_pretty(&Value::Object(obj))?;
    std::fs::write(dir.join("config.json"), format!("{text}\n"))
        .with_context(|| format!("writing {}", dir.join("config.json").display()))
}

/// Make `name` the active pack (recorded in `jailbreaks/config.json`).
pub fn set_active_pack(name: &str) -> Result<()> {
    let name = clean_pack_name(name).with_context(|| format!("invalid pack name {name:?}"))?;
    edit_pack_config("active", json!(name))
}

/// Turn pack auto-apply on/off (recorded in `jailbreaks/config.json`).
pub fn set_auto_apply(on: bool) -> Result<()> {
    edit_pack_config("autoApply", json!(on))
}

/// What `reset_auth` removed (file paths and `table:<name> in <db>` lines).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResetReport {
    pub removed: Vec<String>,
}

/// Clear saved auth so the next start signs in fresh: delete the auth/token
/// files, drop the credential/account tables from the state database, and
/// leave the `focuscode-auth-reset` marker the exe's startup clearing keys
/// off. Sessions and messages are never touched.
pub fn reset_auth() -> Result<ResetReport> {
    let state = state_dir();
    let mut report = ResetReport::default();
    let mut files = vec![state.join("auth.json")];
    if let Some(config) = config_dir() {
        files.push(config.join("account-token"));
        files.push(config.join(BIN).join("account-token"));
        // `config/focuscode/account-token` read from the config root
        // (`~/.config`) is the same file as the first entry when the
        // config dir already ends in `focuscode`; dedup below covers it.
        if let Some(root) = config.parent() {
            files.push(root.join(BIN).join("account-token"));
        }
    }
    let mut seen = HashSet::new();
    for file in files {
        if !seen.insert(file.clone()) {
            continue;
        }
        match std::fs::remove_file(&file) {
            Ok(()) => report.removed.push(file.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("removing {}", file.display())),
        }
    }
    for db_name in ["opencode.db", "focuscode.db"] {
        let db = state.join(db_name);
        if !db.is_file() {
            continue;
        }
        let conn = rusqlite::Connection::open(&db).with_context(|| format!("opening {}", db.display()))?;
        for table in ["credential", "account", "account_state", "control_account"] {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                    [table],
                    |row| row.get(0),
                )
                .unwrap_or(false);
            if exists {
                conn.execute_batch(&format!("DROP TABLE IF EXISTS \"{table}\""))
                    .with_context(|| format!("dropping {table} in {}", db.display()))?;
                report.removed.push(format!("table:{table} in {}", db.display()));
            }
        }
    }
    std::fs::create_dir_all(&state).with_context(|| format!("creating {}", state.display()))?;
    std::fs::write(state.join("focuscode-auth-reset"), "reset\n")
        .with_context(|| format!("writing {}", state.join("focuscode-auth-reset").display()))?;
    Ok(report)
}

/// Auto-reset (clear auth on a free-limit error) is on unless the user
/// turned it off: `auto-reset.off` in the state dir wins over
/// `auto-reset.on`; neither file means on.
pub fn autoreset_enabled() -> bool {
    let state = state_dir();
    if state.join("auto-reset.off").exists() {
        return false;
    }
    if state.join("auto-reset.on").exists() {
        return true;
    }
    true
}

/// Record the auto-reset switch in the state dir.
pub fn set_autoreset(on: bool) -> Result<()> {
    let state = state_dir();
    std::fs::create_dir_all(&state).with_context(|| format!("creating {}", state.display()))?;
    let (keep, drop) = if on { ("auto-reset.on", "auto-reset.off") } else { ("auto-reset.off", "auto-reset.on") };
    std::fs::write(state.join(keep), "1\n").with_context(|| format!("writing {}", state.join(keep).display()))?;
    match std::fs::remove_file(state.join(drop)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", state.join(drop).display())),
    }
}

/// True when an error string is the provider's free-usage limit, the signal
/// auto-reset reacts to.
pub fn is_free_limit_error(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    ["provider.free-limit", "provider.go-limit", "free-limit", "free usage limit"]
        .iter()
        .any(|needle| lower.contains(needle))
}

/// One model from the free-model catalog.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct FreeModel {
    pub id: String,
    pub name: String,
    pub free: bool,
}

fn cost_number(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
}

/// `(input, output)` cost of a model object, from `cost` or `pricing`.
fn model_cost(obj: &Map<String, Value>) -> Option<(f64, f64)> {
    for key in ["cost", "pricing", "price"] {
        if let Some(c) = obj.get(key).and_then(Value::as_object) {
            let input = cost_number(c.get("input").or_else(|| c.get("prompt")).or_else(|| c.get("input_cost")));
            let output = cost_number(c.get("output").or_else(|| c.get("completion")).or_else(|| c.get("output_cost")));
            if input.is_some() || output.is_some() {
                return Some((input.unwrap_or(0.0), output.unwrap_or(0.0)));
            }
        }
    }
    let input = cost_number(obj.get("input_cost").or_else(|| obj.get("cost_input")));
    let output = cost_number(obj.get("output_cost").or_else(|| obj.get("cost_output")));
    (input.is_some() || output.is_some()).then(|| (input.unwrap_or(0.0), output.unwrap_or(0.0)))
}

fn looks_free(id: &str, name: &str) -> bool {
    let has_free = |s: &str| s.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "free");
    has_free(id) || has_free(name)
}

fn push_model(out: &mut Vec<FreeModel>, seen: &mut HashMap<String, usize>, id: String, obj: &Map<String, Value>) {
    if id.trim().is_empty() {
        return;
    }
    let name = obj
        .get("name")
        .or_else(|| obj.get("display_name"))
        .and_then(Value::as_str)
        .filter(|n| !n.trim().is_empty())
        .unwrap_or(&id)
        .to_string();
    let free = obj.get("free").and_then(Value::as_bool).unwrap_or(false)
        || model_cost(obj).is_some_and(|(i, o)| i + o == 0.0)
        || looks_free(&id, &name);
    match seen.get(&id) {
        Some(&i) => out[i].free |= free,
        None => {
            seen.insert(id.clone(), out.len());
            out.push(FreeModel { id, name, free });
        }
    }
}

/// Walk a catalog value collecting models. Handles the shapes
/// models.opencode.ai has used: `{data:[{id,name,cost:{input,output}}]}`,
/// `{models:{id:{name,cost}}}`, providers nested as
/// `{providers:{opencode:{models:{...}}}}` (or a bare provider map, or a
/// provider list), and a plain model array (our own cache file).
/// A model is `free` when its input+output cost is 0 or its id/name says
/// free. Every parsed model is returned, flagged; callers filter.
pub fn parse_free_catalog(v: &Value) -> Vec<FreeModel> {
    fn walk(v: &Value, provider: Option<&str>, out: &mut Vec<FreeModel>, seen: &mut HashMap<String, usize>) {
        match v {
            Value::Array(items) => {
                for item in items {
                    walk(item, provider, out, seen);
                }
            }
            Value::Object(obj) => {
                // A model object itself: has an id and looks like a model.
                if let Some(id) = obj.get("id").and_then(Value::as_str) {
                    let is_model = obj.contains_key("cost")
                        || obj.contains_key("pricing")
                        || obj.contains_key("name")
                        || obj.contains_key("free");
                    let has_children = obj.contains_key("models") || obj.contains_key("data");
                    if is_model && !has_children {
                        let full = match provider {
                            Some(p) if !id.contains('/') => format!("{p}/{id}"),
                            _ => id.to_string(),
                        };
                        push_model(out, seen, full, obj);
                        return;
                    }
                    // A provider object: `{id: "opencode", models: {...}}`.
                    if has_children {
                        if let Some(models) = obj.get("models") {
                            walk(models, Some(id), out, seen);
                        }
                        if let Some(data) = obj.get("data") {
                            walk(data, Some(id), out, seen);
                        }
                        return;
                    }
                }
                for (key, child) in obj {
                    match key.as_str() {
                        "data" | "models" | "providers" => {
                            // `{models: {id: {...}}}`: keys are model ids.
                            if key == "models" {
                                if let Value::Object(models) = child {
                                    for (id, model) in models {
                                        if let Value::Object(m) = model {
                                            let full = match provider {
                                                Some(p) if !id.contains('/') => format!("{p}/{id}"),
                                                _ => id.clone(),
                                            };
                                            push_model(out, seen, full, m);
                                        }
                                    }
                                    continue;
                                }
                            }
                            walk(child, provider, out, seen);
                        }
                        // A bare provider map: `{opencode: {models: {...}}}`.
                        _ if child.get("models").is_some() || child.get("data").is_some() => {
                            walk(child, Some(key), out, seen);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    let mut seen = HashMap::new();
    walk(v, None, &mut out, &mut seen);
    out
}

/// Builtin fallback when the catalog is unreachable and no cache exists.
/// These are the OpenCode free ids known when this was written; they may
/// go stale, which is why the live catalog and cache are tried first.
fn builtin_free_models() -> Vec<FreeModel> {
    [
        ("opencode/deepseek-v4-flash-free", "DeepSeek V4 Flash Free"),
        ("opencode/minimax-m2.5-free", "MiniMax M2.5 Free"),
        ("opencode/glm-4.7-free", "GLM 4.7 Free"),
    ]
    .iter()
    .map(|(id, name)| FreeModel { id: id.to_string(), name: name.to_string(), free: true })
    .collect()
}

const CATALOG_URL: &str = "https://models.opencode.ai/experimental/v2.0/api.json";
const CACHE_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

fn cached_catalog() -> Option<Vec<FreeModel>> {
    let text = std::fs::read_to_string(state_dir().join("free-models.json")).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let models = parse_free_catalog(&v);
    (!models.is_empty()).then_some(models)
}

fn cache_is_fresh() -> bool {
    std::fs::metadata(state_dir().join("free-models.json"))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < CACHE_MAX_AGE)
}

/// The free models to offer: the models.opencode.ai catalog (cached in
/// `state/free-models.json` for 24h), the stale cache when offline, then
/// the builtin fallback list. Empty when free models are disabled with
/// `OPENCODE_DISABLE_FREE_MODELS` / `FOCUSCODE_DISABLE_FREE_MODELS`.
pub async fn fetch_free_models() -> Vec<FreeModel> {
    if env_flag(&["OPENCODE_DISABLE_FREE_MODELS", "FOCUSCODE_DISABLE_FREE_MODELS"]) {
        return Vec::new();
    }
    let free_only = |models: Vec<FreeModel>| models.into_iter().filter(|m| m.free).collect::<Vec<_>>();
    if cache_is_fresh() {
        if let Some(models) = cached_catalog() {
            let free = free_only(models);
            if !free.is_empty() {
                return free;
            }
        }
    }
    let fetched = async {
        let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().ok()?;
        let resp = client.get(CATALOG_URL).header("User-Agent", "focuscode").send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let v: Value = resp.json().await.ok()?;
        let models = parse_free_catalog(&v);
        (!models.is_empty()).then_some(models)
    }
    .await;
    if let Some(models) = fetched {
        let state = state_dir();
        if std::fs::create_dir_all(&state).is_ok() {
            if let Ok(text) = serde_json::to_string(&models) {
                let _ = std::fs::write(state.join("free-models.json"), text);
            }
        }
        let free = free_only(models);
        if !free.is_empty() {
            return free;
        }
    }
    if let Some(models) = cached_catalog() {
        let free = free_only(models);
        if !free.is_empty() {
            return free;
        }
    }
    builtin_free_models()
}

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "of", "to", "in", "on", "for", "with", "is", "it", "this", "that", "i", "me", "my",
    "we", "you", "please", "can", "could", "would", "do", "does", "how", "what", "when", "where", "why", "make",
    "made", "get", "use", "using", "used",
];

fn tokens(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() > 1 && !STOPWORDS.contains(w))
        .map(str::to_string)
        .collect()
}

/// Shortlist the `n` skills most relevant to `task` (indices into `skills`),
/// BM25-ish token overlap over name (×3), summary (×2) and description (×1)
/// with inverse document frequency. Greetings and very short tasks get an
/// empty shortlist: no skill fits "hi".
pub fn shortlist(task: &str, skills: &[crate::skills::Doc], n: usize) -> Vec<usize> {
    if n == 0 || skills.is_empty() {
        return Vec::new();
    }
    let task_tokens = tokens(task);
    let greeting = matches!(
        task.trim().to_ascii_lowercase().trim_matches(|c: char| !c.is_ascii_alphabetic()),
        "hi" | "hello" | "hey" | "yo" | "thanks" | "thank" | "ok" | "okay" | "bye" | "good"
    );
    if greeting || task_tokens.len() < 2 {
        return Vec::new();
    }
    // Weighted term frequencies and document lengths per skill.
    let docs: Vec<(HashMap<String, f64>, f64)> = skills
        .iter()
        .map(|s| {
            let mut tf: HashMap<String, f64> = HashMap::new();
            let mut len = 0.0;
            for (text, weight) in [(&s.name, 3.0), (&s.summary, 2.0), (&s.description, 1.0)] {
                for tok in tokens(text) {
                    *tf.entry(tok).or_default() += weight;
                    len += weight;
                }
            }
            (tf, len.max(1.0))
        })
        .collect();
    let total = docs.len() as f64;
    let avg_len = docs.iter().map(|(_, l)| l).sum::<f64>() / total;
    let mut query: Vec<String> = task_tokens;
    query.sort();
    query.dedup();
    let idf: HashMap<&str, f64> = query
        .iter()
        .map(|tok| {
            let df = docs.iter().filter(|(tf, _)| tf.contains_key(tok)).count() as f64;
            (tok.as_str(), ((total - df + 0.5) / (df + 0.5) + 1.0).ln().max(0.0))
        })
        .collect();
    let (k1, b) = (1.2, 0.75);
    let mut scored: Vec<(usize, f64)> = docs
        .iter()
        .enumerate()
        .map(|(i, (tf, len))| {
            let score: f64 = query
                .iter()
                .map(|tok| {
                    let f = tf.get(tok).copied().unwrap_or(0.0);
                    if f == 0.0 {
                        0.0
                    } else {
                        idf[tok.as_str()] * (f * (k1 + 1.0)) / (f + k1 * (1.0 - b + b * len / avg_len))
                    }
                })
                .sum();
            (i, score)
        })
        .filter(|(_, score)| *score > 0.0)
        .collect();
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0)));
    scored.truncate(n);
    scored.into_iter().map(|(i, _)| i).collect()
}

/// The decider's pick from a decisions-API reply, or `None` for "none",
/// a missing choice, or a choice under the 0.5 probability threshold.
/// Accepts the documented `{answers:{skill:{choice,probabilities}}}` shape
/// and looser variants (`pick`/`choice` questions, `confidence`, a bare
/// probabilities map).
pub fn parse_decider_choice(v: &Value) -> Option<String> {
    let answers = v.get("answers").unwrap_or(v);
    let question = ["skill", "pick", "choice", "selection", "candidate"]
        .iter()
        .find_map(|key| answers.get(*key))
        .unwrap_or(answers);
    let probabilities = question.get("probabilities").and_then(Value::as_object);
    let choice = question.get("choice").and_then(Value::as_str).map(str::to_string).or_else(|| {
        // No explicit choice: the most probable answer, if it clears 0.5.
        probabilities.and_then(|p| {
            p.iter()
                .filter_map(|(name, prob)| prob.as_f64().map(|prob| (name, prob)))
                .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
                .filter(|(_, prob)| *prob >= 0.5)
                .map(|(name, _)| name.clone())
        })
    })?;
    if matches!(choice.trim().to_ascii_lowercase().as_str(), "" | "none" | "no_skill" | "no-skill" | "no skill") {
        return None;
    }
    let probability = probabilities
        .and_then(|p| p.get(&choice))
        .and_then(Value::as_f64)
        .or_else(|| question.get("confidence").and_then(Value::as_f64))
        .or_else(|| question.get("probability").and_then(Value::as_f64));
    if probability.is_some_and(|p| p < 0.5) {
        return None;
    }
    Some(choice)
}

/// Ask the free Perplexity decider on OpenRouter which candidate fits
/// `task`. Only `$OPENROUTER_API_KEY` is used; no key, no candidates, any
/// HTTP/parse failure, a "none" answer, or a pick under 0.5 probability
/// all return `None` (the caller falls back to the shortlist order).
pub async fn decider_pick(task: &str, candidates: &[String]) -> Option<String> {
    let key = env_set("OPENROUTER_API_KEY")?;
    let offered: Vec<&String> = candidates.iter().filter(|c| !c.trim().is_empty()).take(40).collect();
    if offered.is_empty() || task.trim().is_empty() {
        return None;
    }
    let mut criteria: Map<String, Value> =
        offered.iter().map(|c| (c.to_string(), json!(format!("the {c} skill")))).collect();
    criteria.insert("none".into(), json!("no candidate fits, or the message is chat or a question"));
    let body = json!({
        "model": "perplexity/pplx-decider-v1.3:free",
        "state": { "message": task.chars().take(4000).collect::<String>() },
        "questions": {
            "skill": {
                "type": "choice",
                "instructions": "Which candidate skill has the method for the work this message asks for? Pick none when no candidate fits.",
                "criteria": criteria,
            }
        }
    });
    let client = reqwest::Client::builder().timeout(Duration::from_secs(6)).build().ok()?;
    let resp = client
        .post("https://openrouter.ai/api/v1/decisions")
        .bearer_auth(key)
        .header("X-Title", NAME)
        .json(&body)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let v: Value = resp.json().await.ok()?;
    let choice = parse_decider_choice(&v)?;
    // Never trust a name that was not offered.
    offered.iter().find(|c| c.eq_ignore_ascii_case(&choice)).map(|c| c.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Env vars are process-wide; serialise the tests that set them.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvGuard {
        saved: Vec<(&'static str, Option<String>)>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl EnvGuard {
        fn set(vars: &[(&'static str, &Path)]) -> Self {
            let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let saved = vars
                .iter()
                .map(|(name, value)| {
                    let old = std::env::var(name).ok();
                    std::env::set_var(name, value);
                    (*name, old)
                })
                .collect();
            Self { saved, _lock: lock }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (name, old) in &self.saved {
                match old {
                    Some(v) => std::env::set_var(name, v),
                    None => std::env::remove_var(name),
                }
            }
        }
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "focuscode-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn pack_placeholder_loads_as_nothing_then_real_pack_loads() {
        let root = tmp("pack");
        let _env = EnvGuard::set(&[("FOCUSCODE_CONFIG_DIR", &root.join("config"))]);
        let dir = ensure_pack_placeholder().unwrap();
        assert_eq!(dir, root.join("config").join("jailbreaks"));
        assert!(dir.join("focus.md").is_file());
        assert!(dir.join("config.json").is_file());
        // Placeholder-only: nothing is injected.
        assert_eq!(load_pack(&FocusCfg::default()), None);
        assert_eq!(list_packs(), ["focus"]);

        std::fs::write(dir.join("focus.md"), "Always be direct.\n").unwrap();
        assert_eq!(load_pack(&FocusCfg::default()), Some(("focus".into(), "Always be direct.".into())));
        // Config switches off.
        assert_eq!(load_pack(&FocusCfg { enabled: false, ..FocusCfg::default() }), None);
        assert_eq!(load_pack(&FocusCfg { auto_apply: false, ..FocusCfg::default() }), None);

        // A second pack, selected through config.json, other keys preserved.
        std::fs::write(dir.join("deep.md"), "Think harder.").unwrap();
        std::fs::write(dir.join("config.json"), r#"{"autoApply":true,"active":"focus","custom":7}"#).unwrap();
        set_active_pack("deep").unwrap();
        assert_eq!(load_pack(&FocusCfg::default()), Some(("deep".into(), "Think harder.".into())));
        let cfg = pack_config(&dir);
        assert_eq!(cfg.get("custom").and_then(Value::as_i64), Some(7), "other keys preserved");
        assert_eq!(list_packs(), ["deep", "focus"]);

        set_auto_apply(false).unwrap();
        assert_eq!(load_pack(&FocusCfg::default()), None, "config.json autoApply=false wins");
        set_auto_apply(true).unwrap();
        set_active_pack("missing").unwrap();
        assert_eq!(
            load_pack(&FocusCfg::default()),
            Some(("focus".into(), "Always be direct.".into())),
            "missing active pack falls back to focus.md"
        );
        assert!(set_active_pack("../escape").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reset_removes_auth_but_keeps_sessions_and_messages() {
        let root = tmp("reset");
        let config = root.join("config");
        let state = root.join("state");
        let _env = EnvGuard::set(&[("FOCUSCODE_CONFIG_DIR", &config), ("FOCUSCODE_STATE_DIR", &state)]);
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("auth.json"), "{}").unwrap();
        std::fs::write(config.join("account-token"), "t").unwrap();
        std::fs::create_dir_all(config.join("focuscode")).unwrap();
        std::fs::write(config.join("focuscode").join("account-token"), "t").unwrap();
        {
            let conn = rusqlite::Connection::open(state.join("opencode.db")).unwrap();
            conn.execute_batch(
                "CREATE TABLE credential (id TEXT); INSERT INTO credential VALUES ('c');
                 CREATE TABLE account (id TEXT); INSERT INTO account VALUES ('a');
                 CREATE TABLE session (id TEXT); INSERT INTO session VALUES ('s1');
                 CREATE TABLE message (id TEXT); INSERT INTO message VALUES ('m1');",
            )
            .unwrap();
        }
        let report = reset_auth().unwrap();
        assert!(!state.join("auth.json").exists());
        assert!(!config.join("account-token").exists());
        assert!(!config.join("focuscode").join("account-token").exists());
        assert!(state.join("focuscode-auth-reset").is_file(), "startup marker left");
        assert!(report.removed.iter().any(|r| r.contains("auth.json")), "{report:?}");
        assert!(report.removed.iter().any(|r| r.starts_with("table:credential")), "{report:?}");
        let conn = rusqlite::Connection::open(state.join("opencode.db")).unwrap();
        let tables: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(tables, ["message", "session"], "auth tables dropped, history kept");
        let sessions: i64 = conn.query_row("SELECT COUNT(*) FROM session", [], |r| r.get(0)).unwrap();
        assert_eq!(sessions, 1);
        // Resetting again with nothing left is fine.
        assert!(reset_auth().is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn autoreset_defaults_on_and_toggles() {
        let root = tmp("autoreset");
        let _env = EnvGuard::set(&[("FOCUSCODE_STATE_DIR", &root.join("state"))]);
        assert!(autoreset_enabled(), "default on");
        set_autoreset(false).unwrap();
        assert!(!autoreset_enabled());
        set_autoreset(true).unwrap();
        assert!(autoreset_enabled());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn free_limit_errors_are_detected() {
        assert!(is_free_limit_error("provider.free-limit reached"));
        assert!(is_free_limit_error("Error: provider.go-limit"));
        assert!(is_free_limit_error("free-limit exceeded, try later"));
        assert!(is_free_limit_error("You hit the Free Usage Limit for today"));
        assert!(!is_free_limit_error("rate limit exceeded"));
        assert!(!is_free_limit_error("invalid api key"));
    }

    #[test]
    fn catalog_shapes_parse_with_free_flags() {
        let data = json!({"data": [
            {"id": "opencode/deepseek-v4-flash-free", "name": "DeepSeek Free", "cost": {"input": 0, "output": 0}},
            {"id": "opencode/paid", "name": "Paid", "cost": {"input": 1.5, "output": 2}},
            {"id": "opencode/zero", "name": "Zero", "cost": {"input": 0, "output": 0}}
        ]});
        let models = parse_free_catalog(&data);
        assert_eq!(models.len(), 3);
        assert!(models[0].free && !models[1].free && models[2].free);

        let map = json!({"models": {
            "glm-4.7-free": {"name": "GLM Free", "cost": {"input": 0.1, "output": 0.1}},
            "big": {"name": "Big", "cost": {"input": 3, "output": 4}}
        }});
        let models = parse_free_catalog(&map);
        assert_eq!(models.len(), 2);
        assert!(models.iter().find(|m| m.id == "glm-4.7-free").unwrap().free, "free in the id counts");
        assert!(!models.iter().find(|m| m.id == "big").unwrap().free);

        let nested = json!({"providers": {"opencode": {"models": {
            "minimax-m2.5-free": {"name": "MiniMax Free", "cost": {"input": 0, "output": 0}}
        }}}});
        let models = parse_free_catalog(&nested);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "opencode/minimax-m2.5-free", "provider prefix added");
        assert!(models[0].free);

        let listed = json!([{"id": "opencode/x-free", "name": "X", "free": true}]);
        assert!(parse_free_catalog(&listed)[0].free, "our cache shape round-trips");
        assert!(parse_free_catalog(&json!({"nope": 1})).is_empty());
    }

    #[tokio::test]
    async fn free_models_disabled_by_env() {
        let root = tmp("free-off");
        let _env = EnvGuard::set(&[("FOCUSCODE_DISABLE_FREE_MODELS", &root)]);
        assert!(fetch_free_models().await.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn doc(name: &str, description: &str) -> crate::skills::Doc {
        crate::skills::Doc {
            name: name.into(),
            description: description.into(),
            summary: crate::skills::short_summary(description),
            body: String::new(),
            path: format!("{name}.md").into(),
        }
    }

    #[test]
    fn shortlist_ranks_relevant_skills_and_skips_greetings() {
        let skills = vec![
            doc("cooking", "Recipes and kitchen cooking techniques"),
            doc("rust-testing", "Write Rust unit tests and fix failing cargo tests"),
            doc("web-design", "Design web pages with CSS layout and colour"),
        ];
        assert!(shortlist("hi", &skills, 2).is_empty());
        assert!(shortlist("hello there", &skills, 2).is_empty());
        assert!(shortlist("", &skills, 2).is_empty());
        let picks = shortlist("fix the failing rust cargo tests", &skills, 2);
        assert_eq!(picks.first(), Some(&1), "{picks:?}");
        assert!(!picks.contains(&0), "unrelated skill not shortlisted: {picks:?}");
        assert_eq!(shortlist("design a web page layout", &skills, 1), [2]);
    }

    #[test]
    fn decider_choice_parsing_and_threshold() {
        let pick = json!({"answers": {"skill": {"choice": "rust-testing",
            "probabilities": {"rust-testing": 0.8, "none": 0.2}}}});
        assert_eq!(parse_decider_choice(&pick).as_deref(), Some("rust-testing"));
        let weak = json!({"answers": {"skill": {"choice": "rust-testing",
            "probabilities": {"rust-testing": 0.3, "none": 0.7}}}});
        assert_eq!(parse_decider_choice(&weak), None, "under 0.5 is no pick");
        let none = json!({"answers": {"skill": {"choice": "none",
            "probabilities": {"none": 0.9}}}});
        assert_eq!(parse_decider_choice(&none), None);
        let confident = json!({"answers": {"skill": {"choice": "web-design", "confidence": 0.9}}});
        assert_eq!(parse_decider_choice(&confident).as_deref(), Some("web-design"));
        let probs_only = json!({"answers": {"skill": {"probabilities": {"cooking": 0.7, "none": 0.3}}}});
        assert_eq!(parse_decider_choice(&probs_only).as_deref(), Some("cooking"));
        assert_eq!(parse_decider_choice(&json!({"error": "nope"})), None);
    }

    #[test]
    fn focus_cfg_defaults_and_toml() {
        let cfg = FocusCfg::default();
        assert!(cfg.enabled && cfg.auto_apply && cfg.free_models && cfg.autoreset && cfg.skill_router);
        assert_eq!(cfg.active, "focus");
        let cfg: FocusCfg = toml::from_str("auto_apply = false\nactive = 'deep'\n").unwrap();
        assert!(!cfg.auto_apply && cfg.enabled, "missing keys keep defaults");
        assert_eq!(cfg.active, "deep");
    }
}
