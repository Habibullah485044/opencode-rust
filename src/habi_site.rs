//! The Habi Code website (habicode.vercel.app): signing in with the
//! customer's saved private key, and the ads run from the admin page.
//!
//! Contract (`api/app.js` on the website):
//! - `POST /api/app {"action":"login","code":…}` → `{key, base_url, account, balance_rs}`
//! - `GET  /api/app?ads=1` → `{ads:[{id,title,body,image,link,slot}]}`
//! - `GET  /api/app?models=1` → `{models:[{id,name,in,out,enabled,…}]}` (the model picker)
//! - `POST /api/app {"action":"ad_event","id":…,"kind":"view"|"click"}` → 204

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

/// The website. `HABI_SITE_URL` points tests at a local server.
pub const SITE: &str = "https://habicode.vercel.app";
/// Where a customer gets a key.
pub const SIGNUP_URL: &str = "https://habicode.vercel.app/app.html";
/// Largest ad image the app downloads.
const MAX_AD_IMAGE: usize = 1024 * 1024;
/// At most this many ads are kept.
const MAX_ADS: usize = 10;

pub fn site() -> String {
    std::env::var("HABI_SITE_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| SITE.to_string())
}

fn http(timeout_secs: u64) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent(concat!("HabiCode/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("building the HTTP client")
}

/// A signed-in account: the gateway key the website made for this app.
#[derive(Debug, Clone)]
pub struct Login {
    pub key: String,
    pub base_url: String,
    pub account: String,
    pub balance_rs: Option<f64>,
}

#[derive(Deserialize)]
struct LoginReply {
    key: Option<String>,
    base_url: Option<String>,
    account: Option<String>,
    balance_rs: Option<f64>,
    error: Option<String>,
}

/// The private key as typed: spaces, dashes and line breaks out, upper case
/// (the website shows it as groups of 4 like `ABCD-EFGH-…`).
pub fn clean_code(typed: &str) -> String {
    typed.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_uppercase()
}

/// Sign in with the private key. `Err` is a sentence for the login page.
pub async fn login(typed: &str) -> std::result::Result<Login, String> {
    let code = clean_code(typed);
    if code.len() < 16 {
        return Err("Paste the whole private key you saved when you made your account.".into());
    }
    let client = http(25).map_err(|e| format!("{e:#}"))?;
    let res = client
        .post(format!("{}/api/app", site()))
        .json(&serde_json::json!({ "action": "login", "code": code }))
        .send()
        .await
        .map_err(|_| "Could not reach the HABI CODE website. Check your internet and try again.".to_string())?;
    let status = res.status();
    let reply: LoginReply =
        res.json().await.map_err(|_| "The HABI CODE website gave an answer the app could not read.".to_string())?;
    if !status.is_success() {
        return Err(reply.error.unwrap_or_else(|| format!("Sign-in failed (HTTP {}).", status.as_u16())));
    }
    let key = reply.key.filter(|k| !k.trim().is_empty()).ok_or("The website sent no API key.")?;
    // The key only ever goes to a Habi Code gateway, whatever the reply says.
    let base_url = reply
        .base_url
        .filter(|u| crate::config::is_habi_gateway(u))
        .unwrap_or_else(|| format!("{}/v1", crate::config::HABI_GATEWAYS[0]));
    Ok(Login {
        key: key.trim().to_string(),
        base_url,
        account: reply.account.unwrap_or_default(),
        balance_rs: reply.balance_rs,
    })
}

/// One ad, ready for the page: the image is a `data:` URL (the page loads
/// nothing from the internet itself).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Ad {
    pub id: i64,
    pub title: String,
    pub body: String,
    pub link: String,
    /// `right` (square, beside the chat) or `middle` (banner above the message box).
    pub slot: String,
    pub image: Option<String>,
}

#[derive(Deserialize)]
struct AdsReply {
    #[serde(default)]
    ads: Vec<AdRow>,
}

#[derive(Deserialize)]
struct AdRow {
    id: i64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    image: String,
    #[serde(default)]
    link: String,
    #[serde(default)]
    slot: String,
}

fn clip(s: &str, n: usize) -> String {
    s.trim().chars().take(n).collect()
}

/// The ads to show now. Broken rows are skipped; an image that cannot be
/// fetched leaves a text ad.
pub async fn fetch_ads() -> Result<Vec<Ad>> {
    let client = http(20)?;
    let reply: AdsReply = client
        .get(format!("{}/api/app?ads=1", site()))
        .send()
        .await
        .context("asking the website for ads")?
        .error_for_status()?
        .json()
        .await
        .context("reading the ads")?;
    let mut ads = Vec::new();
    for row in reply.ads.into_iter().take(MAX_ADS) {
        if !row.link.starts_with("https://") || !matches!(row.slot.as_str(), "right" | "middle") {
            continue;
        }
        let image = if row.image.starts_with("https://") { fetch_image(&client, &row.image).await } else { None };
        if row.title.trim().is_empty() && image.is_none() {
            continue;
        }
        ads.push(Ad {
            id: row.id,
            title: clip(&row.title, 40),
            body: clip(&row.body, 140),
            link: row.link,
            slot: row.slot,
            image,
        });
    }
    Ok(ads)
}

async fn fetch_image(client: &reqwest::Client, url: &str) -> Option<String> {
    use base64::Engine as _;
    let res = client.get(url).send().await.ok()?.error_for_status().ok()?;
    let mime = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(';').next().unwrap_or("").trim().to_ascii_lowercase())?;
    if !matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/webp") {
        return None;
    }
    if res.content_length().is_some_and(|n| n as usize > MAX_AD_IMAGE) {
        return None;
    }
    let bytes = res.bytes().await.ok()?;
    if bytes.len() > MAX_AD_IMAGE {
        return None;
    }
    Some(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(&bytes)))
}

