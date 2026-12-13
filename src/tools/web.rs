//! The `webfetch` tool: S-06 checked fetches (public addresses only, every
//! redirect checked, capped bodies), web search and HTML to text.

use super::truncate;
use anyhow::{anyhow, bail, Context, Result};
use std::time::Duration;

/// S-06: true only for normal public internet addresses. Loopback, private,
/// link-local (cloud metadata), shared/CGNAT, multicast, broadcast,
/// documentation, benchmarking, reserved and unspecified addresses are not.
/// IPv6 forms that wrap an IPv4 address are judged by that IPv4 address.
pub fn is_public_ip(ip: std::net::IpAddr) -> bool {
    use std::net::{IpAddr, Ipv4Addr};
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_unspecified()
                || v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || a == 0
                || (a == 100 && (64..=127).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (b == 18 || b == 19))
                || a >= 240)
        }
        IpAddr::V6(v6) => {
            // ::ffff:a.b.c.d and ::a.b.c.d
            if let Some(v4) = v6.to_ipv4() {
                return is_public_ip(IpAddr::V4(v4));
            }
            let s = v6.segments();
            let embedded =
                |hi: u16, lo: u16| IpAddr::V4(Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8));
            // 64:ff9b::/96 (NAT64) and 2002::/16 (6to4) carry an IPv4 address.
            if s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
                return is_public_ip(embedded(s[6], s[7]));
            }
            if s[0] == 0x2002 {
                return is_public_ip(embedded(s[1], s[2]));
            }
            // 2001::/32 (Teredo) tunnels to an IPv4 address hidden in the
            // address (XOR-ed); no public page needs it, so it is refused.
            if s[0] == 0x2001 && s[1] == 0 {
                return false;
            }
            !(v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] & 0xffc0) == 0xfec0
                || (s[0] == 0x2001 && s[1] == 0x0db8))
        }
    }
}

/// webfetch reads at most this many bytes of a response body (S-06).
const WEBFETCH_MAX_BYTES: usize = 2_000_000;
/// webfetch follows at most this many redirects (S-06).
const WEBFETCH_MAX_REDIRECTS: usize = 5;

pub(super) async fn webfetch(url: &str) -> Result<String> {
    fetch_checked(url, is_public_ip).await
}

/// What webfetch asks for: markdown first, then HTML. Servers that can
/// send a page as markdown (content negotiation, "markdown for agents")
/// then do, and the model reads a fraction of the bytes, without the
/// menus, scripts and styling that `html_to_text` can only half remove.
const PAGE_ACCEPT: &str = "text/markdown, text/plain;q=0.9, text/html;q=0.8, */*;q=0.5";

/// One checked GET: the body, whether it was cut, the Content-Type
/// (lowercase), where it ended up after redirects, and the markdown copy
/// of the page the response points at, if any.
struct Fetched {
    body: Vec<u8>,
    cut: bool,
    content_type: String,
    url: reqwest::Url,
    /// From `Link: <…>; rel="alternate"; type="text/markdown"`.
    markdown_link: Option<String>,
}

/// S-06: GET `url` from addresses that pass `allowed` only. Checks every
/// hop, pins each request to the checked addresses, caps the body.
/// Returns the body, whether it was cut, and the Content-Type (lowercase).
async fn fetch_body(url: &str, allowed: fn(std::net::IpAddr) -> bool) -> Result<(Vec<u8>, bool, String)> {
    let f = fetch_one(url, allowed, None).await?;
    Ok((f.body, f.cut, f.content_type))
}

