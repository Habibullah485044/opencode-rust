//! Settings → Save: fix the usual address mistakes, then ask the provider
//! once and say in one line whether it answers, and what is wrong if not.
//!
//! Seen 2026-11-14 in core.log: `https://openrouter.ai/v1` (404) and
//! `https://openrouter.ai/models` were tried before `/api/v1` worked, and a
//! provider out of credit (402) only ever showed as "API Offline". Save
//! said "Settings saved" either way, so a wrong address looked the same as
//! a right one until a message got no reply.

use crate::config::ProviderApi;
use serde_json::Value;
use std::time::{Duration, Instant};

/// Providers whose OpenAI-style API lives under one fixed path.
const KNOWN_PATHS: &[(&str, &str, &str)] = &[
    ("openrouter.ai", "/api/v1", "OpenRouter"),
    ("api.openai.com", "/v1", "OpenAI"),
    ("api.groq.com", "/openai/v1", "Groq"),
    ("generativelanguage.googleapis.com", "/v1beta/openai", "Gemini"),
    ("api.mistral.ai", "/v1", "Mistral"),
    ("api.together.xyz", "/v1", "Together"),
    ("api.deepseek.com", "/v1", "DeepSeek"),
];

/// Endpoint names that get pasted along with the address. Habi adds them
/// itself, so `…/v1/chat/completions` would become `…/chat/completions/chat/completions`.
const ENDPOINT_TAILS: &[&str] = &["/chat/completions", "/completions", "/models", "/messages", "/responses"];

/// A provider address after [`normalize_base_url`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Normalized {
    pub url: String,
    /// What was changed and why, for the chat. `None` = left as typed.
    pub note: Option<String>,
}

/// Fix the mistakes seen in practice: no `https://`, an endpoint pasted
/// with the address, and the wrong path for a provider with one fixed path.
/// Anything else is left exactly as typed (minus a trailing `/`).
pub fn normalize_base_url(raw: &str) -> Normalized {
    let typed = raw.trim().trim_end_matches('/');
    let mut why: Vec<String> = Vec::new();
    let with_scheme = if typed.is_empty() || typed.contains("://") {
        typed.to_string()
    } else {
        let scheme = if looks_local(typed) { "http" } else { "https" };
        why.push(format!("added {scheme}://"));
        format!("{scheme}://{typed}")
    };
    let Ok(mut url) = reqwest::Url::parse(&with_scheme) else {
        return Normalized { url: typed.to_string(), note: None };
    };
    let mut path = url.path().trim_end_matches('/').to_string();
    for tail in ENDPOINT_TAILS {
        if path.to_ascii_lowercase().ends_with(tail) {
            path.truncate(path.len() - tail.len());
            why.push(format!("removed `{tail}` (Habi adds it)"));
            break;
        }
    }
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let bare = host.strip_prefix("www.").unwrap_or(&host).to_string();
    if let Some((_, want, name)) = KNOWN_PATHS.iter().find(|(h, _, _)| *h == bare) {
        if path != *want {
            why.push(format!("{name}'s API is at {want}"));
            path = want.to_string();
        }
    } else if url.port() == Some(11434) && path.is_empty() {
        why.push("Ollama's OpenAI-style API is at /v1".to_string());
        path = "/v1".to_string();
    }
    url.set_path(&path);
    url.set_query(None);
    url.set_fragment(None);
    let fixed = url.as_str().trim_end_matches('/').to_string();
    let note = (fixed != typed && !why.is_empty())
        .then(|| format!("Provider address changed from `{typed}` to `{fixed}`: {}.", why.join(", ")));
    Normalized { url: fixed, note }
}

/// `localhost:11434`, `127.0.0.1:8080`, a bare machine name: plain http.
fn looks_local(s: &str) -> bool {
    let host = s.split(['/', ':']).next().unwrap_or("").to_ascii_lowercase();
    host == "localhost"
        || host.starts_with("127.")
        || host == "0.0.0.0"
        || host.starts_with("[::1]")
        || !host.contains('.')
}

