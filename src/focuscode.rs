//! HABI CODE core: identity, instruction-pack loading, auth reset,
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

pub const NAME: &str = "HABI CODE";
/// On-disk config/state directory name. NOT the display name: renaming
/// it would orphan existing installs' config, packs and auth.
pub const BIN: &str = "focuscode";
pub const SITE: &str = "https://habicode.vercel.app";
pub const DESKTOP_ID: &str = "ai.focuscode.desktop";

/// Live model catalog (all providers). Model names are never hardcoded:
/// this URL plus the disk cache are the only sources, and the offline
/// fallback with no cache is an empty list (callers then use whatever the
/// inference endpoint's own `/models` listing says).
pub const CATALOG_URL: &str = "https://models.opencode.ai/experimental/v2.0/api.json";
/// OpenAI-compatible inference endpoint serving the OpenCode free models.
pub const INFERENCE_ENDPOINT: &str = "https://opencode.ai/inference/openai/v1";
/// Provider id in the catalog whose free models the inference endpoint
/// serves; other providers' free models need their own keys/endpoints.
pub const FREE_PROVIDER: &str = "opencode";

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

/// HABI CODE's config dir: `$FOCUSCODE_CONFIG_DIR`, else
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

/// HABI CODE's state dir: `$FOCUSCODE_STATE_DIR`, else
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

const PLACEHOLDER: &str = "<!-- HABI CODE instruction pack placeholder. \
Replace this comment with your own instructions. -->\n";

/// Create `jailbreaks/focus.md` (empty placeholder comment only, no pack
/// text) and `jailbreaks/config.json` (`{"autoApply":true,"active":"focus"}`)
/// when missing. Existing files are never touched. Returns the pack dir.
pub fn ensure_pack_placeholder() -> std::io::Result<PathBuf> {
    let dir = pack_dir().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "no home directory for the HABI CODE config dir")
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

/// The active instruction pack as `(name, text)`, or `None` when HABI CODE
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
    let dir = ensure_pack_placeholder().context("creating the HABI CODE pack dir")?;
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

/// What `reset_auth` did: `removed` lines (moved auth files,
/// `table:<name> (<n> row(s)) in <db>`, a `warp: …` line when WARP cycled),
/// the auth profile rotated away from / to, and the WARP hook outcome.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResetReport {
    pub removed: Vec<String>,
    pub profile_from: String,
    pub profile_to: String,
    pub warp: String,
    pub warp_outcome: WarpOutcome,
}

impl ResetReport {
    /// True when the reset actually moved an auth file, deleted at least one
    /// DB auth row, or cycled WARP.
    pub fn made_change(&self) -> bool {
        !self.removed.is_empty() || matches!(self.warp_outcome, WarpOutcome::Cycled)
    }
}

/// Auth files a reset rotates out of the active profile. Nothing else is
/// ever touched: sessions, company state, worktrees and the workspace
/// itself are not auth and survive every reset.
fn auth_files(state: &Path) -> Vec<PathBuf> {
    let mut files = vec![state.join("auth.json")];
    if let Some(config) = config_dir() {
        files.push(config.join("account-token"));
        files.push(config.join(BIN).join("account-token"));
        // `config/focuscode/account-token` read from the config root
        // (`~/.config`) is the same file as the first entry when the
        // config dir already ends in `focuscode`; dedup in the caller
        // covers it.
        if let Some(root) = config.parent() {
            files.push(root.join(BIN).join("account-token"));
        }
    }
    files
}

/// Where retired auth profiles live: `<state>/profiles/<name>/`, with the
/// active profile's name in `<state>/profiles/active.txt`.
fn profiles_dir(state: &Path) -> PathBuf {
    state.join("profiles")
}

/// Serialises `rotate_profile()` across concurrent sessions in this process
/// so `active.txt` and `profile-<n>` increments are never lost to races.
static PROFILE_ROTATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The active auth profile name recorded under `state` (`default` until the
/// first reset).
fn active_profile_in(state: &Path) -> String {
    std::fs::read_to_string(profiles_dir(state).join("active.txt"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| clean_pack_name(s).is_some())
        .unwrap_or_else(|| "default".into())
}

/// The active auth profile name (`default` until the first reset).
pub fn active_profile() -> String {
    active_profile_in(&state_dir())
}

/// Rotate the active auth profile: move the auth/token files into
/// `profiles/<current>/` (kept, so the profile can be swapped back when
/// its quota refills) and make a fresh empty `profile-<n>` active, so the
/// next request signs in with a new identity. Workspace state — sessions,
/// company, worktrees — is never read or written here. Returns
/// `(from, to, moved_file_lines)`.
fn rotate_profile(state: &Path) -> Result<(String, String, Vec<String>)> {
    let _guard = PROFILE_ROTATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let from = active_profile_in(state);
    let dir = profiles_dir(state);
    let retired = dir.join(&from);
    std::fs::create_dir_all(&retired).with_context(|| format!("creating {}", retired.display()))?;
    let mut moved = Vec::new();
    let mut seen = HashSet::new();
    for file in auth_files(state) {
        if !seen.insert(file.clone()) || !file.is_file() {
            continue;
        }
        let name = file.file_name().unwrap_or_default().to_string_lossy().to_string();
        // Two account-token locations can both exist; keep both.
        let mut dest = retired.join(&name);
        let mut n = 1;
        while dest.exists() {
            n += 1;
            dest = retired.join(format!("{name}.{n}"));
        }
        std::fs::rename(&file, &dest)
            .or_else(|_| std::fs::copy(&file, &dest).and_then(|_| std::fs::remove_file(&file)).map(|_| ()))
            .with_context(|| format!("rotating {} into profile {from}", file.display()))?;
        moved.push(format!("{} -> profile {from}", file.display()));
    }
    // Next fresh profile name: one past the highest `profile-<n>` seen.
    let mut next = 1u64;
    if let Some(n) = from.strip_prefix("profile-").and_then(|n| n.parse::<u64>().ok()) {
        next = next.max(n + 1);
    }
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if let Some(n) =
                entry.file_name().to_string_lossy().strip_prefix("profile-").and_then(|n| n.parse::<u64>().ok())
            {
                next = next.max(n + 1);
            }
        }
    }
    let to = format!("profile-{next}");
    std::fs::create_dir_all(dir.join(&to)).with_context(|| format!("creating {}", dir.join(&to).display()))?;
    std::fs::write(dir.join("active.txt"), format!("{to}\n"))
        .with_context(|| format!("writing {}", dir.join("active.txt").display()))?;
    Ok((from, to, moved))
}