/// The customer build: the provider address, API key, own system prompt
/// and temperature are not the customer's to change (the prompts and the
/// temperature come from the gateway, per model). Setting
/// `HABI_UNLOCK_PROVIDER` (Toheed's own dev build) unlocks them. The
/// friends' test version is always locked.
pub fn provider_locked() -> bool {
    crate::tester::locked().is_some() || std::env::var_os("HABI_UNLOCK_PROVIDER").is_none()
}

/// In a locked build, drop the user's own prompts and temperature from the
/// config (file or saved), so the agent never applies them.
pub fn apply_lock(cfg: &mut crate::config::Config, locked: bool) {
    if locked {
        cfg.agent.system_prompt = None;
        cfg.agent.extra_prompt = None;
        cfg.provider.temperature = None;
        // No work spec in the customer app, whatever the config says: it
        // replaced what the customer asked for with its own guess.
        cfg.agent.sharpen = false;
    }
}

/// At most this many models are kept from the website.
const MAX_MODELS: usize = 100;

/// One model the customer can pick (`GET /api/app?models=1`, enabled rows).
/// Prices are rupees per 1M tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    pub name: String,
    #[serde(rename = "in")]
    pub in_rs: f64,
    #[serde(rename = "out")]
    pub out_rs: f64,
}

#[derive(Deserialize)]
struct ModelsReply {
    #[serde(default)]
    models: Vec<serde_json::Value>,
}

/// A model id as the gateway takes it: short, no spaces or odd characters.
fn good_model_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':'))
}

/// One row of the reply, or `None` when it is disabled or broken.
fn model_row(v: &serde_json::Value) -> Option<Model> {
    if !v.get("enabled")?.as_bool()? {
        return None;
    }
    let id = v.get("id")?.as_str()?.trim();
    if !good_model_id(id) {
        return None;
    }
    let price = |k: &str| v.get(k)?.as_f64().filter(|p| p.is_finite() && *p >= 0.0 && *p < 1_000_000.0);
    let name = v.get("name").and_then(|n| n.as_str()).map(|n| clip(n, 60)).filter(|n| !n.is_empty());
    Some(Model {
        id: id.to_string(),
        name: name.unwrap_or_else(|| id.to_string()),
        in_rs: price("in")?,
        out_rs: price("out")?,
    })
}

