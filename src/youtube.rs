pub mod catalog;
pub mod client;
pub mod components;
pub mod diagnose;
pub mod download;
pub mod external;
pub mod fallback;
pub mod formats;
pub mod mirrors;
pub mod session;
pub mod solver;

use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::Duration;
use url::Url;

static YOUTUBE_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(https?://)?(www\.)?(youtube\.com/watch\?v=[\w-]{6,}.*|youtu\.be/[\w-]{6,}.*|youtube\.com/shorts/[\w-]{6,}.*|youtube\.com/playlist\?list=[\w-]{6,}.*)").unwrap()
});
static PLAYLIST_VIDEO_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:"videoId"\s*:\s*"|"videoId":"|watch\?v=)([\w-]{11})"#).unwrap()
});
static HTML_TITLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<title>(.*?)</title>").unwrap());

pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";

pub type ProgressCallback = Arc<dyn Fn(String) + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttemptReport {
    pub source: String,
    pub ok: bool,
    pub elapsed_ms: u64,
    pub detail: String,
}

#[derive(Clone)]
pub struct DownloadOptions {
    pub cancellation: Option<Arc<AtomicBool>>,
    pub progress: Option<ProgressCallback>,
    pub cookies: Option<PathBuf>,
    pub proxy: Option<String>,
    pub allow_ytdlp: bool,
    pub allow_catalog: bool,
    pub total_budget: Duration,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            cancellation: None,
            progress: None,
            cookies: None,
            proxy: None,
            allow_ytdlp: false,
            allow_catalog: false,
            total_budget: Duration::from_secs(90),
        }
    }
}

impl DownloadOptions {
    pub fn from_env() -> Self {
        let mut opts = Self::default();
        if let Some(v) = std::env::var_os("DLYT_YTDLP") {
            let s = v.to_string_lossy();
            let t = s.trim().to_ascii_lowercase();
            if !t.is_empty() && !matches!(t.as_str(), "0" | "false" | "no" | "off") {
                opts.allow_ytdlp = true;
            }
        }
        if let Ok(v) = std::env::var("DLYT_COOKIES") {
            let v = v.trim();
            if !v.is_empty() {
                opts.cookies = Some(PathBuf::from(v));
            }
        }
        if let Ok(v) = std::env::var("DLYT_PROXY") {
            let v = v.trim();
            if !v.is_empty() {
                opts.proxy = Some(v.to_string());
            }
        }
        if let Ok(v) = std::env::var("DLYT_ALLOW_CATALOG") {
            let t = v.trim().to_ascii_lowercase();
            if matches!(t.as_str(), "1" | "true" | "yes" | "on") {
                opts.allow_catalog = true;
            }
        }
        if let Ok(v) = std::env::var("DLYT_DOWNLOAD_BUDGET_SECS")
            && let Ok(secs) = v.trim().parse::<u64>()
            && secs > 0
        {
            opts.total_budget = Duration::from_secs(secs);
        }
        opts
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancellation
            .as_ref()
            .map(|t| t.load(Ordering::Relaxed))
            .unwrap_or(false)
    }

    pub fn report(&self, message: &str) {
        if let Some(cb) = &self.progress {
            cb(message.to_string());
        }
    }
}

#[derive(Debug, Clone)]
pub struct DownloadedAudio {
    pub path: PathBuf,
    pub title: String,
    pub channel: String,
    pub source_url: String,
    pub source_id: String,
    pub duration_seconds: Option<f32>,
    pub description: String,
    pub source: String,
    pub substituted: bool,
    pub attempts: Vec<AttemptReport>,
}