/// The result of [`check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The provider answered and lists (or does not list any) models: a
    /// message can go out. False for every failure and for a model the
    /// provider does not offer.
    pub ok: bool,
    /// One line for the chat.
    pub line: String,
    /// A nearby address that does answer, when the typed one gave 404.
    pub suggested_url: Option<String>,
}

/// Ask `GET {base}/models` once, the way chat requests are sent, and say
/// what came back in words. Never retries: Save waits for this.
pub async fn check(base: &str, api: ProviderApi, key: &str, model: &str) -> Report {
    let base = base.trim_end_matches('/');
    let host = reqwest::Url::parse(base)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| base.to_string());
    let Ok(http) =
        reqwest::Client::builder().connect_timeout(Duration::from_secs(6)).timeout(Duration::from_secs(12)).build()
    else {
        return fail("could not start an HTTP client".into());
    };
    let t0 = Instant::now();
    let sent = crate::provider::with_auth(http.get(format!("{base}/models")), api, key).send().await;
    let ms = t0.elapsed().as_millis();
    let resp = match sent {
        Ok(r) => r,
        Err(e) => return fail(unreachable_line(&host, &crate::provider::send_error_text(&e))),
    };
    let status = resp.status();
    let code = status.as_u16();
    if status.is_success() {
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        return listed(&host, ms, model, &model_ids(&body), key.is_empty());
    }
    let excerpt: String = resp.text().await.unwrap_or_default().trim().chars().take(160).collect();
    match code {
        401 | 403 => fail(format!(
            "{host} rejected the API key ({status}). Paste the key again and check it is a key for this provider."
        )),
        402 => fail(format!(
            "{host} answered 402 Payment Required: this account has no credit left. Top it up, or use another provider."
        )),
        404 => {
            let alt = (!base.ends_with("/v1")).then(|| format!("{base}/v1"));
            if let Some(alt) = alt {
                let probe = crate::provider::with_auth(http.get(format!("{alt}/models")), api, key).send().await;
                if probe.map(|r| r.status().is_success()).unwrap_or(false) {
                    return Report {
                        ok: false,
                        line: format!("Nothing at {base}/models (404), but {alt} answers: use that address."),
                        suggested_url: Some(alt),
                    };
                }
            }
            fail(format!(
                "Nothing at {base}/models (404): the address is probably wrong. \
                 OpenAI-style addresses usually end in /v1 (OpenRouter: https://openrouter.ai/api/v1)."
            ))
        }
        429 => Report {
            ok: true,
            line: format!(
                "Connected to {host}, but it is rate-limiting this key right now (429). Messages wait for it."
            ),
            suggested_url: None,
        },
        500..=599 => {
            fail(format!("{host} is having trouble ({status}). The address looks right: try again in a moment."))
        }
        _ => fail(format!("{host} answered {status}: {excerpt}")),
    }
}

/// The status pill's words for one status check (`GET …/models → …`):
/// one name per cause, the way bitrina.ru's widget reports one of seven
/// reasons instead of "unavailable". "API Offline" for whatever is left.
pub fn health_label(ok: bool, detail: &str) -> &'static str {
    if ok {
        return "API Connected";
    }
    let d = detail.to_ascii_lowercase();
    // The part after the arrow: "401 Unauthorized", "could not connect: …".
    let got = d.split('→').nth(1).unwrap_or(&d).trim();
    let code = got.get(..3).and_then(|c| c.parse::<u16>().ok());
    if d.contains("rejected the api key") || matches!(code, Some(401 | 403)) {
        "API key rejected"
    } else if code == Some(402) {
        "Out of credit"
    } else if code == Some(429) {
        "Rate-limited"
    } else if code == Some(404) {
        "Wrong address"
    } else if code.is_some_and(|c| c >= 500) {
        "Provider error"
    } else if got.contains("no such host") || got.contains("dns") || got.contains("failed to lookup") {
        "Host not found"
    } else if got.contains("timed out") || got.contains("deadline") {
        "Not answering"
    } else if got.contains("could not connect") || got.contains("request failed") {
        "Disconnected"
    } else {
        "API Offline"
    }
}

fn fail(line: String) -> Report {
    Report { ok: false, line, suggested_url: None }
}