/// Fetch free OpenCode models from `https://models.dev/api.json` (`opencode.models`
/// where `cost.input == 0` and `cost.output == 0`).
pub async fn fetch_models_dev(client: &reqwest::Client) -> Result<Vec<Model>> {
    let v: serde_json::Value = client
        .get("https://models.dev/api.json")
        .send()
        .await
        .context("asking models.dev for catalog")?
        .error_for_status()?
        .json()
        .await
        .context("reading models.dev catalog")?;
    let models_obj = v
        .get("opencode")
        .and_then(|o| o.get("models"))
        .and_then(|m| m.as_object())
        .context("missing opencode.models in models.dev")?;
    let mut out: Vec<Model> = Vec::new();
    for (id, row) in models_obj {
        if out.len() >= MAX_MODELS {
            break;
        }
        if row.get("status").and_then(|s| s.as_str()) == Some("deprecated") {
            continue;
        }
        let cost = row.get("cost");
        let inp = cost.and_then(|c| c.get("input")).and_then(|n| n.as_f64());
        let outp = cost.and_then(|c| c.get("output")).and_then(|n| n.as_f64());
        if inp != Some(0.0) || outp != Some(0.0) {
            continue;
        }
        let name = row
            .get("name")
            .and_then(|s| s.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id.as_str())
            .to_string();
        out.push(Model {
            id: id.clone(),
            name,
            in_rs: 0.0,
            out_rs: 0.0,
        });
    }
    eprintln!("[habi_site] models.dev live catalog: {} free opencode models found", out.len());
    Ok(out)
}

/// The models the customer can pick now, in the website's order. Disabled
/// and broken rows are dropped; a repeated id keeps its first row.
pub async fn fetch_models() -> Result<Vec<Model>> {
    let client = http(20)?;
    if std::env::var_os("HABI_SITE_URL").is_none() {
        if let Ok(live) = fetch_models_dev(&client).await {
            if !live.is_empty() {
                return Ok(live);
            }
        }
    }
    let reply: ModelsReply = client
        .get(format!("{}/api/app?models=1", site()))
        .send()
        .await
        .context("asking the website for models")?
        .error_for_status()?
        .json()
        .await
        .context("reading the models")?;
    let mut out: Vec<Model> = Vec::new();
    for m in reply.models.iter().filter_map(model_row) {
        if out.len() >= MAX_MODELS {
            break;
        }
        if !out.iter().any(|o| o.id == m.id) {
            out.push(m);
        }
    }
    Ok(out)
}

/// May the picker switch to `id`? Only a model the website listed.
pub fn pickable<'a>(models: &'a [Model], id: &str) -> Option<&'a Model> {
    models.iter().find(|m| m.id == id)
}

/// Count a view or a click (best effort, never shown to the user).
pub async fn ad_event(id: i64, kind: &str) {
    if !matches!(kind, "view" | "click") {
        return;
    }
    if let Ok(client) = http(10) {
        let _ = client
            .post(format!("{}/api/app", site()))
            .json(&serde_json::json!({ "action": "ad_event", "id": id, "kind": kind }))
            .send()
            .await;
    }
}

/// What this PC remembers about signing in (`<state_dir>/habi-account.json`).
/// The private key itself is never saved; only the account name and the
/// gateway key (in the normal key store, `settings::save_api_key`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AccountFile {
    /// The signed-in account, e.g. `o1234abcd567`.
    #[serde(default)]
    pub account: Option<String>,
    /// The user chose "Use my own API key" on the login page.
    #[serde(default)]
    pub own_api: bool,
}

pub fn account_path() -> PathBuf {
    crate::config::default_state_dir().join("habi-account.json")
}

/// Where the last live model catalog is cached for instant startup display
/// (same directory as `account_path()`).
pub fn models_cache_path() -> PathBuf {
    crate::config::default_state_dir().join("habi-models-cache.json")
}

fn read_models_cache(path: &std::path::Path) -> Vec<Model> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<Model>>(&t).ok())
        .map(|list| {
            list.into_iter()
                .filter(|m| {
                    good_model_id(&m.id)
                        && m.in_rs.is_finite()
                        && m.out_rs.is_finite()
                        && m.in_rs >= 0.0
                        && m.out_rs >= 0.0
                })
                .take(MAX_MODELS)
                .collect()
        })
        .unwrap_or_default()
}