#[derive(Debug, Clone)]
pub struct PlaylistEntry {
    pub url: String,
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone)]
pub struct Playlist {
    pub title: String,
    pub entries: Vec<PlaylistEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UrlIntent {
    pub is_playlist: bool,
    pub has_list_param: bool,
}

pub fn youtube_regex() -> Regex {
    YOUTUBE_URL_RE.clone()
}
pub fn valid_youtube_url(text: &str) -> bool {
    YOUTUBE_URL_RE.is_match(text.trim())
}

pub fn classify_youtube_url(url: &str) -> UrlIntent {
    let u = url.trim();
    let Ok(p) = Url::parse(u) else {
        return UrlIntent {
            is_playlist: false,
            has_list_param: false,
        };
    };
    let has_list = p.query_pairs().any(|(k, v)| k == "list" && !v.is_empty());
    let is_playlist = (p
        .host_str()
        .unwrap_or("")
        .eq_ignore_ascii_case("youtube.com")
        || p.host_str()
            .unwrap_or("")
            .eq_ignore_ascii_case("www.youtube.com"))
        && p.path().to_lowercase().starts_with("/playlist")
        || has_list;
    UrlIntent {
        is_playlist,
        has_list_param: has_list,
    }
}

/// True when the link identifies both a video and a playlist, so the user
/// should choose between downloading the current track or the whole playlist.
pub fn playlist_choice_needed(url: &str) -> bool {
    classify_youtube_url(url).is_playlist && !extract_youtube_id(url).is_empty()
}

pub fn strip_playlist_from_watch_url(url: &str) -> String {
    let Ok(mut p) = Url::parse(url.trim()) else {
        return url.trim().to_string();
    };
    let kept: Vec<(String, String)> = p
        .query_pairs()
        .filter(|(k, _)| !["list", "index", "start_radio", "radio", "pp"].contains(&k.as_ref()))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    p.set_query(None);
    if !kept.is_empty() {
        let mut ser = p.query_pairs_mut();
        for (k, v) in kept {
            ser.append_pair(&k, &v);
        }
    }
    p.to_string()
}

pub fn extract_youtube_id(url: &str) -> String {
    let u = url.trim();
    let Ok(p) = Url::parse(u) else {
        return String::new();
    };
    let host = p.host_str().unwrap_or("").to_lowercase();
    if host.contains("youtu.be") {
        return p
            .path()
            .trim_start_matches('/')
            .split('/')
            .next()
            .unwrap_or("")
            .to_string();
    }
    if let Some((_, v)) = p.query_pairs().find(|(k, _)| k == "v")
        && !v.is_empty()
    {
        return v.into_owned();
    }
    let path = p.path();
    if let Some(rest) = path
        .to_lowercase()
        .strip_prefix("/shorts/")
        .and_then(|_| path.get(8..))
        .or_else(|| {
            if path.to_lowercase().starts_with("/shorts/") {
                Some(&path[8..])
            } else {
                None
            }
        })
    {
        return rest.split('/').next().unwrap_or("").to_string();
    }
    // /embed/{id} or /live/{id}
    for prefix in ["/embed/", "/live/"] {
        if path.to_lowercase().starts_with(prefix) {
            return path[prefix.len()..]
                .split('/')
                .next()
                .unwrap_or("")
                .to_string();
        }
    }
    String::new()
}

pub fn extract_playlist_id(url: &str) -> String {
    let Ok(p) = Url::parse(url.trim()) else {
        return String::new();
    };
    p.query_pairs()
        .find(|(k, _)| k == "list")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

pub fn canonical_video_url(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

pub async fn download_audio(url: &str, work_dir: &Path) -> Result<DownloadedAudio> {
    download_audio_with_options(url, work_dir, &DownloadOptions::from_env()).await
}

pub async fn download_audio_with_options(
    url: &str,
    work_dir: &Path,
    options: &DownloadOptions,
) -> Result<DownloadedAudio> {
    fallback::download_audio(url, work_dir, options).await
}

pub(crate) fn http_client_short() -> Result<reqwest::Client> {
    static CLIENT: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();
    let built = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| e.to_string())
    });
    match built {
        Ok(client) => Ok(client.clone()),
        Err(err) => Err(anyhow::anyhow!("build YouTube HTTP client: {err}")),
    }
}

pub(crate) fn extension_from_mime(mime: &str, container: &str) -> &'static str {
    let x = format!("{mime} {container}").to_lowercase();
    if x.contains("webm") {
        "webm"
    } else if x.contains("mp4") || x.contains("m4a") || x.contains("aac") {
        "m4a"
    } else if x.contains("ogg") || x.contains("opus") {
        "ogg"
    } else if x.contains("mp3") {
        "mp3"
    } else if x.contains("flac") {
        "flac"
    } else {
        "m4a"
    }
}