/// Outcome of the optional WARP hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WarpOutcome {
    /// Not run: disabled, or `warp-cli` not installed. Never an error.
    Skipped(String),
    /// `warp-cli disconnect` + `connect` both succeeded (new exit IP).
    Cycled,
    /// Ran but failed or timed out; the reset itself still stands.
    Failed(String),
}

impl Default for WarpOutcome {
    fn default() -> Self {
        Self::Skipped(String::new())
    }
}

impl WarpOutcome {
    pub fn describe(&self) -> String {
        match self {
            WarpOutcome::Skipped(why) => format!("skipped ({why})"),
            WarpOutcome::Cycled => "cycled (disconnect + connect)".into(),
            WarpOutcome::Failed(why) => format!("failed ({why})"),
        }
    }
}

/// Run one command with a strict timeout, killing it when time runs out.
/// `Err` carries a short reason; a missing binary is reported as such so
/// the caller can skip gracefully.
fn run_with_timeout(program: &str, args: &[&str], timeout: Duration) -> std::result::Result<(), String> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!("{program} not found")
            } else {
                format!("{program}: {e}")
            }
        })?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("{program} {} exited {status}", args.join(" "))),
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} {} timed out after {timeout:?}", args.join(" ")));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => return Err(format!("{program}: {e}")),
        }
    }
}

/// Optional WARP IP-change hook: cycle `warp-cli` (disconnect, connect)
/// with a strict per-command timeout (default 5s, override with
/// `FOCUSCODE_WARP_TIMEOUT_MS`). Skipped gracefully when disabled
/// (`FOCUSCODE_DISABLE_WARP`) or when `warp-cli` is not installed;
/// `FOCUSCODE_WARP_CMD` overrides the program (custom hook / tests).
/// A WARP failure never fails the reset.
pub fn warp_hook() -> WarpOutcome {
    if env_flag(&["FOCUSCODE_DISABLE_WARP", "HABICODE_DISABLE_WARP"]) {
        return WarpOutcome::Skipped("disabled".into());
    }
    let program = env_set("FOCUSCODE_WARP_CMD").unwrap_or_else(|| "warp-cli".into());
    let timeout = env_set("FOCUSCODE_WARP_TIMEOUT_MS")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(5));
    for args in [&["disconnect"][..], &["connect"][..]] {
        if let Err(why) = run_with_timeout(&program, args, timeout) {
            return if why.contains("not found") { WarpOutcome::Skipped(why) } else { WarpOutcome::Failed(why) };
        }
    }
    WarpOutcome::Cycled
}

/// OpenCode's real local data directory (`~/.local/share/opencode` or
/// `$XDG_DATA_HOME/opencode`), skipped when `FOCUSCODE_STATE_DIR` isolates tests.
fn opencode_data_dir() -> Option<PathBuf> {
    if env_set("FOCUSCODE_STATE_DIR").is_some() {
        return None;
    }
    if let Some(xdg) = env_set("XDG_DATA_HOME") {
        return Some(PathBuf::from(xdg).join("opencode"));
    }
    home_dir().map(|h| h.join(".local").join("share").join("opencode"))
}

/// OpenCode's real local state directory (`~/.local/state/opencode` or
/// `$XDG_STATE_HOME/opencode`), skipped when `FOCUSCODE_STATE_DIR` isolates tests.
fn opencode_state_dir() -> Option<PathBuf> {
    if env_set("FOCUSCODE_STATE_DIR").is_some() {
        return None;
    }
    if let Some(xdg) = env_set("XDG_STATE_HOME") {
        return Some(PathBuf::from(xdg).join("opencode"));
    }
    home_dir().map(|h| h.join(".local").join("state").join("opencode"))
}