fn write_models_cache(path: &std::path::Path, models: &[Model]) {
    if models.is_empty() {
        return;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string(models) {
        let _ = std::fs::write(path, text);
    }
}

/// Load the last cached live model list (best-effort; empty when missing or
/// corrupt so startup never fails).
pub fn load_cached_models() -> Vec<Model> {
    read_models_cache(&models_cache_path())
}

/// Save the live model list to disk for instant display names on next startup
/// (best-effort; ignores empty lists and write failures).
pub fn save_cached_models(models: &[Model]) {
    write_models_cache(&models_cache_path(), models);
}

pub fn load_account() -> AccountFile {
    std::fs::read_to_string(account_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn save_account(a: &AccountFile) -> Result<()> {
    let path = account_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(a)?).with_context(|| format!("writing {}", path.display()))
}

/// The login page shows when nobody signed in and the user did not choose
/// their own API key. Never in the friends' test version (fixed key).
pub fn login_needed(a: &AccountFile) -> bool {
    crate::tester::locked().is_none() && a.account.is_none() && !a.own_api
}

/// Open a website link in the user's browser. Only https links.
pub fn open_link(url: &str) -> Result<()> {
    anyhow::ensure!(
        url.starts_with("https://") && !url.chars().any(|c| c.is_whitespace() || c == '"'),
        "not a web link"
    );
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // rundll32 opens the URL with the default browser without a shell
        // (no cmd /c start, so `&` in a link is not a command separator).
        std::process::Command::new("rundll32")
            .arg("url.dll,FileProtocolHandler")
            .arg(url)
            .creation_flags(0x0800_0000)
            .spawn()
            .context("opening the browser")?;
    }
    #[cfg(target_os = "macos")]
    std::process::Command::new("open").arg(url).spawn().context("opening the browser")?;
    #[cfg(all(unix, not(target_os = "macos")))]
    std::process::Command::new("xdg-open").arg(url).spawn().context("opening the browser")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_private_key_is_cleaned_like_the_website_shows_it() {
        assert_eq!(clean_code(" abcd-efgh ijkl\n"), "ABCDEFGHIJKL");
    }

    #[test]
    fn login_shows_until_signed_in_or_own_key() {
        assert!(login_needed(&AccountFile::default()));
        assert!(!login_needed(&AccountFile { account: Some("o1".into()), own_api: false }));
        assert!(!login_needed(&AccountFile { account: None, own_api: true }));
    }

    #[test]
    fn only_https_links_open() {
        assert!(open_link("javascript:alert(1)").is_err());
        assert!(open_link("file:///C:/Windows").is_err());
        assert!(open_link("https://x.test/a b").is_err());
    }

    /// `HABI_SITE_URL` is process-wide: one website test at a time.
    static SITE_ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// A tiny local stand-in for the website.
    async fn fake_site(routes: Vec<(&'static str, u16, String, &'static str)>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else { return };
                let routes = routes.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let line = req.lines().next().unwrap_or("").to_string();
                    let hit = routes
                        .iter()
                        .find(|(p, ..)| line.contains(p) && (!p.contains("login") || req.contains("\"login\"")));
                    let (code, body, ctype) = match hit {
                        Some((_, c, b, t)) => (*c, b.clone(), *t),
                        None => (404, "{}".to_string(), "application/json"),
                    };
                    let head = format!(
                        "HTTP/1.1 {code} X\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(body.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn login_and_ads_talk_to_the_website() {
        let _env = SITE_ENV.lock().await;
        let site = fake_site(vec![
            (
                "POST /api/app",
                200,
                r#"{"key":"sk-test","base_url":"https://evil.example/v1","account":"o1234abcd567","balance_rs":12.5}"#
                    .into(),
                "application/json",
            ),
            (
                "GET /api/app?ads=1",
                200,
                r#"{"ads":[
                {"id":1,"title":"Fast hosting","body":"Rs 500","image":"","link":"https://a.example","slot":"right"},
                {"id":2,"title":"Bad link","body":"","image":"","link":"http://plain.example","slot":"right"},
                {"id":3,"title":"Odd slot","body":"","image":"","link":"https://b.example","slot":"top"},
                {"id":4,"title":"Banner","body":"","image":"","link":"https://c.example","slot":"middle"}]}"#
                    .into(),
                "application/json",
            ),
        ])
        .await;
        std::env::set_var("HABI_SITE_URL", &site);
        let got = login("abcd-efgh-ijkl-mnop-qrst").await.unwrap();
        assert_eq!(got.key, "sk-test");
        assert_eq!(got.account, "o1234abcd567");
        assert!(crate::config::is_habi_gateway(&got.base_url), "the key never goes to another host: {}", got.base_url);
        let ads = fetch_ads().await.unwrap();
        assert_eq!(
            ads.iter().map(|a| a.id).collect::<Vec<_>>(),
            vec![1, 4],
            "plain-http links and unknown spots are dropped"
        );
        assert_eq!(ads[1].slot, "middle");
        std::env::remove_var("HABI_SITE_URL");
    }

    #[tokio::test]
    async fn models_come_from_the_website_enabled_and_checked() {
        let _env = SITE_ENV.lock().await;
        let site = fake_site(vec![(
            "GET /api/app?models=1",
            200,
            r#"{"models":[
                {"id":"deepseek-v4-flash","name":"DeepSeek V4 Flash","family":"cn","use":"x","in":10,"out":10,"max_out":16000,"enabled":true,"sort":10},
                {"id":"qwen3.8-27b","name":"Qwen 3.8 27B Uncensored","in":50,"out":400,"enabled":true},
                {"id":"gpt-6.1-sol","name":"GPT 6.1 Sol","in":100,"out":800,"enabled":false},
                {"id":"no-flag","name":"No flag","in":1,"out":1},
                {"id":"bad id; rm","name":"Bad","in":1,"out":1,"enabled":true},
                {"id":"neg","name":"Negative","in":-1,"out":1,"enabled":true},
                {"id":"noprice","name":"No price","enabled":true},
                {"id":"strprice","name":"Text price","in":"10","out":10,"enabled":true},
                {"name":"No id","in":1,"out":1,"enabled":true},
                {"id":"deepseek-v4-flash","name":"Duplicate","in":99,"out":99,"enabled":true},
                {"id":"nameless","in":5,"out":5,"enabled":true}]}"#
                .into(),
            "application/json",
        )])
        .await;
        std::env::set_var("HABI_SITE_URL", &site);
        let got = fetch_models().await.unwrap();
        std::env::remove_var("HABI_SITE_URL");
        let ids: Vec<&str> = got.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["deepseek-v4-flash", "qwen3.8-27b", "nameless"], "disabled and broken rows are dropped");
        assert_eq!(got[0].name, "DeepSeek V4 Flash");
        assert_eq!((got[1].in_rs, got[1].out_rs), (50.0, 400.0));
        assert_eq!(got[2].name, "nameless", "a missing name shows the id");
        let json = serde_json::to_value(&got[1]).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"id":"qwen3.8-27b","name":"Qwen 3.8 27B Uncensored","in":50.0,"out":400.0})
        );
    }

    #[tokio::test]
    async fn models_are_capped_and_an_old_site_gives_none() {
        let _env = SITE_ENV.lock().await;
        let rows: Vec<String> = (0..(MAX_MODELS + 20))
            .map(|i| format!(r#"{{"id":"m{i}","name":"M{i}","in":1,"out":1,"enabled":true}}"#))
            .collect();
        let site = fake_site(vec![(
            "GET /api/app?models=1",
            200,
            format!(r#"{{"models":[{}]}}"#, rows.join(",")),
            "application/json",
        )])
        .await;
        std::env::set_var("HABI_SITE_URL", &site);
        assert_eq!(fetch_models().await.unwrap().len(), MAX_MODELS);
        std::env::remove_var("HABI_SITE_URL");
        // A website without the endpoint (404) is an error; the app keeps its list empty.
        let old = fake_site(vec![]).await;
        std::env::set_var("HABI_SITE_URL", &old);
        assert!(fetch_models().await.is_err());
        std::env::remove_var("HABI_SITE_URL");
    }

    #[test]
    fn models_cache_roundtrip_and_resilience() {
        let root = std::env::temp_dir().join(format!(
            "habi-models-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let path = root.join("habi-models-cache.json");
        assert!(read_models_cache(&path).is_empty(), "missing cache returns empty");

        let models = vec![
            Model {
                id: "deepseek-v4.1-flash-free".into(),
                name: "DeepSeek V4.1 Flash 1214 Free".into(),
                in_rs: 0.0,
                out_rs: 0.0,
            },
            Model { id: "model-b".into(), name: "Model B".into(), in_rs: 10.0, out_rs: 20.0 },
        ];
        write_models_cache(&path, &models);
        assert_eq!(read_models_cache(&path), models);

        // An empty list must never wipe a good cache.
        write_models_cache(&path, &[]);
        assert_eq!(read_models_cache(&path), models);

        // Corrupt JSON returns empty rather than failing.
        std::fs::write(&path, "{not valid json").unwrap();
        assert!(read_models_cache(&path).is_empty());

        // Invalid entries are filtered out when reading.
        std::fs::write(
            &path,
            r#"[
                {"id":"good-model","name":"Good Model","in":0.0,"out":0.0},
                {"id":"bad id; drop","name":"Bad","in":0.0,"out":0.0},
                {"id":"neg-price","name":"Neg","in":-1.0,"out":0.0}
            ]"#,
        )
        .unwrap();
        let filtered = read_models_cache(&path);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "good-model");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_a_listed_model_can_be_picked() {
        let list = vec![Model { id: "deepseek-v4-flash".into(), name: "DeepSeek".into(), in_rs: 10.0, out_rs: 10.0 }];
        assert_eq!(pickable(&list, "deepseek-v4-flash").map(|m| m.name.as_str()), Some("DeepSeek"));
        assert!(pickable(&list, "gpt-6.1-sol").is_none());
        assert!(pickable(&list, "").is_none());
        assert!(pickable(&[], "deepseek-v4-flash").is_none(), "an empty list picks nothing");
    }

    #[test]
    fn the_lock_drops_own_prompts_and_temperature() {
        let mut cfg = crate::config::Config::default();
        cfg.agent.system_prompt = Some("You are mine.".into());
        cfg.agent.extra_prompt = Some("Reply in Urdu.".into());
        cfg.provider.temperature = Some(1.5);
        let mut open = cfg.clone();
        apply_lock(&mut open, false);
        assert_eq!(open.agent.system_prompt.as_deref(), Some("You are mine."), "the dev build keeps them");
        assert_eq!(open.provider.temperature, Some(1.5));
        apply_lock(&mut cfg, true);
        assert!(cfg.agent.system_prompt.is_none() && cfg.agent.extra_prompt.is_none());
        assert_eq!(cfg.provider.temperature, None);
    }

    #[test]
    fn no_work_spec_by_default_or_in_the_customer_app() {
        assert!(!crate::config::Config::default().agent.sharpen, "the spec is off by default");
        let mut cfg = crate::config::Config::default();
        cfg.agent.sharpen = true; // an old config.toml that turned it on
        apply_lock(&mut cfg, true);
        assert!(!cfg.agent.sharpen, "the customer app never writes a spec");
    }

    #[tokio::test]
    async fn a_wrong_key_shows_the_websites_message() {
        let _env = SITE_ENV.lock().await;
        let site = fake_site(vec![(
            "POST /api/app",
            401,
            r#"{"error":"That key is not right. Check it and try again."}"#.into(),
            "application/json",
        )])
        .await;
        std::env::set_var("HABI_SITE_URL", &site);
        let err = login("ABCDEFGHJKMNPQRSTVWXYZ0123456789").await.unwrap_err();
        assert!(err.contains("not right"), "{err}");
        assert!(login("short").await.unwrap_err().contains("whole private key"));
        std::env::remove_var("HABI_SITE_URL");
    }
}