/// No HTTP answer at all: say which of the three it was.
fn unreachable_line(host: &str, why: &str) -> String {
    let w = why.to_ascii_lowercase();
    if w.contains("no such host")
        || w.contains("dns")
        || w.contains("failed to lookup")
        || w.contains("name or service")
    {
        format!(
            "{host} was not found (the name lookup failed). Check the spelling. If it is right, this network's \
             DNS is failing for it: try again in a moment."
        )
    } else if w.contains("timed out") || w.contains("deadline") {
        format!("{host} did not answer within 12 s: it is down or very slow right now.")
    } else {
        format!("Nothing answered at {host} ({why}).")
    }
}

/// `/models` answered: is the chosen model among them?
fn listed(host: &str, ms: u128, model: &str, ids: &[String], no_key: bool) -> Report {
    let keyless = if no_key { " No API key is set; most providers need one for chat." } else { "" };
    let model = model.trim();
    if ids.is_empty() || ids.iter().any(|id| id == model) {
        let which = if ids.is_empty() { String::new() } else { format!(": `{model}` is available") };
        return Report {
            ok: true,
            line: format!("Connected to {host} in {ms} ms{which}.{keyless}"),
            suggested_url: None,
        };
    }
    let close = closest(model, ids, 3);
    let hint = if close.is_empty() {
        format!(" It offers {} models; pick one in Load models.", ids.len())
    } else {
        format!(" Did you mean: {}?", close.iter().map(|c| format!("`{c}`")).collect::<Vec<_>>().join(", "))
    };
    Report {
        ok: false,
        line: format!("Connected to {host} in {ms} ms, but it does not offer `{model}`.{hint}{keyless}"),
        suggested_url: None,
    }
}