async fn fetch_one(url: &str, allowed: fn(std::net::IpAddr) -> bool, accept: Option<&str>) -> Result<Fetched> {
    let mut current = reqwest::Url::parse(url).with_context(|| format!("invalid url `{url}`"))?;
    for _ in 0..=WEBFETCH_MAX_REDIRECTS {
        if !matches!(current.scheme(), "http" | "https") {
            bail!("only http(s) urls are allowed");
        }
        let host = current
            .host_str()
            .ok_or_else(|| anyhow!("url `{current}` has no host"))?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        let port = current.port_or_known_default().unwrap_or(80);
        let addrs: Vec<std::net::SocketAddr> = match host.parse::<std::net::IpAddr>() {
            Ok(ip) => vec![std::net::SocketAddr::new(ip, port)],
            Err(_) => tokio::net::lookup_host((host.as_str(), port))
                .await
                .with_context(|| format!("cannot resolve {host}"))?
                .collect(),
        };
        if addrs.is_empty() {
            bail!("{host} did not resolve to any address");
        }
        if let Some(bad) = addrs.iter().find(|a| !allowed(a.ip())) {
            bail!(
                "refused: {host} points to {}, a local or private network address. \
                 webfetch only reads public internet pages.",
                bad.ip()
            );
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .user_agent("opencode-rust/0.1")
            .redirect(reqwest::redirect::Policy::none())
            // An HTTP(S)_PROXY from the environment would connect to the
            // proxy instead of the checked addresses (and the proxy can
            // reach the private network): always connect directly.
            .no_proxy()
            .resolve_to_addrs(&host, &addrs)
            .build()?;
        let mut req = http.get(current.clone());
        if let Some(a) = accept {
            req = req.header(reqwest::header::ACCEPT, a);
        }
        let mut resp = req.send().await.with_context(|| format!("fetching {current}"))?;
        let status = resp.status();
        if status.is_redirection() {
            let next = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow!("{current} returned {status} without a Location header"))?;
            current = current.join(next).with_context(|| format!("bad redirect target `{next}`"))?;
            continue;
        }
        if !status.is_success() {
            bail!("{current} returned {status}");
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let markdown_link = resp
            .headers()
            .get_all(reqwest::header::LINK)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(markdown_alternate)
            .and_then(|href| current.join(&href).ok())
            .map(|u| u.to_string());
        let mut body: Vec<u8> = Vec::new();
        let mut cut = false;
        while let Some(chunk) = resp.chunk().await? {
            let room = WEBFETCH_MAX_BYTES - body.len();
            if chunk.len() >= room {
                body.extend_from_slice(&chunk[..room]);
                cut = true;
                break;
            }
            body.extend_from_slice(&chunk);
        }
        return Ok(Fetched { body, cut, content_type, url: current, markdown_link });
    }
    bail!("too many redirects (more than {WEBFETCH_MAX_REDIRECTS}) starting at {url}")
}

/// The target of a `Link` header entry that offers the page as markdown:
/// `rel` has `alternate` and `type` is `text/markdown`. Seen on bitrina.ru
/// (2026-11-14): its 222 KB homepage points at a 9 KB `/index.md` with the
/// same text.
fn markdown_alternate(header: &str) -> Option<String> {
    for entry in header.split(',') {
        let (Some(a), Some(b)) = (entry.find('<'), entry.find('>')) else { continue };
        if b <= a {
            continue;
        }
        let params = entry[b + 1..].to_ascii_lowercase();
        let has = |k: &str, v: &str| {
            params.split(';').any(|p| {
                p.split_once('=').is_some_and(|(pk, pv)| {
                    pk.trim() == k && pv.trim().trim_matches('"').split_whitespace().any(|x| x == v)
                })
            })
        };
        if has("rel", "alternate") && has("type", "text/markdown") {
            return Some(entry[a + 1..b].trim().to_string());
        }
    }
    None
}

/// The same offer made in the page head: `<link rel="alternate"
/// type="text/markdown" href="…">`.
fn markdown_link_tag(html: &str) -> Option<String> {
    let head_end = html.find("</head>").unwrap_or_else(|| html.len().min(65_536));
    let head = html.get(..head_end).unwrap_or(html);
    let lower = head.to_ascii_lowercase();
    let attr = |tag: &str, name: &str| -> Option<String> {
        let t = tag.to_ascii_lowercase();
        let at = t.find(&format!("{name}="))? + name.len() + 1;
        let rest = tag.get(at..)?;
        let q = rest.chars().next()?;
        if q == '"' || q == '\'' {
            rest[1..].split(q).next().map(str::to_string)
        } else {
            rest.split(|c: char| c.is_whitespace() || c == '>' || c == '/').next().map(str::to_string)
        }
    };
    let mut from = 0;
    while let Some(i) = lower[from..].find("<link") {
        let start = from + i;
        let end = lower[start..].find('>').map_or(lower.len(), |e| start + e);
        let tag = &head[start..end];
        let rel = attr(tag, "rel").unwrap_or_default().to_ascii_lowercase();
        let ty = attr(tag, "type").unwrap_or_default().to_ascii_lowercase();
        if rel.split_whitespace().any(|r| r == "alternate") && ty.trim() == "text/markdown" {
            if let Some(h) = attr(tag, "href").filter(|h| !h.is_empty()) {
                return Some(h);
            }
        }
        from = end;
    }
    None
}

/// S-06 fetch as page text (html stripped, capped). Markdown first: a page
/// that offers a markdown copy is read from that copy (idea from bitrina.ru,
/// which serves `/index.md` and `/llms.txt` next to its HTML).
async fn fetch_checked(url: &str, allowed: fn(std::net::IpAddr) -> bool) -> Result<String> {
    let page = fetch_one(url, allowed, Some(PAGE_ACCEPT)).await?;
    let (body, cut, content_type) = (page.body, page.cut, page.content_type);
    let raw = String::from_utf8_lossy(&body);
    let text = match body_kind(&content_type) {
        BodyKind::Html => {
            let offered = page
                .markdown_link
                .clone()
                .or_else(|| markdown_link_tag(&raw).and_then(|h| page.url.join(&h).ok()).map(|u| u.to_string()));
            let copy = match offered.filter(|m| *m != page.url.as_str()) {
                Some(m) => markdown_copy(&m, allowed).await.map(|t| (m, t)),
                None => None,
            };
            match copy {
                Some((m, t)) => format!("[the page's markdown copy, {m}: the same text without the HTML]\n\n{t}"),
                None => {
                    let mut t = html_to_text(&raw);
                    if let Some(index) = llms_index(&page.url, allowed).await {
                        t.push_str(&format!(
                            "\n\n[this site publishes {index}, an index of its pages written for AI readers]"
                        ));
                    }
                    t
                }
            }
        }
        // Markdown, JSON, source code: stripping "tags" from them breaks them.
        BodyKind::Text => raw.into_owned(),
        BodyKind::Binary => {
            bail!("{url} is `{content_type}`, not a text page: webfetch only reads web pages and text files")
        }
    };
    let mut text = truncate(&text, 20_000);
    if cut {
        text.push_str(&format!("\n… [page is larger than {WEBFETCH_MAX_BYTES} bytes; only the start was read]"));
    }
    Ok(text)
}

/// The markdown copy a page offered, when it really is text (not another
/// HTML page or an error). `None` = read the HTML after all.
async fn markdown_copy(url: &str, allowed: fn(std::net::IpAddr) -> bool) -> Option<String> {
    let f = fetch_one(url, allowed, Some("text/markdown, text/plain;q=0.9")).await.ok()?;
    if body_kind(&f.content_type) != BodyKind::Text || f.body.is_empty() {
        return None;
    }
    let mut t = String::from_utf8(f.body).ok()?;
    if f.cut {
        t.push_str(&format!("\n… [larger than {WEBFETCH_MAX_BYTES} bytes; only the start was read]"));
    }
    Some(t)
}

/// `{origin}/llms.txt` when the page is a site's front page and the site
/// has one (an AI-readable index: a `# Title` line first, by its spec).
async fn llms_index(page: &reqwest::Url, allowed: fn(std::net::IpAddr) -> bool) -> Option<String> {
    if !matches!(page.path(), "" | "/") {
        return None;
    }
    let index = page.join("/llms.txt").ok()?;
    let f = fetch_one(index.as_str(), allowed, Some("text/markdown, text/plain")).await.ok()?;
    let start = String::from_utf8_lossy(&f.body[..f.body.len().min(200)]).trim_start().to_string();
    (body_kind(&f.content_type) == BodyKind::Text && start.starts_with("# ")).then(|| index.to_string())
}

/// A text FILE from the web exactly as served: no HTML stripping, no
/// 20 000-byte cut (that is for the model's reading). `/skill install`
/// uses it, so a skill is installed whole and its size limit is real.
pub(super) async fn fetch_raw_text(url: &str) -> Result<String> {
    fetch_raw_text_checked(url, is_public_ip).await
}

async fn fetch_raw_text_checked(url: &str, allowed: fn(std::net::IpAddr) -> bool) -> Result<String> {
    let (body, cut, content_type) = fetch_body(url, allowed).await?;
    if cut {
        bail!("{url} is larger than {WEBFETCH_MAX_BYTES} bytes");
    }
    // A file server may send no type at all: then look at the body.
    let kind = if content_type.trim().is_empty() {
        let start = String::from_utf8_lossy(&body[..body.len().min(512)]).trim_start().to_ascii_lowercase();
        if start.starts_with("<!doctype html") || start.starts_with("<html") {
            BodyKind::Html
        } else {
            BodyKind::Text
        }
    } else {
        body_kind(&content_type)
    };
    match kind {
        BodyKind::Html => bail!(
            "{url} is a web page, not a file: use the link to the raw file \
             (on GitHub: the Raw button, raw.githubusercontent.com/…)"
        ),
        BodyKind::Binary => bail!("{url} is `{content_type}`, not a text file"),
        BodyKind::Text => String::from_utf8(body).map_err(|_| anyhow!("{url} is not UTF-8 text")),
    }
}

/// Web search without an API key: DuckDuckGo's HTML results page, read
/// through the same checked fetch as webfetch. Up to 8 results.
pub(super) async fn web_search(query: &str) -> Result<String> {
    let mut url = reqwest::Url::parse("https://html.duckduckgo.com/html/")?;
    url.query_pairs_mut().append_pair("q", query);
    let (body, _, _) = fetch_body(url.as_str(), is_public_ip).await?;
    let html = String::from_utf8_lossy(&body);
    let results = parse_search_results(&html, 8);
    if results.is_empty() {
        // A real empty result page says so; anything else (a bot check, a
        // changed page) means search itself is not working. Saying "no
        // results" then made the model retry search after search.
        if is_empty_results_page(&html) {
            return Ok(format!("no results for \"{query}\""));
        }
        bail!(
            "web search is unavailable: DuckDuckGo answered with a page that has no search results \
             (usually its bot check). Do not search again in this run; open known pages with \
             webfetch(url) instead, or tell the user search is not working."
        );
    }
    Ok(results
        .iter()
        .enumerate()
        .map(|(i, (title, link, snippet))| format!("{}. {title}\n   {link}\n   {snippet}", i + 1))
        .collect::<Vec<_>>()
        .join("\n"))
}

/// DuckDuckGo's own "nothing found" page (as opposed to a bot check or an
/// error page, which also have no results in them).
fn is_empty_results_page(html: &str) -> bool {
    html.contains("class=\"no-results\"") || html.contains("No results.") || html.contains("No  results.")
}

/// (title, url, snippet) from a DuckDuckGo HTML results page.
fn parse_search_results(html: &str, max: usize) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for block in html.split("class=\"result__a\"").skip(1) {
        if out.len() >= max {
            break;
        }
        let href = block.split("href=\"").nth(1).and_then(|s| s.split('"').next()).unwrap_or("");
        let href = href.replace("&amp;", "&");
        // Result links go through a redirect: the target is in `uddg`.
        let link = reqwest::Url::parse(&format!("https:{}", href.trim_start_matches("https:")))
            .ok()
            .and_then(|u| u.query_pairs().find(|(k, _)| k == "uddg").map(|(_, v)| v.into_owned()))
            .unwrap_or(href);
        let title = block.split_once('>').and_then(|(_, s)| s.split("</a>").next()).unwrap_or("");
        let snippet = block
            .split("class=\"result__snippet\"")
            .nth(1)
            .and_then(|s| s.split_once('>'))
            .and_then(|(_, s)| s.split("</a>").next())
            .unwrap_or("");
        // Inline tags (<b> around the matched words) go without a space.
        let clean = |s: &str| {
            let mut plain = String::new();
            let mut in_tag = false;
            for c in s.chars() {
                match c {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    _ if !in_tag => plain.push(c),
                    _ => {}
                }
            }
            html_to_text(&plain).split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let (title, snippet) = (clean(title), clean(snippet));
        if !title.is_empty() && link.starts_with("http") && !out.iter().any(|(_, l, _)| *l == link) {
            out.push((title, link, snippet.chars().take(240).collect()));
        }
    }
    out
}

#[derive(Debug, PartialEq)]
enum BodyKind {
    Html,
    Text,
    Binary,
}

/// How to read a response from its Content-Type. No type at all is read as
/// HTML, as before.
fn body_kind(content_type: &str) -> BodyKind {
    let mime = content_type.split(';').next().unwrap_or("").trim();
    if mime.is_empty() || mime.contains("html") || mime.ends_with("/xml") || mime.ends_with("+xml") {
        BodyKind::Html
    } else if mime.starts_with("text/")
        || ["json", "javascript", "ecmascript", "markdown", "yaml", "toml", "x-sh"].iter().any(|t| mime.contains(t))
    {
        BodyKind::Text
    } else {
        BodyKind::Binary
    }
}

/// Very small HTML→text: drop script/style, collapse tags to spaces, unescape basics.
pub(super) fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let lower = html.to_ascii_lowercase();
    let mut i = 0;
    let bytes = html.as_bytes();
    while i < html.len() {
        if lower[i..].starts_with("<script") || lower[i..].starts_with("<style") {
            // Skip to THIS element's closing tag: looking for `</script>`
            // first dropped all the text between a <style> and a later script.
            let end = if lower[i..].starts_with("<script") { "</script>" } else { "</style>" };
            let close = lower[i..].find('>').map(|p| i + p + 1).unwrap_or(html.len());
            i = match lower[close..].find(end) {
                Some(p) => close + p + end.len(),
                None => html.len(),
            };
            continue;
        }
        if bytes[i] == b'<' {
            match html[i..].find('>') {
                Some(p) => {
                    out.push(' ');
                    i += p + 1;
                    continue;
                }
                // B-43: no `>` anywhere after this point, so no more tags.
                None => {
                    out.push_str(&html[i..]);
                    break;
                }
            }
        }
        let ch_len = utf8_len(bytes[i]);
        let end = (i + ch_len).min(html.len());
        out.push_str(&html[i..end]);
        i = end;
    }
    out.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        // B-43: `&amp;` last, so `&amp;lt;` stays the text `&lt;`.
        .replace("&amp;", "&")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else if b >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

#[cfg(test)]
mod s06_ip_tests {
    use super::*;

    #[test]
    fn only_public_addresses_pass() {
        let ip = |s: &str| -> std::net::IpAddr { s.parse().unwrap() };
        for bad in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.5.4",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
            "2002:c0a8:101::1",
        ] {
            assert!(!is_public_ip(ip(bad)), "{bad} must be refused");
        }
        for good in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111", "64:ff9b::808:808"] {
            assert!(is_public_ip(ip(good)), "{good} must be allowed");
        }
    }
}

