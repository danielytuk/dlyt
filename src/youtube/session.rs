use anyhow::{Context, Result, anyhow};
use regex::Regex;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

static VISITOR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""VISITOR_DATA":"([^"]{20,})""#).unwrap());

const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";
const VISITOR_TTL_LONG: Duration = Duration::from_secs(7 * 24 * 3600);
const VISITOR_TTL_SHORT: Duration = Duration::from_secs(3600);
const REROLL_WINDOW: Duration = Duration::from_secs(6 * 3600);

#[derive(Debug)]
struct SessionState {
    visitor: Option<String>,
    visitor_until: Instant,
    rerolls: Vec<Instant>,
    cooldown_until: Option<Instant>,
    wall_count: u32,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            visitor: None,
            visitor_until: Instant::now(),
            rerolls: Vec::new(),
            cooldown_until: None,
            wall_count: 0,
        }
    }
}

static SESSION: OnceLock<Mutex<SessionState>> = OnceLock::new();

fn session() -> &'static Mutex<SessionState> {
    SESSION.get_or_init(|| Mutex::new(SessionState::default()))
}

fn visitor_ttl(v: &str) -> Duration {
    // TubeHaus observed that the short identity from the bare visitor_id call
    // can lead to streams being cut off; the signed home-page identity is long.
    if v.len() >= 200 {
        VISITOR_TTL_LONG
    } else {
        VISITOR_TTL_SHORT
    }
}

async fn fetch_visitor(client: &reqwest::Client) -> Option<String> {
    if let Ok(resp) = client
        .get("https://www.youtube.com/?hl=en&gl=US&persist_gl=1&persist_hl=1")
        .header("User-Agent", BROWSER_UA)
        .header("Accept-Language", "en-US,en;q=0.9")
        .header("Accept-Encoding", "gzip")
        .header("X-Browser-Channel", "stable")
        .header("X-Browser-Year", "2026")
        .send()
        .await
        && let Ok(body) = resp.text().await
        && let Some(cap) = VISITOR_RE.captures(&body)
    {
        return Some(cap[1].to_string());
    }

    // Fallback: the visitor_id endpoint. This identity is shorter and is kept
    // for only an hour, but it is better than sending no identity at all.
    let body = serde_json::json!({
        "context": {"client": {
            "clientName": "WEB",
            "clientVersion": "2.20261210.10.00",
            "hl": "en",
            "gl": "US"
        }}
    });
    let resp = client
        .post("https://www.youtube.com/youtubei/v1/visitor_id?prettyPrint=false")
        .header("User-Agent", BROWSER_UA)
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
        .ok()?;
    let value: serde_json::Value = resp.json().await.ok()?;
    value
        .pointer("/responseContext/visitorData")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// Return the current visitor identity, refreshing it when it has expired.
pub async fn visitor(client: &reqwest::Client) -> Option<String> {
    {
        let state = session().lock().await;
        if let Some(v) = &state.visitor
            && Instant::now() < state.visitor_until
        {
            return Some(v.clone());
        }
    }
    let fresh = fetch_visitor(client).await;
    let mut state = session().lock().await;
    if let Some(v) = fresh {
        state.visitor_until = Instant::now() + visitor_ttl(&v);
        state.visitor = Some(v.clone());
        Some(v)
    } else {
        // Keep using a stale identity rather than dropping it entirely.
        state.visitor.clone()
    }
}

/// Force-fetch a new visitor identity, e.g. after a stream URL returns 403.
pub async fn refresh_visitor(client: &reqwest::Client) -> bool {
    let Some(v) = fetch_visitor(client).await else {
        return false;
    };
    let mut state = session().lock().await;
    state.visitor_until = Instant::now() + visitor_ttl(&v);
    state.visitor = Some(v);
    true
}

/// Replace a walled identity. At most twice per six hours so a walled network
/// cannot loop forever.
pub async fn reroll(client: &reqwest::Client) -> bool {
    let now = Instant::now();
    {
        let mut state = session().lock().await;
        state
            .rerolls
            .retain(|t| now.duration_since(*t) < REROLL_WINDOW);
        if state.rerolls.len() >= 2 {
            return false;
        }
    }
    let Some(v) = fetch_visitor(client).await else {
        return false;
    };
    let mut state = session().lock().await;
    state.rerolls.push(now);
    state.visitor_until = now + visitor_ttl(&v);
    state.visitor = Some(v);
    true
}

pub async fn note_bot_wall() {
    let mut state = session().lock().await;
    let wait = 60u64
        .saturating_mul(1u64 << state.wall_count.min(5))
        .min(1800);
    state.cooldown_until = Some(Instant::now() + Duration::from_secs(wait));
    state.wall_count = state.wall_count.saturating_add(1);
}

pub async fn note_success() {
    let mut state = session().lock().await;
    state.cooldown_until = None;
    state.wall_count = 0;
}

pub async fn in_cooldown() -> bool {
    let state = session().lock().await;
    state
        .cooldown_until
        .map(|until| Instant::now() < until)
        .unwrap_or(false)
}

/// Parse a Netscape `cookies.txt` file or a raw `name=value; ...` header.
/// Only cookies for YouTube/Google domains are returned.
pub fn load_cookie_header(path: &Path) -> Result<String> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read cookies file {}", path.display()))?;
    let mut cookies: BTreeMap<String, String> = BTreeMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
        if line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() >= 7 {
            let domain = parts[0].to_ascii_lowercase();
            if !(domain.ends_with("youtube.com") || domain.ends_with("google.com")) {
                continue;
            }
            let name = parts[5].trim();
            let value = parts[6].trim();
            if !name.is_empty() {
                cookies.insert(name.to_string(), value.to_string());
            }
        } else if line.contains('=') {
            for pair in line.split(';') {
                if let Some((name, value)) = pair.trim().split_once('=')
                    && !name.trim().is_empty()
                {
                    cookies.insert(name.trim().to_string(), value.trim().to_string());
                }
            }
        }
    }
    if cookies.is_empty() {
        return Err(anyhow!(
            "no YouTube/Google cookies found in {}",
            path.display()
        ));
    }
    Ok(cookies
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_netscape_and_raw_cookies() {
        let dir = std::env::temp_dir().join(format!("dlyt-cookie-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let netscape = dir.join("cookies.txt");
        std::fs::write(
            &netscape,
            "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSID\tabc\n.example.com\tTRUE\t/\tFALSE\t0\tOTHER\tx\n",
        )
        .unwrap();
        let header = load_cookie_header(&netscape).unwrap();
        assert_eq!(header, "SID=abc");

        let raw = dir.join("raw.txt");
        std::fs::write(&raw, "A=1; B=2").unwrap();
        assert_eq!(load_cookie_header(&raw).unwrap(), "A=1; B=2");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
