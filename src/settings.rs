//! Settings the desktop app saves: the provider (address, model, thinking
//! effort) into the user config file, and the API key apart from it — on
//! Windows encrypted with DPAPI for the signed-in user, so it is not in a
//! plain text file and no other Windows account can read it.

use anyhow::{anyhow, Context, Result};
use std::path::PathBuf;

/// Where the saved API key lives.
fn key_path() -> PathBuf {
    crate::config::default_state_dir().join("api_key.bin")
}

/// First line of a saved key that names the origin it belongs to; the
/// origin and the key follow on their own lines.
const BOUND_KEY_TAG: &str = "habi-key-v2";

/// First line of the keyring: one `origin<TAB>key` line per provider.
///
/// Seen 2026-11-14: the store held ONE key. Switching the provider in
/// Settings (OpenRouter, then inference.dahl.global) without pasting a key
/// again left only the OpenRouter key, which is never sent to another host,
/// so every request to dahl went out without a key ("401 Missing API
/// token") while the page looked saved. Each provider now keeps its own.
const KEYRING_TAG: &str = "habi-keys-v3";

/// The API keys saved from the Settings page, with the provider origin each
/// was saved for (`config::key_origin`). `None` for the origin = a key saved
/// before keys were bound to an address.
pub fn load_api_keys() -> Vec<(String, Option<String>)> {
    let Some(plain) =
        std::fs::read(key_path()).ok().and_then(|b| unprotect(&b).ok()).and_then(|p| String::from_utf8(p).ok())
    else {
        return Vec::new();
    };
    parse_keyring(&plain)
}

fn parse_keyring(plain: &str) -> Vec<(String, Option<String>)> {
    let mut lines = plain.lines();
    if lines.next() == Some(KEYRING_TAG) {
        return lines
            .filter_map(|l| l.split_once('\t'))
            .map(|(o, k)| (k.trim().to_string(), Some(o.trim().to_string())))
            .filter(|(k, _)| !k.is_empty())
            .collect();
    }
    let (key, origin) = parse_saved_key(plain);
    if key.is_empty() {
        Vec::new()
    } else {
        vec![(key, origin)]
    }
}

/// The keyring with `key` set for `origin` (empty `key` = removed); the
/// other providers' keys stay. An old unbound key is kept under `fallback`.
fn merged_keyring(old: Vec<(String, Option<String>)>, origin: &str, key: &str, fallback: &str) -> String {
    let mut keys: Vec<(String, String)> = old
        .into_iter()
        .map(|(k, o)| (o.unwrap_or_else(|| fallback.to_string()), k))
        .filter(|(o, _)| o != origin)
        .collect();
    if !key.trim().is_empty() {
        keys.push((origin.to_string(), key.trim().to_string()));
    }
    let mut out = String::from(KEYRING_TAG);
    for (o, k) in keys {
        out.push_str(&format!("\n{o}\t{k}"));
    }
    out
}

fn parse_saved_key(plain: &str) -> (String, Option<String>) {
    let mut lines = plain.lines();
    if lines.next() == Some(BOUND_KEY_TAG) {
        let origin = lines.next().unwrap_or("").trim().to_string();
        let key = lines.next().unwrap_or("").trim().to_string();
        return (key, Some(origin));
    }
    (plain.trim().to_string(), None)
}

/// The single-key store written before the keyring (read by tests that
/// check old stores still open).
#[cfg(test)]
fn bound_key_text(key: &str, base_url: &str) -> String {
    format!("{BOUND_KEY_TAG}\n{}\n{}", crate::config::key_origin(base_url), key.trim())
}

