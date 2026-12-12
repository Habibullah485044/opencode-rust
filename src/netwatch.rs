//! Notices a lost internet connection while a reply is on its way.
//!
//! A connection that dies mid-reply says nothing: no reset arrives, so the
//! stream sat silent until the stall timeout, and the request was then sent
//! again (and retried) over the dead network — about a minute of "Thinking…"
//! after the Wi-Fi went. While a request is out, this opens a plain TCP
//! connection to the provider's host every 1.5 s; two misses in a row end
//! the reply at once.

use std::time::Duration;

/// Time between checks.
const EVERY: Duration = Duration::from_millis(1500);
/// A check that gets no connection within this counts as a miss.
const CONNECT: Duration = Duration::from_millis(2500);
/// Misses in a row that mean "offline": one lost packet is not.
const MISSES: u32 = 2;

/// The `host:port` to watch for `base_url`. `None` when a check could only
/// be wrong: a proxy in between (it is the proxy that must be reached, not
/// the host) or a URL without a host. A provider on this machine is watched
/// too: losing the internet never closes its port (a busy server still
/// takes the connection), but a crashed one does, and its reply is gone.
pub fn target(base_url: &str) -> Option<(String, u16)> {
    let proxied = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .any(|v| std::env::var(v).is_ok_and(|s| !s.trim().is_empty()));
    if proxied {
        return None;
    }
    let url = reqwest::Url::parse(base_url).ok()?;
    let host = url.host_str()?.trim_matches(['[', ']']).to_string();
    Some((host, url.port_or_known_default()?))
}

/// Can a TCP connection to `host:port` be opened (lookup included)?
async fn reachable(host: &str, port: u16) -> bool {
    matches!(tokio::time::timeout(CONNECT, tokio::net::TcpStream::connect((host, port))).await, Ok(Ok(_)))
}

/// Resolves, with the reason, once `target` has missed [`MISSES`] checks in
/// a row. Never resolves without a target. Meant for a `select!` beside the
/// request it guards: dropped with it.
pub async fn lost(target: Option<(String, u16)>) -> String {
    let Some((host, port)) = target else {
        return std::future::pending().await;
    };
    let mut misses = 0;
    loop {
        tokio::time::sleep(EVERY).await;
        if reachable(&host, port).await {
            misses = 0;
        } else {
            misses += 1;
            if misses >= MISSES {
                return format!("the internet connection was lost ({host}:{port} cannot be reached)");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watches_the_provider_host() {
        let t = |u: &str| target(u);
        if std::env::var("HTTPS_PROXY").is_ok() || std::env::var("https_proxy").is_ok() {
            return; // a proxied machine watches nothing
        }
        assert_eq!(t("https://api.example.com/v1"), Some(("api.example.com".into(), 443)));
        assert_eq!(t("http://10.0.0.5:11434/v1"), Some(("10.0.0.5".into(), 11434)));
        assert_eq!(t("http://localhost:11434/v1"), Some(("localhost".into(), 11434)));
        assert_eq!(t("http://[::1]:8080/v1"), Some(("::1".into(), 8080)));
        assert_eq!(t("not a url"), None);
    }

    #[tokio::test]
    async fn a_host_that_stops_answering_is_lost_within_seconds() {
        let port = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
        let t0 = std::time::Instant::now();
        let why = tokio::time::timeout(Duration::from_secs(10), lost(Some(("127.0.0.1".into(), port))))
            .await
            .expect("noticed");
        assert!(why.contains("internet connection was lost"), "{why}");
        assert!(t0.elapsed() < Duration::from_secs(9), "{:?}", t0.elapsed());
    }

    #[tokio::test]
    async fn a_host_that_answers_is_never_lost() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                drop(sock);
            }
        });
        let res = tokio::time::timeout(Duration::from_secs(5), lost(Some(("127.0.0.1".into(), port)))).await;
        assert!(res.is_err(), "still up: {res:?}");
        assert!(tokio::time::timeout(Duration::from_millis(50), lost(None)).await.is_err());
    }
}