/// Clear only auth-related tables in a SQLite DB using non-destructive
/// `DELETE FROM` + `PRAGMA wal_checkpoint(TRUNCATE)`. Never drops tables or
/// touches sessions/messages.
fn clear_auth_tables(db: &Path, removed: &mut Vec<String>) -> Result<()> {
    if !db.is_file() {
        return Ok(());
    }
    let conn = rusqlite::Connection::open(db).with_context(|| format!("opening {}", db.display()))?;
    let _ = conn.busy_timeout(Duration::from_secs(5));
    let mut cleared_any = false;
    for table in ["credential", "account", "account_state", "control_account"] {
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                [table],
                |row| row.get(0),
            )
            .unwrap_or(false);
        if exists {
            let deleted = conn
                .execute(&format!("DELETE FROM \"{table}\""), [])
                .with_context(|| format!("clearing {table} in {}", db.display()))?;
            if deleted > 0 {
                cleared_any = true;
                removed.push(format!("table:{table} ({deleted} row(s)) in {}", db.display()));
            }
        }
    }
    if cleared_any {
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }
    Ok(())
}

/// Reset the free-usage identity without restarting the app and without
/// touching workspace state: rotate the auth profile (old auth kept under
/// `profiles/<name>/`, fresh profile active), clear rows from the
/// credential/account tables (without dropping their schema) in both
/// `state_dir()` and OpenCode's real `~/.local/share/opencode` dir when
/// present, checkpoint the WAL, leave the `focuscode-auth-reset` marker,
/// then run the optional WARP hook. Sessions, messages, company state and
/// worktrees are never touched.
pub fn reset_auth() -> Result<ResetReport> {
    let state = state_dir();
    std::fs::create_dir_all(&state).with_context(|| format!("creating {}", state.display()))?;
    let (profile_from, profile_to, moved) = rotate_profile(&state)?;
    let mut report = ResetReport {
        removed: moved,
        profile_from,
        profile_to,
        warp: String::new(),
        warp_outcome: WarpOutcome::default(),
    };
    for db_name in ["opencode.db", "focuscode.db"] {
        clear_auth_tables(&state.join(db_name), &mut report.removed)?;
    }
    if let Some(oc_data) = opencode_data_dir() {
        let oc_auth = oc_data.join("auth.json");
        if oc_auth.is_file() {
            std::fs::remove_file(&oc_auth)
                .with_context(|| format!("removing {}", oc_auth.display()))?;
            report.removed.push(format!("file:{}", oc_auth.display()));
        }
        clear_auth_tables(&oc_data.join("opencode.db"), &mut report.removed)?;
    }
    std::fs::write(state.join("focuscode-auth-reset"), "reset\n")
        .with_context(|| format!("writing {}", state.join("focuscode-auth-reset").display()))?;
    if let Some(oc_state) = opencode_state_dir() {
        let _ = std::fs::create_dir_all(&oc_state);
        let _ = std::fs::write(oc_state.join("focuscode-auth-reset"), "reset\n");
    }
    // Optional WARP cycle last: identity first, then the exit IP. A skip
    // or failure is reported, never fatal.
    let warp = warp_hook();
    report.warp = warp.describe();
    if warp == WarpOutcome::Cycled {
        report.removed.push(format!("warp: {}", report.warp));
    }
    report.warp_outcome = warp;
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

/// True when `lower` is a transport, socket, firewall, DNS, TLS, timeout, or
/// non-limit HTTP auth/server error that must never trigger auto-reset.
fn is_non_limit_transport_or_http_error(lower: &str) -> bool {
    const NON_LIMIT: &[&str] = &[
        "os error 10013",
        "forbidden by its access permissions",
        "could not connect",
        "tunnel down",
        "endpoint unreachable",
        "no such host",
        "failed to lookup address",
        "dns error",
        "connection refused",
        "connection reset",
        "connection aborted",
        "network is unreachable",
        "host is unreachable",
        "broken pipe",
        "tls handshake",
        "certificate verify failed",
        "error sending request",
        "provider request to ",
        "timed out: no response within",
    ];
    if NON_LIMIT.iter().any(|needle| lower.contains(needle)) {
        return true;
    }
    let trimmed = lower.trim_start();
    for prefix in ["provider returned ", "http ", "[error: http "] {
        if let Some(after) = trimmed.strip_prefix(prefix) {
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(code) = digits.parse::<u16>() {
                if matches!(code, 401 | 403) || code >= 500 {
                    return true;
                }
            }
        }
    }
    false
}

/// True when `lower` contains standalone status code `429` (not part of a
/// longer number such as a port or request ID like `4290` or `1429`).
fn contains_status_429(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    bytes.windows(3).enumerate().any(|(i, w)| {
        w == b"429"
            && (i == 0 || !bytes[i - 1].is_ascii_digit())
            && (i + 3 == bytes.len() || !bytes[i + 3].is_ascii_digit())
    })
}

/// True when an error string is the provider's free-usage limit, the signal
/// auto-reset reacts to. Transport/socket/firewall/auth/5xx errors never match.
pub fn is_free_limit_error(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    if is_non_limit_transport_or_http_error(&lower) {
        return false;
    }
    ["provider.free-limit", "provider.go-limit", "free-limit", "free usage limit", "freeusagelimit"]
        .iter()
        .any(|needle| lower.contains(needle))
}

/// True when an error string is a usage-limit signal worth resetting the
/// identity for: the free-limit markers, a quota/usage-limit message, or
/// an HTTP 429 whose body names quota/usage/free limits. Transport, socket,
/// firewall, DNS, TLS, timeout, 401/403/5xx errors, and bare 429s do not count.
pub fn is_usage_limit_error(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    if is_non_limit_transport_or_http_error(&lower) {
        return false;
    }
    if is_free_limit_error(s) {
        return true;
    }
    if ["quota exceeded", "quota_exceeded", "usage limit", "usage_limit", "freeusagelimit"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return true;
    }
    contains_status_429(&lower) && ["quota", "usage", "free"].iter().any(|needle| lower.contains(needle))
}

/// Maximum number of automatic auth resets allowed in a single run.
/// Keeps genuine one-off glitches retryable without letting persistent
/// usage-limit errors loop forever.
pub const MAX_AUTO_RESETS: u32 = 2;

/// Auto-reset bookkeeping for one run. Capped at [`MAX_AUTO_RESETS`] so
/// repeated usage-limit errors fall back or surface cleanly.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoReset {
    pub attempts: u32,
}