fn s(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}
fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

trait IfEmptyOwned {
    fn if_empty_owned(self, other: String) -> String;
}
impl IfEmptyOwned for String {
    fn if_empty_owned(self, other: String) -> String {
        if self.is_empty() { other } else { self }
    }
}

pub async fn list_playlist(url: &str) -> Result<Playlist> {
    let id = extract_playlist_id(url);
    if id.is_empty() {
        anyhow::bail!("not a YouTube playlist URL");
    }
    match list_playlist_innertube(&id).await {
        Ok(p) if !p.entries.is_empty() => return Ok(p),
        _ => {}
    }
    match list_playlist_invidious(&id).await {
        Ok(p) if !p.entries.is_empty() => return Ok(p),
        _ => {}
    }
    list_playlist_html(&id).await
}

fn playlist_browse_body(browse_id: Option<&str>, continuation: Option<&str>) -> Value {
    let mut body = serde_json::json!({
        "context": {
            "client": {
                "clientName": "WEB",
                "clientVersion": "2.20240726.00.00",
                "hl": "en",
                "gl": "US"
            }
        }
    });
    if let Some(id) = browse_id {
        body["browseId"] = Value::String(format!("VL{id}"));
    }
    if let Some(token) = continuation {
        body["continuation"] = Value::String(token.to_string());
    }
    body
}

async fn playlist_browse(client: &reqwest::Client, body: &Value) -> Result<Value> {
    let response = client
        .post("https://www.youtube.com/youtubei/v1/browse?prettyPrint=false")
        .header("Content-Type", "application/json")
        .header("X-YouTube-Client-Name", "1")
        .header("X-YouTube-Client-Version", "2.20240726.00.00")
        .header("Origin", "https://www.youtube.com")
        .header("Referer", "https://www.youtube.com/")
        .header("Accept-Language", "en-US,en;q=0.9")
        .json(body)
        .send()
        .await
        .context("playlist browse request")?
        .error_for_status()
        .context("playlist browse HTTP")?;
    response.json().await.context("playlist browse JSON")
}

fn valid_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn push_playlist_entry(
    entries: &mut Vec<PlaylistEntry>,
    seen: &mut BTreeSet<String>,
    id: &str,
    title: String,
) {
    let id = id.trim();
    if !valid_video_id(id) || !seen.insert(id.to_string()) {
        return;
    }
    entries.push(PlaylistEntry {
        url: canonical_video_url(id),
        id: id.to_string(),
        title,
    });
}