/// Model ids from an OpenAI-style (`data[].id`) or Ollama-style
/// (`models[].name`) answer.
pub fn model_ids(body: &Value) -> Vec<String> {
    let list = body.get("data").or_else(|| body.get("models")).and_then(Value::as_array);
    list.into_iter()
        .flatten()
        .filter_map(|m| m.get("id").or_else(|| m.get("name")).and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

/// Up to `n` ids that look like `model`: the same name without the vendor
/// prefix first, then the most shared name parts.
fn closest(model: &str, ids: &[String], n: usize) -> Vec<String> {
    let parts = |s: &str| -> Vec<String> {
        s.to_ascii_lowercase().split(['/', '-', '_', '.', ':']).filter(|p| !p.is_empty()).map(str::to_string).collect()
    };
    let want = parts(model);
    let tail = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase();
    let mut scored: Vec<(usize, &String)> = ids
        .iter()
        .map(|id| {
            let lid = id.to_ascii_lowercase();
            let same_tail = lid.rsplit('/').next() == Some(tail.as_str());
            let shared = parts(id).iter().filter(|p| want.contains(p)).count();
            (if same_tail { 100 } else { 0 } + shared, id)
        })
        .filter(|(s, _)| *s > 0)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    scored.into_iter().take(n).map(|(_, id)| id.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_addresses_seen_in_the_log_are_fixed() {
        // Both tried on 2026-11-14 before /api/v1 worked.
        let a = normalize_base_url("https://openrouter.ai/v1");
        assert_eq!(a.url, "https://openrouter.ai/api/v1");
        assert!(a.note.unwrap().contains("OpenRouter's API is at /api/v1"));
        assert_eq!(normalize_base_url("https://openrouter.ai/models").url, "https://openrouter.ai/api/v1");
        assert_eq!(normalize_base_url("openrouter.ai").url, "https://openrouter.ai/api/v1");
    }

    #[test]
    fn pasted_endpoints_and_missing_schemes_are_fixed() {
        let n = normalize_base_url("api.example.com/v1/chat/completions");
        assert_eq!(n.url, "https://api.example.com/v1");
        let note = n.note.unwrap();
        assert!(note.contains("added https://") && note.contains("removed `/chat/completions`"), "{note}");
        assert_eq!(normalize_base_url("localhost:11434").url, "http://localhost:11434/v1");
        assert_eq!(normalize_base_url("127.0.0.1:8080/v1/").url, "http://127.0.0.1:8080/v1");
    }

    #[test]
    fn a_right_address_is_left_alone() {
        for good in ["https://inference.dahl.global/v1", "https://openrouter.ai/api/v1", "http://10.0.0.5:8000/v1"] {
            let n = normalize_base_url(good);
            assert_eq!(n.url, good);
            assert_eq!(n.note, None, "{good}");
        }
        // A trailing slash is dropped without a note.
        assert_eq!(normalize_base_url("https://x.example/v1/").note, None);
    }

    #[test]
    fn a_missing_model_gets_the_closest_names() {
        let ids: Vec<String> = ["z-ai/glm-4.6", "zai-org/glm-5.3-flash", "qwen/qwen3-coder", "openai/gpt-5"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let r = listed("h", 5, "glm-5.3-flash", &ids, false);
        assert!(!r.ok);
        assert!(r.line.contains("Did you mean: `zai-org/glm-5.3-flash`"), "{}", r.line);
        let ok = listed("h", 5, "qwen/qwen3-coder", &ids, false);
        assert!(ok.ok && ok.line.contains("`qwen/qwen3-coder` is available"), "{}", ok.line);
    }

    #[test]
    fn each_cause_has_its_own_label() {
        let beat = |got: &str| format!("GET https://p.example/v1/models → {got} (401 ms)");
        assert_eq!(health_label(true, &beat("200 OK")), "API Connected");
        assert_eq!(health_label(false, &beat("402 Payment Required")), "Out of credit");
        assert_eq!(health_label(false, &beat("401 Unauthorized")), "API key rejected");
        assert_eq!(
            health_label(false, &beat("200 OK, but chat requests get 401/403: the provider rejected the API key")),
            "API key rejected"
        );
        assert_eq!(health_label(false, &beat("429 Too Many Requests")), "Rate-limited");
        assert_eq!(health_label(false, &beat("404 Not Found")), "Wrong address");
        assert_eq!(health_label(false, &beat("502 Bad Gateway")), "Provider error");
        assert_eq!(
            health_label(false, &beat("could not connect: No such host is known. (os error 11001)")),
            "Host not found"
        );
        assert_eq!(health_label(false, &beat("timed out: operation timed out")), "Not answering");
        assert_eq!(health_label(false, &beat("could not connect: connection refused")), "Disconnected");
        // "(401 ms)" is the latency, not a status.
        assert_eq!(health_label(false, &beat("request failed: reset")), "Disconnected");
    }

    async fn serve(app: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn each_failure_is_named() {
        use axum::{http::StatusCode as C, routing::get, Router};
        let pay = serve(Router::new().route("/v1/models", get(|| async { (C::PAYMENT_REQUIRED, "{}") }))).await;
        let r = check(&format!("{pay}/v1"), ProviderApi::OpenAi, "k", "m").await;
        assert!(!r.ok && r.line.contains("402 Payment Required"), "{}", r.line);

        let key = serve(Router::new().route("/v1/models", get(|| async { (C::UNAUTHORIZED, "bad key") }))).await;
        let r = check(&format!("{key}/v1"), ProviderApi::OpenAi, "k", "m").await;
        assert!(!r.ok && r.line.contains("rejected the API key"), "{}", r.line);

        // Typed without /v1: the check finds the address that answers.
        let v1 = serve(Router::new().route("/v1/models", get(|| async { "{\"data\":[{\"id\":\"m\"}]}" }))).await;
        let r = check(&v1, ProviderApi::OpenAi, "k", "m").await;
        assert_eq!(r.suggested_url.as_deref(), Some(format!("{v1}/v1").as_str()), "{}", r.line);
        let r = check(&format!("{v1}/v1"), ProviderApi::OpenAi, "k", "m").await;
        assert!(r.ok && r.line.contains("`m` is available"), "{}", r.line);

        let port = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
        let r = check(&format!("http://127.0.0.1:{port}/v1"), ProviderApi::OpenAi, "k", "m").await;
        assert!(!r.ok && r.line.starts_with("Nothing answered at 127.0.0.1"), "{}", r.line);
    }
}