impl AutoReset {
    pub fn new() -> Self {
        Self::default()
    }

    /// True when `error` is a usage-limit signal, auto-reset is on, and this
    /// run has not yet reached [`MAX_AUTO_RESETS`].
    pub fn should_reset(&mut self, error: &str) -> bool {
        if !autoreset_enabled() || !is_usage_limit_error(error) || self.attempts >= MAX_AUTO_RESETS {
            return false;
        }
        self.attempts += 1;
        true
    }
}

/// One auto-reset: rotate the auth profile + optional WARP cycle (see
/// [`reset_auth`]). Callers check [`ResetReport::removed`] /
/// [`ResetReport::warp_outcome`] and enforce [`MAX_AUTO_RESETS`] before
/// replaying.
pub fn perform_auto_reset() -> Result<ResetReport> {
    reset_auth()
}

/// One model from the live catalog.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct FreeModel {
    pub id: String,
    pub name: String,
    pub free: bool,
    /// Catalog provider the model came from (empty when the source shape
    /// carries none, e.g. an old cache file).
    #[serde(default)]
    pub provider: String,
}

fn cost_number(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        // v2 catalog: `cost.text.input = {"price": 0, "cache": {...}}`.
        Some(Value::Object(o)) => cost_number(o.get("price")),
        _ => None,
    }
}