/// Walk a browse response for both the legacy `playlistVideoRenderer` shape and
/// the current `lockupViewModel` shape.
fn collect_playlist_entries(
    value: &Value,
    entries: &mut Vec<PlaylistEntry>,
    seen: &mut BTreeSet<String>,
) {
    match value {
        Value::Object(map) => {
            if let Some(v) = map.get("playlistVideoRenderer") {
                let id = s(v, "videoId");
                let title = v
                    .pointer("/title/runs/0/text")
                    .or_else(|| v.pointer("/title/simpleText"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                push_playlist_entry(entries, seen, &id, title);
            }
            if let Some(v) = map.get("lockupViewModel") {
                let content_type = s(v, "contentType");
                if content_type.is_empty() || content_type.contains("VIDEO") {
                    let id = s(v, "contentId");
                    let title = v
                        .pointer("/metadata/lockupMetadataViewModel/title/content")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    push_playlist_entry(entries, seen, &id, title);
                }
            }
            for child in map.values() {
                collect_playlist_entries(child, entries, seen);
            }
        }
        Value::Array(items) => {
            for child in items {
                collect_playlist_entries(child, entries, seen);
            }
        }
        _ => {}
    }
}

fn find_continuation(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => {
            if let Some(token) = map
                .get("continuationCommand")
                .and_then(|v| v.get("token"))
                .and_then(Value::as_str)
                && !token.is_empty()
            {
                return Some(token.to_string());
            }
            map.values().find_map(find_continuation)
        }
        Value::Array(items) => items.iter().find_map(find_continuation),
        _ => None,
    }
}

async fn list_playlist_innertube(id: &str) -> Result<Playlist> {
    let client = http_client_short()?;
    let first = playlist_browse(&client, &playlist_browse_body(Some(id), None)).await?;
    let title = first
        .pointer("/metadata/playlistMetadataRenderer/title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let mut entries = Vec::new();
    let mut seen = BTreeSet::new();
    collect_playlist_entries(&first, &mut entries, &mut seen);

    let mut token = find_continuation(&first);
    let mut used_tokens = BTreeSet::new();
    while let Some(current) = token.take() {
        if entries.len() >= 5000 || !used_tokens.insert(current.clone()) {
            break;
        }
        let page = match playlist_browse(&client, &playlist_browse_body(None, Some(&current))).await
        {
            Ok(page) => page,
            Err(_) => break,
        };
        let before = entries.len();
        collect_playlist_entries(&page, &mut entries, &mut seen);
        if entries.len() == before {
            // A token that yields no new entries is not useful; keep whatever
            // was extracted so far rather than looping on it.
            break;
        }
        token = find_continuation(&page);
    }

    if entries.is_empty() {
        anyhow::bail!("no entries could be extracted from the YouTube playlist response");
    }
    Ok(Playlist {
        title: if title.is_empty() {
            "Playlist".into()
        } else {
            title
        },
        entries,
    })
}

async fn list_playlist_invidious(id: &str) -> Result<Playlist> {
    let client = http_client_short()?;
    let instances = mirrors::invidious_instance_urls(&client).await;
    for base in instances.into_iter().take(8) {
        let data = match client
            .get(format!("{base}/api/v1/playlists/{id}"))
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => continue,
        };
        let data = match data.error_for_status() {
            Ok(r) => r,
            Err(_) => continue,
        };
        let data: Value = match data.json().await {
            Ok(v) => v,
            Err(_) => continue,
        };
        let mut entries = Vec::new();
        let mut seen = BTreeSet::new();
        for v in data
            .get("videos")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let vid = s(&v, "videoId").if_empty_owned(s(&v, "id"));
            if vid.is_empty() || !seen.insert(vid.clone()) {
                continue;
            }
            entries.push(PlaylistEntry {
                url: canonical_video_url(&vid),
                id: vid,
                title: s(&v, "title"),
            });
        }
        if !entries.is_empty() {
            return Ok(Playlist {
                title: s(&data, "title").if_empty_owned("Playlist".into()),
                entries,
            });
        }
    }
    anyhow::bail!("no invidious playlist result")
}

async fn list_playlist_html(id: &str) -> Result<Playlist> {
    static HTML_CLIENT: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();
    let client = match HTML_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| e.to_string())
    }) {
        Ok(client) => client.clone(),
        Err(err) => return Err(anyhow::anyhow!("build playlist HTTP client: {err}")),
    };
    let url = format!("https://www.youtube.com/playlist?list={id}");
    let html = client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let mut seen = BTreeSet::new();
    let mut entries = Vec::new();
    for cap in PLAYLIST_VIDEO_RE.captures_iter(&html) {
        let vid = cap[1].to_string();
        if vid == id || !seen.insert(vid.clone()) {
            continue;
        }
        entries.push(PlaylistEntry {
            url: canonical_video_url(&vid),
            id: vid,
            title: String::new(),
        });
    }
    let title = HTML_TITLE_RE
        .captures(&html)
        .map(|c| {
            html_unescape(&c[1])
                .trim_end_matches("- YouTube")
                .trim()
                .to_string()
        })
        .filter(|x| !x.is_empty())
        .unwrap_or_else(|| "Playlist".into());
    if entries.is_empty() {
        anyhow::bail!(
            "no entries could be extracted; playlist may be private, empty, or YouTube returned a consent/restriction page"
        );
    }
    Ok(Playlist { title, entries })
}