/// Save (or, with an empty key, remove) the API key for `base_url`'s
/// provider: it is only ever sent there. The keys of other providers stay.
pub fn save_api_key(key: &str, base_url: &str) -> Result<()> {
    let path = key_path();
    let origin = crate::config::key_origin(base_url);
    let text = merged_keyring(load_api_keys(), &origin, key, &origin);
    if text == KEYRING_TAG {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let sealed = protect(text.as_bytes())?;
    std::fs::write(&path, sealed).with_context(|| format!("writing {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Write the provider fields into the user config file (`[provider]`),
/// keeping every other setting. The old file is kept as `config.toml.bak`.
/// `reasoning_effort` "" removes the setting.
pub fn save_provider(base_url: &str, model: &str, reasoning_effort: &str) -> Result<PathBuf> {
    let path = crate::config::default_config_path();
    // A key written in the file is moved into the keyring (for the address
    // it was written for) before the file loses it: saving the provider
    // used to delete it, and a working key was gone after the next restart.
    if let Some((old_base, key)) = std::fs::read_to_string(&path).ok().and_then(|t| plain_key_in(&t)) {
        save_api_key(&key, &old_base)?;
    }
    save_provider_to(&path, base_url, model, reasoning_effort)?;
    Ok(path)
}

/// `[provider] api_key` written in a config file, with that file's
/// `base_url` (the provider it is for).
fn plain_key_in(text: &str) -> Option<(String, String)> {
    let table: toml::Table = text.parse().ok()?;
    let p = table.get("provider")?.as_table()?;
    let key = p.get("api_key")?.as_str()?.trim().to_string();
    let base = p.get("base_url").and_then(|b| b.as_str()).unwrap_or("").trim().to_string();
    (!key.is_empty() && !base.is_empty()).then_some((base, key))
}

/// Keep the old config as `config.toml.bak`, minus any `api_key` line: the
/// key belongs in the encrypted store, and a plaintext copy left in the
/// backup defeated it (Settings moves the key out of config.toml).
fn write_backup(path: &std::path::Path, text: &str) {
    let redacted: Vec<&str> = text
        .lines()
        .map(|line| match line.trim_start().strip_prefix("api_key") {
            Some(rest) if rest.trim_start().starts_with('=') => "# api_key = (left out of this backup)",
            _ => line,
        })
        .collect();
    let _ = std::fs::write(path.with_extension("toml.bak"), redacted.join("\n") + "\n");
}

fn save_provider_to(path: &std::path::Path, base_url: &str, model: &str, reasoning_effort: &str) -> Result<()> {
    let path = path.to_path_buf();
    let mut table: toml::Table = match std::fs::read_to_string(&path) {
        Ok(text) => {
            write_backup(&path, &text);
            text.parse().with_context(|| format!("{} is not valid TOML; fix it or delete it first", path.display()))?
        }
        Err(_) => toml::Table::new(),
    };
    let provider = table
        .entry("provider")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or_else(|| anyhow!("[provider] in {} is not a table", path.display()))?;
    provider.insert("base_url".into(), toml::Value::String(base_url.trim().to_string()));
    provider.insert("model".into(), toml::Value::String(model.trim().to_string()));
    match reasoning_effort.trim() {
        "" => {
            provider.remove("reasoning_effort");
        }
        e => {
            provider.insert("reasoning_effort".into(), toml::Value::String(e.to_string()));
        }
    }
    // The key belongs in the encrypted store, not in this file.
    provider.remove("api_key");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, toml::to_string_pretty(&table)?).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// Write the user's own prompt into the config file (`[agent]`): `main`
/// as `system_prompt` (replaces Habi's base instructions), `extra` as
/// `extra_prompt` (added after them). `None` removes the setting.
pub fn save_user_prompt(main: Option<&str>, extra: Option<&str>) -> Result<PathBuf> {
    let path = crate::config::default_config_path();
    save_user_prompt_to(&path, main, extra)?;
    Ok(path)
}

fn save_user_prompt_to(path: &std::path::Path, main: Option<&str>, extra: Option<&str>) -> Result<()> {
    let mut table: toml::Table = match std::fs::read_to_string(path) {
        Ok(text) => {
            write_backup(path, &text);
            text.parse().with_context(|| format!("{} is not valid TOML; fix it or delete it first", path.display()))?
        }
        Err(_) => toml::Table::new(),
    };
    let agent = table
        .entry("agent")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or_else(|| anyhow!("[agent] in {} is not a table", path.display()))?;
    for (key, value) in [("system_prompt", main), ("extra_prompt", extra)] {
        match value {
            Some(v) => {
                agent.insert(key.into(), toml::Value::String(v.to_string()));
            }
            None => {
                agent.remove(key);
            }
        }
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, toml::to_string_pretty(&table)?).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// Write `provider.temperature` into the config file, keeping every other
/// setting (old file kept as `config.toml.bak`). `None` removes the key:
/// the model's default, nothing sent.
pub fn save_temperature(t: Option<f32>) -> Result<PathBuf> {
    let path = crate::config::default_config_path();
    save_temperature_to(&path, t)?;
    Ok(path)
}

fn save_temperature_to(path: &std::path::Path, t: Option<f32>) -> Result<()> {
    let mut table: toml::Table = match std::fs::read_to_string(path) {
        Ok(text) => {
            write_backup(path, &text);
            text.parse().with_context(|| format!("{} is not valid TOML; fix it or delete it first", path.display()))?
        }
        Err(_) => toml::Table::new(),
    };
    let provider = table
        .entry("provider")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or_else(|| anyhow!("[provider] in {} is not a table", path.display()))?;
    match t {
        // Rounded so 0.2 is written as 0.2, not 0.20000000298023224.
        Some(t) => {
            provider.insert("temperature".into(), toml::Value::Float((t as f64 * 100.0).round() / 100.0));
        }
        None => {
            provider.remove("temperature");
        }
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, toml::to_string_pretty(&table)?).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

#[cfg(all(windows, feature = "gui"))]
fn protect(data: &[u8]) -> Result<Vec<u8>> {
    dpapi(data, true)
}

#[cfg(all(windows, feature = "gui"))]
fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    dpapi(data, false)
}

/// DPAPI round trip for the current Windows user.
#[cfg(all(windows, feature = "gui"))]
fn dpapi(data: &[u8], seal: bool) -> Result<Vec<u8>> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` points at `data` for the call; Windows allocates
    // `output`, which is copied and then freed with LocalFree as documented.
    unsafe {
        if seal {
            CryptProtectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        }
        .map_err(|e| anyhow!("Windows could not {} the key: {e}", if seal { "encrypt" } else { "decrypt" }))?;
        let out = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(output.pbData as *mut _)));
        Ok(out)
    }
}

/// Without DPAPI the key is stored as is, readable only by this user (0600).
#[cfg(not(all(windows, feature = "gui")))]
fn protect(data: &[u8]) -> Result<Vec<u8>> {
    Ok(data.to_vec())
}

#[cfg(not(all(windows, feature = "gui")))]
fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    Ok(data.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_users_prompt_is_saved_in_one_place_and_keeps_other_settings() {
        let dir = std::env::temp_dir().join(format!("ocrs-prompt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "[provider]\nmodel = \"m\"\n[agent]\nmax_steps = 7\n").unwrap();
        let read = || std::fs::read_to_string(&path).unwrap().parse::<toml::Table>().unwrap();
        save_user_prompt_to(&path, Some("You are Habi.\nAnswer briefly."), None).unwrap();
        let t = read();
        assert_eq!(
            t["agent"]["system_prompt"].as_str(),
            Some("You are Habi.\nAnswer briefly."),
            "multi-line text survives"
        );
        assert!(t["agent"].get("extra_prompt").is_none());
        assert_eq!(t["agent"]["max_steps"].as_integer(), Some(7), "other settings stay");
        assert_eq!(t["provider"]["model"].as_str(), Some("m"));
        save_user_prompt_to(&path, None, Some("Always reply in Urdu.")).unwrap();
        let t = read();
        assert!(t["agent"].get("system_prompt").is_none(), "switching mode moves it");
        assert_eq!(t["agent"]["extra_prompt"].as_str(), Some("Always reply in Urdu."));
        save_user_prompt_to(&path, None, None).unwrap();
        assert!(read()["agent"].get("extra_prompt").is_none(), "empty clears it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_backup_never_keeps_the_api_key() {
        let dir = std::env::temp_dir().join(format!("ocrs-bak-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "# mine\n[provider]\napi_key = \"sk-secret\"\nmodel = \"m\"\n").unwrap();
        save_provider_to(&path, "https://x", "m2", "").unwrap();
        let bak = std::fs::read_to_string(path.with_extension("toml.bak")).unwrap();
        assert!(!bak.contains("sk-secret"), "{bak}");
        assert!(bak.contains("# mine") && bak.contains("model = \"m\""), "the rest is kept: {bak}");
        assert!(!std::fs::read_to_string(&path).unwrap().contains("sk-secret"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn temperature_is_saved_and_removed_keeping_other_settings() {
        let dir = std::env::temp_dir().join(format!("ocrs-temp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "[provider]\nmodel = \"m\"\n[agent]\nmax_steps = 7\n").unwrap();
        let load = || toml::from_str::<crate::config::Config>(&std::fs::read_to_string(&path).unwrap()).unwrap();
        save_temperature_to(&path, Some(0.2)).unwrap();
        let cfg = load();
        assert_eq!(cfg.provider.temperature, Some(0.2));
        assert!(std::fs::read_to_string(&path).unwrap().contains("temperature = 0.2\n"), "written rounded");
        assert_eq!(cfg.provider.model, "m", "other settings stay");
        assert_eq!(cfg.agent.max_steps, 7);
        assert!(path.with_extension("toml.bak").is_file());
        save_temperature_to(&path, None).unwrap();
        assert_eq!(load().provider.temperature, None, "None removes the key");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_the_provider_keeps_other_settings_and_drops_a_plain_key() {
        let dir = std::env::temp_dir().join(format!("ocrs-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "[provider]
model = \"old\"
api_key = \"plain\"

[agent]
max_steps = 7
",
        )
        .unwrap();
        save_provider_to(&path, "https://openrouter.ai/api/v1", "qwen/qwen3-coder:free", "low").unwrap();
        let cfg: crate::config::Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(cfg.provider.model, "qwen/qwen3-coder:free");
        assert_eq!(cfg.provider.reasoning_effort.as_deref(), Some("low"));
        assert_eq!(cfg.provider.api_key, "", "the key never stays in the file");
        assert_eq!(cfg.agent.max_steps, 7, "other settings are kept");
        assert!(path.with_extension("toml.bak").is_file());
        save_provider_to(&path, "https://openrouter.ai/api/v1", "m", "").unwrap();
        let cfg: crate::config::Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(cfg.provider.reasoning_effort, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sealed_key_opens_again_and_is_not_plain_text() {
        let sealed = protect(b"sk-or-secret").unwrap();
        assert_eq!(unprotect(&sealed).unwrap(), b"sk-or-secret");
        #[cfg(all(windows, feature = "gui"))]
        assert!(!sealed.windows(6).any(|w| w == b"secret"), "DPAPI output does not contain the key");
    }

    /// Seen 2026-11-14: saving dahl's address dropped the only key that
    /// worked. Each provider keeps its own key now, and old stores still read.
    #[test]
    fn every_provider_keeps_its_own_key() {
        let or = "https://openrouter.ai";
        let dahl = "https://inference.dahl.global";
        let one = merged_keyring(Vec::new(), or, "sk-or", or);
        let two = merged_keyring(parse_keyring(&one), dahl, "dk-1", dahl);
        let keys = parse_keyring(&two);
        assert!(keys.contains(&("sk-or".into(), Some(or.into()))), "{keys:?}");
        assert!(keys.contains(&("dk-1".into(), Some(dahl.into()))), "{keys:?}");
        // A new key for one provider replaces only that one.
        let three = parse_keyring(&merged_keyring(keys, dahl, "dk-2", dahl));
        assert_eq!(three.len(), 2);
        assert!(three.contains(&("dk-2".into(), Some(dahl.into()))));
        // An empty key removes that provider's key only.
        let four = parse_keyring(&merged_keyring(three, dahl, "", dahl));
        assert_eq!(four, vec![("sk-or".to_string(), Some(or.to_string()))]);
        // The single-key store from before still reads, and is kept on merge.
        let v2 = bound_key_text("sk-old", "https://openrouter.ai/api/v1");
        assert_eq!(parse_keyring(&v2), vec![("sk-old".to_string(), Some(or.to_string()))]);
        let merged = parse_keyring(&merged_keyring(parse_keyring(&v2), dahl, "dk", dahl));
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn a_key_in_the_file_is_found_with_its_provider() {
        let text = "[provider]\nbase_url = \"https://inference.dahl.global/v1\"\napi_key = \"dk-plain\"\n";
        assert_eq!(plain_key_in(text), Some(("https://inference.dahl.global/v1".into(), "dk-plain".into())));
        assert_eq!(plain_key_in("[provider]\nmodel = \"m\"\n"), None);
    }

    #[test]
    fn a_saved_key_remembers_its_origin_and_old_keys_still_read() {
        let text = bound_key_text(" sk-1 ", "https://OpenRouter.ai/api/v1/");
        assert_eq!(parse_saved_key(&text), ("sk-1".into(), Some("https://openrouter.ai".into())));
        assert_eq!(parse_saved_key("sk-old\n"), ("sk-old".into(), None), "a key saved before binding");
    }
}