/// `(input, output)` cost of a model object, from `cost` or `pricing`.
/// Handles the flat shape (`cost: {input: 0, output: 0}`) and the v2
/// nested shape (`cost: {text: {input: {price: 0}, output: {price: 0}}}`).
fn model_cost(obj: &Map<String, Value>) -> Option<(f64, f64)> {
    for key in ["cost", "pricing", "price"] {
        if let Some(c) = obj.get(key).and_then(Value::as_object) {
            let text = c.get("text").and_then(Value::as_object);
            let pick = |flat: &[&str]| {
                flat.iter()
                    .find_map(|k| cost_number(c.get(*k)))
                    .or_else(|| text.and_then(|t| flat.iter().find_map(|k| cost_number(t.get(*k)))))
            };
            let input = pick(&["input", "prompt", "input_cost"]);
            let output = pick(&["output", "completion", "output_cost"]);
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

fn push_model(
    out: &mut Vec<FreeModel>,
    seen: &mut HashMap<String, usize>,
    id: String,
    provider: Option<&str>,
    obj: &Map<String, Value>,
) {
    if id.trim().is_empty() {
        return;
    }
    // Chat models only: the v2 catalog also lists image/video/embedding
    // models, which a chat picker must not offer. No `type` = keep.
    if let Some(kind) = obj.get("type").and_then(Value::as_str) {
        if !matches!(kind.to_ascii_lowercase().as_str(), "chat" | "language" | "text" | "completion") {
            return;
        }
    }
    let name = obj
        .get("name")
        .or_else(|| obj.get("display_name"))
        .and_then(Value::as_str)
        .filter(|n| !n.trim().is_empty())
        .unwrap_or(&id)
        .to_string();
    let provider = obj
        .get("provider")
        .and_then(Value::as_str)
        .filter(|p| !p.trim().is_empty())
        .map(str::to_string)
        .or_else(|| provider.map(str::to_string))
        .unwrap_or_default();
    let free = obj.get("free").and_then(Value::as_bool).unwrap_or(false)
        || model_cost(obj).is_some_and(|(i, o)| i + o == 0.0)
        || looks_free(&id, &name);
    match seen.get(&id) {
        Some(&i) => {
            out[i].free |= free;
            if out[i].provider.is_empty() {
                out[i].provider = provider;
            }
        }
        None => {
            seen.insert(id.clone(), out.len());
            out.push(FreeModel { id, name, free, provider });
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
    /// A `{models: {id: {...}}}` map: keys are model ids.
    fn walk_models(v: &Value, provider: Option<&str>, out: &mut Vec<FreeModel>, seen: &mut HashMap<String, usize>) {
        match v {
            Value::Object(models) => {
                for (id, model) in models {
                    if let Value::Object(m) = model {
                        let full = match provider {
                            Some(p) if !id.contains('/') => format!("{p}/{id}"),
                            _ => id.clone(),
                        };
                        push_model(out, seen, full, provider, m);
                    }
                }
            }
            other => walk(other, provider, out, seen),
        }
    }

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
                        push_model(out, seen, full, provider, obj);
                        return;
                    }
                    // A provider object: `{id: "opencode", models: {...}}`.
                    // The live v2 catalog has this shape; the models map
                    // must be read as id -> model, not walked as a catalog
                    // (walking it finds nothing: entries have no children).
                    if has_children {
                        if let Some(models) = obj.get("models") {
                            walk_models(models, Some(id), out, seen);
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
                            if key == "models" && child.is_object() {
                                walk_models(child, provider, out, seen);
                                continue;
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

/// How long the disk cache is trusted before the catalog is refetched.
pub const CACHE_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

fn catalog_cache_path() -> PathBuf {
    state_dir().join("free-models.json")
}

fn read_catalog_cache(path: &Path) -> Option<Vec<FreeModel>> {
    let text = std::fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let models = parse_free_catalog(&v);
    (!models.is_empty()).then_some(models)
}

fn write_catalog_cache(path: &Path, models: &[FreeModel]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string(models) {
        let _ = std::fs::write(path, text);
    }
}

fn catalog_cache_fresh(path: &Path, max_age: Duration) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < max_age)
}

/// Free models first, catalog order kept inside each group (stable).
pub fn sort_free_first(models: &mut [FreeModel]) {
    models.sort_by_key(|m| !m.free);
}

/// The free models to offer from a parsed catalog: the inference
/// endpoint's own provider ([`FREE_PROVIDER`]) when it has free models —
/// other providers' free models are not served by that endpoint — else
/// every free model (shapes without provider info, old caches).
pub fn select_free_models(models: Vec<FreeModel>) -> Vec<FreeModel> {
    let own: Vec<FreeModel> = models.iter().filter(|m| m.free && m.provider == FREE_PROVIDER).cloned().collect();
    if !own.is_empty() {
        return own;
    }
    models.into_iter().filter(|m| m.free).collect()
}

/// The live model catalog, free models first: the models.opencode.ai
/// catalog cached on disk for 24h (`state/free-models.json`), refetched
/// when stale, the stale cache when offline. No cache and no network
/// means an empty list — the generic fallback; model names are never
/// hardcoded, and callers fall back to the endpoint's `/models` listing.
/// `FOCUSCODE_CATALOG_URL` overrides the catalog URL (mirror/tests).
pub async fn fetch_catalog() -> Vec<FreeModel> {
    let cache = catalog_cache_path();
    if catalog_cache_fresh(&cache, CACHE_MAX_AGE) {
        if let Some(mut models) = read_catalog_cache(&cache) {
            sort_free_first(&mut models);
            return models;
        }
    }
    let url = env_set("FOCUSCODE_CATALOG_URL").unwrap_or_else(|| CATALOG_URL.to_string());
    let fetched = async {
        let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().ok()?;
        let resp = client.get(&url).header("User-Agent", "habicode").send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let v: Value = resp.json().await.ok()?;
        let models = parse_free_catalog(&v);
        (!models.is_empty()).then_some(models)
    }
    .await;
    if let Some(mut models) = fetched {
        write_catalog_cache(&cache, &models);
        sort_free_first(&mut models);
        return models;
    }
    // Offline: stale cache beats nothing; no cache is the empty fallback.
    let mut models = read_catalog_cache(&cache).unwrap_or_default();
    sort_free_first(&mut models);
    models
}

/// The free models to offer (see [`fetch_catalog`] + [`select_free_models`]).
/// Empty when free models are disabled with `OPENCODE_DISABLE_FREE_MODELS`
/// / `FOCUSCODE_DISABLE_FREE_MODELS`, or when offline with no cache.
pub async fn fetch_free_models() -> Vec<FreeModel> {
    if env_flag(&["OPENCODE_DISABLE_FREE_MODELS", "FOCUSCODE_DISABLE_FREE_MODELS"]) {
        return Vec::new();
    }
    select_free_models(fetch_catalog().await)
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

/// Free Perplexity decider on OpenRouter (key: `$OPENROUTER_API_KEY` only).
pub const DECIDER_MODEL: &str = "perplexity/pplx-decider-v1.3:free";
/// A decider pick under this probability is treated as "none".
pub const DECIDER_THRESHOLD: f64 = 0.5;
/// Skill-index cap in the system prompt, in characters (~2k tokens).
/// Enforced by `crate::skills::skill_index`; re-exported for the UI/tests.
pub const SKILL_CATALOG_MAX_CHARS: usize = crate::skills::SKILL_INDEX_MAX_CHARS;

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
                .filter(|(_, prob)| *prob >= DECIDER_THRESHOLD)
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
    if probability.is_some_and(|p| p < DECIDER_THRESHOLD) {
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
        "model": DECIDER_MODEL,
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
        fn set_str(vars: &[(&'static str, Option<&str>)]) -> Self {
            let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let saved = vars
                .iter()
                .map(|(name, value)| {
                    let old = std::env::var(name).ok();
                    match value {
                        Some(v) => std::env::set_var(name, v),
                        None => std::env::remove_var(name),
                    }
                    (*name, old)
                })
                .collect();
            Self { saved, _lock: lock }
        }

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
        let _env = EnvGuard::set(&[
            ("FOCUSCODE_CONFIG_DIR", &config),
            ("FOCUSCODE_STATE_DIR", &state),
            ("FOCUSCODE_DISABLE_WARP", &root),
        ]);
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
        assert_eq!(tables, ["account", "credential", "message", "session"], "auth table schemas kept");
        let creds: i64 = conn.query_row("SELECT COUNT(*) FROM credential", [], |r| r.get(0)).unwrap();
        let accounts: i64 = conn.query_row("SELECT COUNT(*) FROM account", [], |r| r.get(0)).unwrap();
        assert_eq!((creds, accounts), (0, 0), "auth rows cleared");
        let sessions: i64 = conn.query_row("SELECT COUNT(*) FROM session", [], |r| r.get(0)).unwrap();
        let messages: i64 = conn.query_row("SELECT COUNT(*) FROM message", [], |r| r.get(0)).unwrap();
        assert_eq!((sessions, messages), (1, 1), "history kept");
        // Resetting again with nothing left and WARP disabled reports a no-op.
        let second = reset_auth().unwrap();
        assert!(second.removed.is_empty(), "expected no-op reset, got {second:?}");
        assert!(!matches!(second.warp_outcome, WarpOutcome::Cycled), "warp disabled: {second:?}");
        assert!(!second.made_change(), "second reset must report no change");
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
        assert!(is_free_limit_error(r#"{"error":{"type":"FreeUsageLimitError"}}"#));
        assert!(is_usage_limit_error("HTTP 429: quota exceeded for this account"));
        assert!(is_usage_limit_error("provider returned 429 Too Many Requests: free-models-per-day"));
        assert!(is_usage_limit_error(
            "provider.free-limit: the free usage limit is reached (provider returned 429 Too Many Requests: FreeUsageLimitError) — run /reset"
        ));
        assert!(!is_free_limit_error("rate limit exceeded"));
        assert!(!is_free_limit_error("invalid api key"));
        // Socket / firewall / connection / DNS / TLS / timeout errors must NEVER trigger auto-reset.
        let socket_err = "provider request to https://opencode.ai/inference/openai/v1/chat/completions failed: \
            could not connect: An attempt was made to access a socket in a way forbidden by its access permissions. (os error 10013) \
            (tunnel down or endpoint unreachable — check the base URL / heartbeat in the header)";
        assert!(!is_free_limit_error(socket_err));
        assert!(!is_usage_limit_error(socket_err));
        assert!(!is_usage_limit_error("os error 10013"));
        assert!(!is_usage_limit_error("could not connect: Connection refused"));
        assert!(!is_usage_limit_error("tunnel down or endpoint unreachable"));
        assert!(!is_usage_limit_error("provider request to https://example.com:4290/free failed: could not connect"));
        assert!(!is_usage_limit_error("provider request to https://opencode.ai/inference/openai/v1/chat/completions timed out: no response within 60s"));
        assert!(!is_usage_limit_error("failed to lookup address information: No such host is known"));
        assert!(!is_usage_limit_error("tls handshake eof"));
        // Auth and 5xx errors must NEVER trigger auto-reset even if body mentions free/quota/usage.
        assert!(!is_free_limit_error("provider returned 401 Unauthorized: free usage limit"));
        assert!(!is_usage_limit_error("provider returned 401 Unauthorized: free usage limit"));
        assert!(!is_free_limit_error("provider returned 403 Forbidden: free-limit"));
        assert!(!is_usage_limit_error("provider returned 403 Forbidden: quota exceeded"));
        assert!(!is_free_limit_error("provider returned 500 Internal Server Error: FreeUsageLimitError"));
        assert!(!is_usage_limit_error("provider returned 503 Service Unavailable: free tier quota exceeded"));
        assert!(!is_usage_limit_error("[Error: HTTP 401 Unauthorized: free-limit]"));
        assert!(!is_usage_limit_error("[Error: HTTP 502 Bad Gateway: quota exceeded]"));
        // Non-standalone 429 must not match.
        assert!(!is_usage_limit_error("request id 4290 for free model failed"));
        assert!(!is_usage_limit_error("port 1429 free tier error"));
    }

    #[test]
    fn catalog_shapes_parse_with_free_flags() {
        let data = json!({"data": [
            {"id": "opencode/model-a-free", "name": "Model A Free", "cost": {"input": 0, "output": 0}},
            {"id": "opencode/paid", "name": "Paid", "cost": {"input": 1.5, "output": 2}},
            {"id": "opencode/zero", "name": "Zero", "cost": {"input": 0, "output": 0}}
        ]});
        let models = parse_free_catalog(&data);
        assert_eq!(models.len(), 3);
        assert!(models[0].free && !models[1].free && models[2].free);

        let map = json!({"models": {
            "model-b-free": {"name": "Model B Free", "cost": {"input": 0.1, "output": 0.1}},
            "big": {"name": "Big", "cost": {"input": 3, "output": 4}}
        }});
        let models = parse_free_catalog(&map);
        assert_eq!(models.len(), 2);
        assert!(models.iter().find(|m| m.id == "model-b-free").unwrap().free, "free in the id counts");
        assert!(!models.iter().find(|m| m.id == "big").unwrap().free);

        let nested = json!({"providers": {"opencode": {"models": {
            "model-c-free": {"name": "Model C Free", "cost": {"input": 0, "output": 0}}
        }}}});
        let models = parse_free_catalog(&nested);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "opencode/model-c-free", "provider prefix added");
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

    #[test]
    fn catalog_v2_shape_free_first_and_provider_selection() {
        // The live models.opencode.ai v2 shape: bare provider map, nested
        // `cost.text.input.price`, `type` on every model.
        let v = json!({
            "other": {"id": "other", "name": "Other", "models": {
                "theirs-free": {"id": "theirs-free", "type": "chat", "name": "Theirs Free",
                    "cost": {"text": {"input": {"price": 0}, "output": {"price": 0}}}}
            }},
            "opencode": {"id": "opencode", "name": "OpenCode", "models": {
                "paid-one": {"id": "paid-one", "type": "chat", "name": "Paid One",
                    "cost": {"text": {"input": {"price": 1.0}, "output": {"price": 2.0}}}},
                "zero-cost": {"id": "zero-cost", "type": "chat", "name": "Zero Cost",
                    "cost": {"text": {"input": {"price": 0}, "output": {"price": 0}}}},
                "picture-free": {"id": "picture-free", "type": "image", "name": "Picture Free",
                    "cost": {"image": {"output": {"price": 0}}}}
            }}
        });
        let mut models = parse_free_catalog(&v);
        assert_eq!(models.len(), 3, "image model excluded: {models:?}");
        sort_free_first(&mut models);
        assert!(models[0].free && models[1].free && !models[2].free, "free first: {models:?}");
        assert_eq!(models[2].id, "opencode/paid-one");
        // Zero nested cost counts as free even without "free" in the name.
        assert!(models.iter().find(|m| m.id == "opencode/zero-cost").unwrap().free);
        // Selection: only the inference endpoint's provider, not "other".
        let free = select_free_models(models);
        assert_eq!(free.len(), 1);
        assert_eq!(free[0].id, "opencode/zero-cost");
        assert_eq!(free[0].provider, "opencode");
    }

    #[test]
    fn catalog_cache_roundtrip_and_freshness() {
        let root = tmp("cache");
        let cache = root.join("free-models.json");
        assert!(read_catalog_cache(&cache).is_none());
        assert!(!catalog_cache_fresh(&cache, CACHE_MAX_AGE));
        let models = vec![
            FreeModel { id: "opencode/a-free".into(), name: "A".into(), free: true, provider: "opencode".into() },
            FreeModel { id: "opencode/b".into(), name: "B".into(), free: false, provider: "opencode".into() },
        ];
        write_catalog_cache(&cache, &models);
        assert_eq!(read_catalog_cache(&cache).unwrap(), models);
        assert!(catalog_cache_fresh(&cache, CACHE_MAX_AGE), "just written = fresh");
        assert!(!catalog_cache_fresh(&cache, Duration::ZERO), "zero max age = stale");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn catalog_offline_without_cache_is_empty_not_hardcoded() {
        let root = tmp("offline");
        let state = root.join("state");
        let _env = EnvGuard::set_str(&[
            ("FOCUSCODE_STATE_DIR", Some(state.to_str().unwrap())),
            ("FOCUSCODE_CATALOG_URL", Some("http://127.0.0.1:1/catalog.json")),
            ("FOCUSCODE_DISABLE_FREE_MODELS", None),
            ("OPENCODE_DISABLE_FREE_MODELS", None),
        ]);
        assert!(fetch_catalog().await.is_empty(), "generic fallback: no invented models");
        assert!(fetch_free_models().await.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reset_rotates_profile_and_never_touches_workspace_state() {
        let root = tmp("isolation");
        let config = root.join("config");
        let state = root.join("state");
        let _env = EnvGuard::set(&[
            ("FOCUSCODE_CONFIG_DIR", &config),
            ("FOCUSCODE_STATE_DIR", &state),
            ("FOCUSCODE_DISABLE_WARP", &root),
        ]);
        // Workspace-ish state that must survive byte for byte.
        for dir in ["sessions", "company", "worktrees"] {
            std::fs::create_dir_all(state.join(dir)).unwrap();
            std::fs::write(state.join(dir).join("keep.txt"), format!("{dir}-data")).unwrap();
        }
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(state.join("auth.json"), "{\"token\":1}").unwrap();
        std::fs::write(config.join("account-token"), "t1").unwrap();

        let report = reset_auth().unwrap();
        assert_eq!(report.profile_from, "default");
        assert_eq!(report.profile_to, "profile-1");
        assert_eq!(active_profile(), "profile-1");
        assert!(!state.join("auth.json").exists(), "active auth rotated out");
        assert_eq!(
            std::fs::read_to_string(state.join("profiles/default/auth.json")).unwrap(),
            "{\"token\":1}",
            "old profile kept for swap-back"
        );
        assert!(report.warp.contains("skipped"), "warp disabled: {}", report.warp);

        // Second reset rotates again (new auth lands in profile-1).
        std::fs::write(state.join("auth.json"), "{\"token\":2}").unwrap();
        let report = reset_auth().unwrap();
        assert_eq!((report.profile_from.as_str(), report.profile_to.as_str()), ("profile-1", "profile-2"));
        assert_eq!(std::fs::read_to_string(state.join("profiles/profile-1/auth.json")).unwrap(), "{\"token\":2}");

        for dir in ["sessions", "company", "worktrees"] {
            assert_eq!(
                std::fs::read_to_string(state.join(dir).join("keep.txt")).unwrap(),
                format!("{dir}-data"),
                "{dir} untouched"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rotate_profile_is_serialized_across_threads() {
        let root = tmp("rotate-conc");
        let config = root.join("config");
        let state = root.join("state");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        let _env = EnvGuard::set(&[("FOCUSCODE_CONFIG_DIR", &config), ("FOCUSCODE_STATE_DIR", &state)]);
        let threads = 8;
        let per_thread = 10;
        let mut handles = Vec::new();
        for _ in 0..threads {
            let state = state.clone();
            handles.push(std::thread::spawn(move || {
                let mut seen = Vec::with_capacity(per_thread);
                for _ in 0..per_thread {
                    let (_from, to, _moved) = rotate_profile(&state).unwrap();
                    seen.push(to);
                }
                seen
            }));
        }
        let mut all_to = Vec::new();
        for h in handles {
            all_to.extend(h.join().unwrap());
        }
        all_to.sort();
        all_to.dedup();
        let expected = threads * per_thread;
        assert_eq!(all_to.len(), expected, "no duplicate or lost profile increments");
        assert_eq!(active_profile_in(&state), format!("profile-{expected}"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn autoreset_caps_attempts_and_only_fires_on_usage_limits() {
        let root = tmp("cap");
        let _env = EnvGuard::set(&[("FOCUSCODE_STATE_DIR", &root.join("state"))]);
        let mut auto = AutoReset::new();
        // Non-limit errors never trigger auto-reset or consume attempts.
        assert!(!auto.should_reset("HTTP 429: slow down, retry later"), "bare burst 429");
        assert!(!auto.should_reset("401 invalid api key"));
        assert!(!auto.should_reset("400 bad request"));
        assert_eq!(auto.attempts, 0);
        // Usage-limit errors reset up to MAX_AUTO_RESETS times, then stop.
        for i in 0..MAX_AUTO_RESETS {
            assert!(
                auto.should_reset("provider.free-limit: free usage limit reached"),
                "attempt {} should be allowed",
                i + 1
            );
        }
        assert_eq!(auto.attempts, MAX_AUTO_RESETS);
        assert!(
            !auto.should_reset("provider.free-limit: free usage limit reached"),
            "capped after MAX_AUTO_RESETS"
        );
        assert!(!auto.should_reset("HTTP 429: quota exceeded for this account"));
        assert_eq!(auto.attempts, MAX_AUTO_RESETS);
        // Switching auto-reset off still wins even on a fresh tracker.
        let mut fresh = AutoReset::new();
        set_autoreset(false).unwrap();
        assert!(!fresh.should_reset("provider.free-limit"), "switched off wins");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn warp_hook_cycles_skips_missing_and_times_out() {
        use std::os::unix::fs::PermissionsExt;
        let root = tmp("warp");
        let log = root.join("warp.log");
        let script = root.join("fake-warp");
        std::fs::write(&script, format!("#!/bin/sh\necho \"$1\" >> {}\n", log.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        {
            let _env = EnvGuard::set_str(&[
                ("FOCUSCODE_WARP_CMD", Some(script.to_str().unwrap())),
                ("FOCUSCODE_DISABLE_WARP", None),
            ]);
            assert_eq!(warp_hook(), WarpOutcome::Cycled);
            assert_eq!(std::fs::read_to_string(&log).unwrap(), "disconnect\nconnect\n");
        }
        {
            let _env = EnvGuard::set_str(&[
                ("FOCUSCODE_WARP_CMD", Some("/nonexistent/warp-cli")),
                ("FOCUSCODE_DISABLE_WARP", None),
            ]);
            assert!(matches!(warp_hook(), WarpOutcome::Skipped(_)), "missing warp-cli skips gracefully");
        }
        let slow = root.join("slow-warp");
        std::fs::write(&slow, "#!/bin/sh\nsleep 5\n").unwrap();
        std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();
        {
            let _env = EnvGuard::set_str(&[
                ("FOCUSCODE_WARP_CMD", Some(slow.to_str().unwrap())),
                ("FOCUSCODE_WARP_TIMEOUT_MS", Some("100")),
                ("FOCUSCODE_DISABLE_WARP", None),
            ]);
            let started = std::time::Instant::now();
            assert!(matches!(warp_hook(), WarpOutcome::Failed(_)), "timeout is a soft failure");
            assert!(started.elapsed() < Duration::from_secs(2), "strict timeout honoured");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn skill_catalog_index_is_capped_near_2k_tokens() {
        // The 146k-context bug: thousands of installed skills must not
        // flood the prompt. Cap is ~8k chars (~2k tokens).
        assert_eq!(SKILL_CATALOG_MAX_CHARS, 8_000);
        let many: Vec<crate::skills::Doc> = (0..2_000)
            .map(|i| doc(&format!("skill-{i}"), "Does a useful thing with a fairly long description"))
            .collect();
        let index = crate::skills::skill_index(&many);
        assert!(index.chars().count() <= SKILL_CATALOG_MAX_CHARS, "{} chars", index.chars().count());
        assert!(index.contains("more skills omitted"), "omitted count shown");
    }

    #[tokio::test]
    async fn decider_is_off_without_openrouter_key() {
        let _env = EnvGuard::set_str(&[("OPENROUTER_API_KEY", None)]);
        assert_eq!(decider_pick("fix the rust tests", &["rust-testing".to_string()]).await, None);
    }
}