#[cfg(test)]
mod s06_fetch_tests {
    use super::*;
    use axum::http::{header, StatusCode};
    use axum::{routing::get, Router};

    fn loopback_only(ip: std::net::IpAddr) -> bool {
        ip.is_loopback()
    }

    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn webfetch_refuses_local_hosts_and_parses_search_results() {
        let page = r#"<div class="result"><a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fdocs.rs%2Ftokio&amp;rut=x">Tokio <b>docs</b></a>
<a class="result__snippet" href="x">An async runtime for <b>Rust</b>.</a></div>
<div class="result"><a class="result__a" href="https://example.com/b">Second</a></div>"#;
        let r = parse_search_results(page, 8);
        assert_eq!(r[0], ("Tokio docs".into(), "https://docs.rs/tokio".into(), "An async runtime for Rust.".into()));
        assert_eq!(r[1].1, "https://example.com/b");
        assert_eq!(parse_search_results(page, 1).len(), 1);
        for url in ["http://127.0.0.1:9/", "http://localhost:9/", "http://[::1]:9/", "http://10.0.0.1/"] {
            let err = webfetch(url).await.unwrap_err().to_string();
            assert!(err.contains("refused"), "{url}: {err}");
        }
    }

    #[tokio::test]
    async fn every_redirect_is_checked_and_loops_stop() {
        let app = Router::new()
            .route("/start", get(|| async { (StatusCode::FOUND, [(header::LOCATION, "http://10.255.255.1/x")], "") }))
            .route("/loop", get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/loop")], "") }));
        let base = serve(app).await;
        let err = fetch_checked(&format!("{base}/start"), loopback_only).await.unwrap_err().to_string();
        assert!(err.contains("10.255.255.1"), "{err}");
        let err = fetch_checked(&format!("{base}/loop"), loopback_only).await.unwrap_err().to_string();
        assert!(err.contains("too many redirects"), "{err}");
    }

    #[tokio::test]
    async fn big_bodies_are_cut() {
        let app = Router::new().route("/big", get(|| async { "a".repeat(3_000_000) }));
        let base = serve(app).await;
        let out = fetch_checked(&format!("{base}/big"), loopback_only).await.unwrap();
        assert!(out.contains("only the start was read"), "size note missing");
    }

    /// `/skill install` gets the file whole, or a clear error — never a
    /// cut-off file or a web page's text.
    #[tokio::test]
    async fn raw_text_files_come_back_whole() {
        let big = format!("---\nname: big\n---\n{}\nLAST LINE\n", "rule line\n".repeat(3_000));
        let md = big.clone();
        let app = Router::new()
            .route("/big.md", get(move || async move { ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], md) }))
            .route("/blob", get(|| async { ([(header::CONTENT_TYPE, "text/html")], "<html><p>a page</p></html>") }))
            // No Content-Type header at all (axum adds one to a bare &str).
            .route("/notype", get(|| async { axum::response::Response::new(axum::body::Body::from("# plain file")) }))
            .route(
                "/notype-html",
                get(|| async { axum::response::Response::new(axum::body::Body::from("<!DOCTYPE html><p>x")) }),
            )
            .route("/pdf", get(|| async { ([(header::CONTENT_TYPE, "application/pdf")], "%PDF") }))
            .route("/bad", get(|| async { ([(header::CONTENT_TYPE, "text/plain")], vec![0xffu8, 0xfe, 0x41]) }));
        let base = serve(app).await;
        let got = fetch_raw_text_checked(&format!("{base}/big.md"), loopback_only).await.unwrap();
        assert!(big.len() > 20_000);
        assert_eq!(got, big, "not cut to the model's 20 000 bytes");
        let err = fetch_raw_text_checked(&format!("{base}/blob"), loopback_only).await.unwrap_err().to_string();
        assert!(err.contains("raw file"), "{err}");
        assert_eq!(fetch_raw_text_checked(&format!("{base}/notype"), loopback_only).await.unwrap(), "# plain file");
        let err = fetch_raw_text_checked(&format!("{base}/notype-html"), loopback_only).await.unwrap_err();
        assert!(err.to_string().contains("raw file"), "an untyped page is still a page");
        let err = fetch_raw_text_checked(&format!("{base}/pdf"), loopback_only).await.unwrap_err().to_string();
        assert!(err.contains("not a text file"), "{err}");
        let err = fetch_raw_text_checked(&format!("{base}/bad"), loopback_only).await.unwrap_err().to_string();
        assert!(err.contains("not UTF-8"), "{err}");
    }

    /// A page that offers a markdown copy is read from the copy; webfetch
    /// asks for markdown first; a front page points at its llms.txt.
    #[tokio::test]
    async fn markdown_copies_are_preferred() {
        let html = "<html><head><title>Shop</title></head><body><nav>menu menu</nav><p>Sale</p></body></html>";
        let app = Router::new()
            .route(
                "/",
                get(move || async move {
                    (
                        [(header::CONTENT_TYPE, "text/html"), (header::LINK, "</index.md>; rel=\"alternate\"; type=\"text/markdown\"")],
                        html,
                    )
                }),
            )
            .route("/index.md", get(|| async { ([(header::CONTENT_TYPE, "text/markdown")], "# Shop\n\nSale today.") }))
            .route(
                "/tagged",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "text/html")],
                        "<html><head><link rel='alternate' type='text/markdown' href='/tagged.md'></head><body>x</body></html>",
                    )
                }),
            )
            .route("/tagged.md", get(|| async { ([(header::CONTENT_TYPE, "text/markdown")], "tagged copy") }))
            // Offers a copy that turns out to be HTML: the page itself is read.
            .route(
                "/liar",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "text/html"), (header::LINK, "</liar.md>; rel=alternate; type=text/markdown")],
                        "<p>real page</p>",
                    )
                }),
            )
            .route("/liar.md", get(|| async { ([(header::CONTENT_TYPE, "text/html")], "<p>not markdown</p>") }))
            .route(
                "/negotiates",
                get(|headers: axum::http::HeaderMap| async move {
                    let wants_md = headers
                        .get(header::ACCEPT)
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|a| a.starts_with("text/markdown"));
                    if wants_md {
                        ([(header::CONTENT_TYPE, "text/markdown")], "# as markdown")
                    } else {
                        ([(header::CONTENT_TYPE, "text/html")], "<p>as html</p>")
                    }
                }),
            );
        let base = serve(app).await;
        let got = fetch_checked(&format!("{base}/"), loopback_only).await.unwrap();
        assert!(got.contains("# Shop\n\nSale today.") && !got.contains("menu"), "{got}");
        assert!(got.starts_with(&format!("[the page's markdown copy, {base}/index.md")), "{got}");
        assert!(fetch_checked(&format!("{base}/tagged"), loopback_only).await.unwrap().ends_with("tagged copy"));
        let liar = fetch_checked(&format!("{base}/liar"), loopback_only).await.unwrap();
        assert!(liar.contains("real page") && !liar.contains("not markdown"), "{liar}");
        assert_eq!(fetch_checked(&format!("{base}/negotiates"), loopback_only).await.unwrap(), "# as markdown");

        let site = Router::new()
            .route("/", get(|| async { ([(header::CONTENT_TYPE, "text/html")], "<p>home</p>") }))
            .route("/llms.txt", get(|| async { ([(header::CONTENT_TYPE, "text/plain")], "# Site\n\n- [a](/a.md)") }))
            .route("/about", get(|| async { ([(header::CONTENT_TYPE, "text/html")], "<p>about</p>") }));
        let site = serve(site).await;
        let home = fetch_checked(&format!("{site}/"), loopback_only).await.unwrap();
        assert!(home.contains(&format!("this site publishes {site}/llms.txt")), "{home}");
        let about = fetch_checked(&format!("{site}/about"), loopback_only).await.unwrap();
        assert!(!about.contains("llms.txt"), "only the front page looks: {about}");
    }

    #[test]
    fn markdown_offers_are_parsed() {
        assert_eq!(
            markdown_alternate(r#"</index.md>; rel="alternate"; type="text/markdown""#).as_deref(),
            Some("/index.md")
        );
        assert_eq!(
            markdown_alternate(
                r#"</a.woff2>; rel=preload; as="font", </index.md>; rel="alternate"; type="text/markdown""#
            )
            .as_deref(),
            Some("/index.md")
        );
        assert_eq!(markdown_alternate(r#"</feed>; rel="alternate"; type="application/rss+xml""#), None);
        assert_eq!(
            markdown_link_tag(
                r#"<head><link rel="alternate" type="text/markdown" href="https://bitrina.ru/index.md"/></head>"#
            )
            .as_deref(),
            Some("https://bitrina.ru/index.md")
        );
        assert_eq!(markdown_link_tag("<head><link rel=stylesheet href=a.css></head>"), None);
    }

    #[test]
    fn text_between_a_style_and_a_script_is_kept() {
        let text = html_to_text("<style>p{}</style><p>Hello</p><script>x()</script><p>World</p>");
        assert!(text.contains("Hello") && text.contains("World"), "{text}");
        assert!(!text.contains("p{}") && !text.contains("x()"), "{text}");
    }

    #[tokio::test]
    async fn non_html_bodies_are_not_stripped_and_binaries_are_refused() {
        let app = Router::new()
            .route(
                "/a.md",
                get(|| async { ([(header::CONTENT_TYPE, "text/markdown")], "# Title\n\n  <placeholder>\n") }),
            )
            .route("/j", get(|| async { ([(header::CONTENT_TYPE, "application/json")], r#"{"a":"<b>"}"#) }))
            .route("/p", get(|| async { ([(header::CONTENT_TYPE, "application/pdf")], "%PDF-1.7") }));
        let base = serve(app).await;
        let md = fetch_checked(&format!("{base}/a.md"), loopback_only).await.unwrap();
        assert!(md.starts_with("# Title\n\n  <placeholder>"), "{md}");
        let json = fetch_checked(&format!("{base}/j"), loopback_only).await.unwrap();
        assert_eq!(json, r#"{"a":"<b>"}"#);
        let err = fetch_checked(&format!("{base}/p"), loopback_only).await.unwrap_err().to_string();
        assert!(err.contains("application/pdf"), "{err}");
        assert_eq!(body_kind(""), BodyKind::Html);
        assert_eq!(body_kind("text/html; charset=utf-8"), BodyKind::Html);
    }
}

#[cfg(test)]
mod b43_tests {
    use super::*;

    #[test]
    fn entities_are_decoded_once_and_stray_brackets_are_fast() {
        assert_eq!(html_to_text("<p>&amp;lt;b&amp;gt; &lt;i&gt;</p>"), "&lt;b&gt; <i>");
        let started = std::time::Instant::now();
        let text = html_to_text(&"a<".repeat(100_000));
        assert_eq!(text.len(), 200_000);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    /// A bot-check page has no results either, but it is not "no results":
    /// only DuckDuckGo's own empty page may be reported as one.
    #[test]
    fn only_a_real_empty_page_counts_as_no_results() {
        assert!(is_empty_results_page(r#"<div class="no-results">No results.</div>"#));
        assert!(!is_empty_results_page("<html><body>Unfortunately, bots use DuckDuckGo too.</body></html>"));
        assert!(parse_search_results("<html><body>challenge</body></html>", 8).is_empty());
    }
}
