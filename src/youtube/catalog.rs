//! Opt-in substitute-recording catalog: NetEase (via Meting), JioSaavn and
//! optional Monochrome. Results are only accepted on strict title/artist and
//! duration matches, and every result is marked `substituted = true` so the
//! caller can clearly label it as a substitute recording.

use super::download::download_stream_with_expected;
use crate::youtube::{
    DownloadOptions, DownloadedAudio, ProgressCallback, USER_AGENT, canonical_video_url,
};
use anyhow::{Context, Result, anyhow, bail};
use des::TdesEde3;
use des::cipher::{Block, BlockCipherDecrypt, KeyInit};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use unicode_normalization::UnicodeNormalization;

const OEMBED: &str = "https://www.youtube.com/oembed?format=json&url=";
const WATCH: &str = "https://www.youtube.com/watch?v=";
const NETEASE_SEARCH: &str = "https://music.163.com/api/search/get";
const JIOSAAVN_API: &str = "https://www.jiosaavn.com/api.php";
const JIOSAAVN_KEY: &[u8] = b"38346591";
const MONOCHROME_API: &str = "https://apiv2.monochrome.st";
const MAX_TRIES: usize = 5;
const CATALOG_MIN_BYTES: u64 = 100_000;

fn http_client() -> Result<reqwest::Client> {
    static CLIENT: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();
    let built = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(|e| e.to_string())
    });
    match built {
        Ok(client) => Ok(client.clone()),
        Err(err) => Err(anyhow!("build catalog HTTP client: {err}")),
    }
}

fn long_client() -> Result<reqwest::Client> {
    static CLIENT: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();
    let built = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(std::time::Duration::from_secs(300))
            .build()
            .map_err(|e| e.to_string())
    });
    match built {
        Ok(client) => Ok(client.clone()),
        Err(err) => Err(anyhow!("build catalog download client: {err}")),
    }
}

fn env_truthy(key: &str) -> bool {
    matches!(
        std::env::var(key)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

struct CatalogMeta {
    title: String,
    author: String,
    duration: Option<f32>,
}

async fn fetch_meta(client: &reqwest::Client, id: &str) -> Result<CatalogMeta> {
    let url = format!(
        "{OEMBED}{}",
        url::form_urlencoded::byte_serialize(format!("{WATCH}{id}").as_bytes()).collect::<String>()
    );
    let data = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .context("music: oEmbed request")?
        .error_for_status()
        .context("music: oEmbed HTTP")?
        .json::<Value>()
        .await
        .context("music: oEmbed JSON")?;
    let title = data
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let author = data
        .get("author_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if title.is_empty() {
        bail!("music: no video title from oEmbed");
    }
    // Best-effort length from the watch page; the match is still checked by
    // title/artist when YouTube does not expose it here.
    let mut duration = None;
    if let Ok(resp) = client
        .get(format!("{WATCH}{id}"))
        .header("Accept", "text/html")
        .header("Accept-Language", "en-US,en;q=0.9")
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        && let Ok(body) = resp.text().await
    {
        static LEN_RE: OnceLock<Regex> = OnceLock::new();
        let re = LEN_RE.get_or_init(|| Regex::new(r#""lengthSeconds":"(\d+)""#).unwrap());
        if let Some(cap) = re.captures(&body)
            && let Ok(secs) = cap[1].parse::<f32>()
            && secs > 0.0
        {
            duration = Some(secs);
        }
    }
    Ok(CatalogMeta {
        title,
        author,
        duration,
    })
}

/// Lowercase, punctuation-free words with brackets, accents and noise tokens
/// removed, mirroring the reference catalogue matcher.
pub fn words(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    static BRACKETS: OnceLock<Regex> = OnceLock::new();
    static FEAT: OnceLock<Regex> = OnceLock::new();
    static MV: OnceLock<Regex> = OnceLock::new();
    static NOISE: OnceLock<Regex> = OnceLock::new();
    static TOKEN: OnceLock<Regex> = OnceLock::new();
    let brackets = BRACKETS.get_or_init(|| Regex::new(r"\([^)]*\)|\[[^\]]*\]").unwrap());
    let feat = FEAT.get_or_init(|| Regex::new(r"\b(?:feat|ft)\b\.?").unwrap());
    let mv = MV.get_or_init(|| Regex::new(r"\bm\s*/\s*v\b").unwrap());
    let noise = NOISE.get_or_init(|| {
        Regex::new(r"\b(?:official|video|music|lyrics?|audio|hd|hq|remaster(?:ed)?|mv|4k)\b")
            .unwrap()
    });
    let token = TOKEN.get_or_init(|| Regex::new(r"[a-z0-9]+").unwrap());
    let stripped = brackets.replace_all(&lower, " ");
    let stripped = feat.replace_all(&stripped, " ");
    let stripped = mv.replace_all(&stripped, " ");
    let stripped = noise.replace_all(&stripped, " ");
    // Strip accents/diacritics, then keep ASCII words like the reference.
    let mut ascii = String::with_capacity(stripped.len());
    for ch in stripped.nfd().filter(|c| !is_combining(*c)) {
        if ch.is_ascii() {
            ascii.push(ch.to_ascii_lowercase());
        } else {
            ascii.push(' ');
        }
    }
    let stop = [
        "the", "a", "an", "and", "of", "to", "in", "on", "for", "with", "by", "vevo", "topic",
    ];
    token
        .find_iter(&ascii)
        .map(|m| m.as_str())
        .filter(|w| !stop.contains(w))
        .map(str::to_string)
        .collect()
}

fn is_combining(c: char) -> bool {
    // Combining Diacritical Marks and common extended blocks.
    matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

fn is_channel(author: &str) -> bool {
    let marks = [
        "vevo",
        "records",
        "record",
        "music",
        "official",
        "label",
        "entertainment",
        "media",
        "films",
        "film",
        "studios",
        "studio",
        "tv",
        "network",
        "warner",
        "universal",
        "sony",
        "series",
        "tseries",
        "saregama",
        "zeemusic",
        "tips",
    ];
    let words = words(author);
    words.iter().any(|w| marks.contains(&w.as_str()))
}

fn is_noise(candidate: &str, video_title: &str) -> bool {
    static NOISE_RE: OnceLock<Regex> = OnceLock::new();
    static TITLE_WORD: OnceLock<Regex> = OnceLock::new();
    let re = NOISE_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(karaoke|instrumental|tribute|nightcore|slowed|reverb|8d|lofi|lo-fi|mashup|ringtone|made famous|originally performed|piano version|acoustic version|cover)\b").unwrap()
    });
    let Some(cap) = re.captures(candidate) else {
        return false;
    };
    let matched = cap[1].to_ascii_lowercase();
    let title_re = TITLE_WORD.get_or_init(|| {
        Regex::new(r"(?i)\b(karaoke|instrumental|tribute|nightcore|slowed|reverb|8d|lofi|lo-fi|mashup|ringtone|made famous|originally performed|piano version|acoustic version|cover)\b").unwrap()
    });
    !title_re
        .find_iter(video_title)
        .any(|m| m.as_str().eq_ignore_ascii_case(&matched))
}

#[derive(Debug, Clone, Copy)]
struct MatchScore {
    score: f32,
    sure: bool,
}

/// Rank a candidate against the video title/author using the reference rules.
/// `require_artist` is true for JioSaavn/Monochrome; NetEase keeps such matches
/// as review-tier unless the channel/artist confirms them.
fn score_candidate(
    name: &str,
    artist: &str,
    candidate_title: &str,
    meta: &CatalogMeta,
    require_artist: bool,
) -> Option<MatchScore> {
    let want = words(&meta.title);
    let who = words(&meta.author);
    if want.is_empty() {
        return None;
    }
    if is_noise(name, &meta.title) {
        return None;
    }
    let name_words = words(name);
    if name_words.is_empty() {
        return None;
    }
    let want_set: BTreeSet<&str> = want.iter().map(String::as_str).collect();
    if name_words.iter().any(|w| !want_set.contains(w.as_str())) {
        return None;
    }
    let artist_words = words(artist);
    let artist_set: BTreeSet<&str> = artist_words.iter().map(String::as_str).collect();
    let mut said: BTreeSet<&str> = name_words.iter().map(String::as_str).collect();
    said.extend(artist_set.iter().copied());
    let explained = said.intersection(&want_set).count() as f32 / want.len() as f32;
    if explained < 0.7 {
        return None;
    }
    let channel_label = who.is_empty() || is_channel(&meta.author);
    let artist_match = !artist_words.is_empty()
        && artist_words
            .iter()
            .any(|w| want_set.contains(w.as_str()) || who.contains(w));
    if require_artist && !artist_match && !channel_label {
        return None;
    }
    let mut score = explained * 40.0;
    if artist_match {
        score += 20.0;
    }
    if name_words.iter().map(String::len).sum::<usize>() >= 4 {
        score += 10.0;
    }
    // A catalogue result is "sure" only when the artist is confirmed by the
    // title/channel or the channel is an obvious label rather than an artist.
    let sure = artist_match || channel_label;
    let _ = candidate_title;
    Some(MatchScore { score, sure })
}

fn duration_tolerance(duration_secs: f32) -> f32 {
    (duration_secs * 0.35).round().max(25.0)
}

fn duration_close(meta: &CatalogMeta, candidate_secs: Option<f32>) -> Result<()> {
    if let (Some(expected), Some(candidate)) = (meta.duration, candidate_secs.filter(|d| *d > 0.0))
    {
        let tolerance = duration_tolerance(expected);
        if (candidate - expected).abs() > tolerance {
            bail!("length {:.0}s is not {:.0}s", candidate, expected);
        }
    }
    Ok(())
}

async fn download_catalog_file(
    client: &reqwest::Client,
    url: &str,
    output: &Path,
    headers: &[(String, String)],
    cancellation: Option<Arc<AtomicBool>>,
    progress: Option<ProgressCallback>,
) -> Result<()> {
    let size =
        download_stream_with_expected(client, url, output, headers, cancellation, progress, None)
            .await?;
    if size < CATALOG_MIN_BYTES {
        let _ = std::fs::remove_file(output);
        bail!("file is too small ({size} bytes)");
    }
    Ok(())
}

fn http_referer(url: &str) -> Vec<(String, String)> {
    vec![
        ("Referer".to_string(), url.to_string()),
        ("Accept".to_string(), "*/*".to_string()),
    ]
}

fn json_str<'a>(v: &'a Value, keys: &[&str]) -> &'a str {
    for key in keys {
        if let Some(s) = v.get(*key).and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            return s;
        }
    }
    ""
}

fn json_num(v: &Value, keys: &[&str]) -> Option<f64> {
    for key in keys {
        if let Some(x) = v.get(*key) {
            if let Some(n) = x.as_f64() {
                return Some(n);
            }
            if let Some(n) = x.as_str().and_then(|s| s.trim().parse::<f64>().ok()) {
                return Some(n);
            }
        }
    }
    None
}

fn json_truthy(v: &Value, key: &str) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn html_unescape(s: &str) -> String {
    let mut out = s
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    // Common numeric entities.
    static NUM: OnceLock<Regex> = OnceLock::new();
    let re = NUM.get_or_init(|| Regex::new(r"&#(x?[0-9a-fA-F]+);").unwrap());
    out = re
        .replace_all(&out, |caps: &regex::Captures| {
            let raw = &caps[1];
            let code = if let Some(hex) = raw.strip_prefix('x').or_else(|| raw.strip_prefix('X')) {
                u32::from_str_radix(hex, 16).ok()
            } else {
                raw.parse::<u32>().ok()
            };
            code.and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| caps[0].to_string())
        })
        .to_string();
    out
}

// ---------------------------------------------------------------------------
// NetEase + Meting
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct NeteaseSong {
    id: String,
    name: String,
    artist: String,
    duration: Option<f32>,
}

async fn netease_search(client: &reqwest::Client, query: &str) -> Result<Vec<NeteaseSong>> {
    let mut url = url::Url::parse(NETEASE_SEARCH)?;
    url.query_pairs_mut()
        .append_pair("type", "1")
        .append_pair("limit", "10")
        .append_pair("offset", "0")
        .append_pair("s", query);
    let data = client
        .get(url)
        .header("Referer", "https://music.163.com/")
        .header("Accept", "application/json")
        .send()
        .await
        .context("netease search request")?
        .error_for_status()
        .context("netease search HTTP")?
        .json::<Value>()
        .await
        .context("netease search JSON")?;
    let mut out = Vec::new();
    for row in data
        .pointer("/result/songs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let Some(id_val) = row.get("id") else {
            continue;
        };
        let id = id_val
            .as_i64()
            .map(|n| n.to_string())
            .or_else(|| id_val.as_str().map(str::to_string))
            .unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let name = row
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let artist = row
            .get("artists")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|a| a.get("name").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" ");
        let duration = row
            .get("duration")
            .and_then(Value::as_f64)
            .filter(|ms| *ms > 0.0)
            .map(|ms| (ms / 1000.0).round() as f32);
        out.push(NeteaseSong {
            id,
            name,
            artist,
            duration,
        });
    }
    Ok(out)
}

fn meting_endpoints() -> Vec<String> {
    if let Ok(v) = std::env::var("DLYT_METING_URL") {
        let list: Vec<String> = v
            .split([',', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if !list.is_empty() {
            return list;
        }
    }
    if let Ok(v) = std::env::var("MUSIC_PARSER_URLS") {
        let list: Vec<String> = v
            .split([',', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if !list.is_empty() {
            return list;
        }
    }
    vec![
        "https://music-api.gdstudio.xyz/api.php".to_string(),
        "https://api.injahow.cn/meting/".to_string(),
    ]
}

async fn meting_link(client: &reqwest::Client, song_id: &str) -> Result<String> {
    let mut errors = Vec::new();
    for base in meting_endpoints() {
        let base_trimmed = base.trim_end_matches('/');
        let request_url = if base.contains("gdstudio") || base.contains("types=") {
            format!(
                "{base_trimmed}?types=url&source=netease&br=320&id={}",
                url::form_urlencoded::byte_serialize(song_id.as_bytes()).collect::<String>()
            )
        } else {
            format!(
                "{base_trimmed}?type=url&id={}",
                url::form_urlencoded::byte_serialize(song_id.as_bytes()).collect::<String>()
            )
        };
        let response = match client
            .get(&request_url)
            .header("Accept", "application/json")
            .timeout(std::time::Duration::from_secs(12))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                errors.push(format!("{base}: {e}"));
                continue;
            }
        };
        if response.status().as_u16() == 429 {
            errors.push(format!("{base}: rate limited"));
            continue;
        }
        let data = match response.json::<Value>().await {
            Ok(v) => v,
            Err(e) => {
                errors.push(format!("{base}: {e}"));
                continue;
            }
        };
        let link = data.get("url").and_then(Value::as_str).unwrap_or("").trim();
        if link.starts_with("http") {
            return Ok(link.to_string());
        }
        errors.push(format!("{base}: no link"));
    }
    Err(anyhow!(
        "music: no parser gave a file link ({})",
        errors.join("; ")
    ))
}

async fn from_netease(
    client: &reqwest::Client,
    id: &str,
    work_dir: &Path,
    meta: &CatalogMeta,
    options: &DownloadOptions,
) -> Result<DownloadedAudio> {
    let clean = words(&meta.title).join(" ");
    let query = if clean.is_empty() {
        meta.title.clone()
    } else {
        clean
    };
    let mut songs = netease_search(client, &query).await?;
    if songs.is_empty() && query != meta.title {
        songs = netease_search(client, &meta.title).await?;
    }
    if songs.is_empty() {
        bail!("netease: nothing found for \"{}\"", meta.title);
    }
    let allow_review = env_truthy("DLYT_CATALOG_ALLOW_REVIEW");
    let mut ranked: Vec<(NeteaseSong, MatchScore)> = songs
        .into_iter()
        .filter_map(|s| {
            score_candidate(&s.name, &s.artist, &meta.title, meta, false).map(|score| (s, score))
        })
        .collect();
    if ranked.is_empty() {
        bail!("netease: no song matched \"{}\"", meta.title);
    }
    ranked.sort_by(|a, b| b.1.score.total_cmp(&a.1.score));
    let mut had_review_only = false;
    let mut errors = Vec::new();
    for (song, score) in ranked.iter().take(MAX_TRIES) {
        if !score.sure && !allow_review {
            had_review_only = true;
            continue;
        }
        if options.is_cancelled() {
            bail!("download cancelled");
        }
        if let Err(e) = duration_close(meta, song.duration) {
            errors.push(format!("{}: {e}", song.name));
            continue;
        }
        let link = match meting_link(client, &song.id).await {
            Ok(link) => link,
            Err(e) => {
                errors.push(format!("{}: {e}", song.name));
                continue;
            }
        };
        let out = work_dir.join(format!("catalog-netease-{}.mp3", uuid::Uuid::new_v4()));
        let long = long_client()?;
        if let Err(e) = download_catalog_file(
            &long,
            &link,
            &out,
            &http_referer("https://music.163.com/"),
            options.cancellation.clone(),
            options.progress.clone(),
        )
        .await
        {
            errors.push(format!("{}: {e}", song.name));
            continue;
        }
        let duration = meta.duration.or(song.duration);
        return Ok(DownloadedAudio {
            path: out,
            title: if meta.title.is_empty() {
                song.name.clone()
            } else {
                meta.title.clone()
            },
            channel: if meta.author.is_empty() {
                song.artist.clone()
            } else {
                meta.author.clone()
            },
            source_url: canonical_video_url(id),
            source_id: id.to_string(),
            duration_seconds: duration,
            description: format!(
                "Substitute recording from NetEase: {} — {}",
                song.name, song.artist
            ),
            source: "music-catalog:netease".into(),
            substituted: true,
            attempts: Vec::new(),
        });
    }
    let review_note = if had_review_only && !allow_review {
        " (review-tier match skipped; set DLYT_CATALOG_ALLOW_REVIEW=1 to allow)"
    } else {
        ""
    };
    if errors.is_empty() && had_review_only && !allow_review {
        bail!(
            "netease: only review-tier matches for \"{}\"{}",
            meta.title,
            review_note
        );
    }
    Err(anyhow!(
        "netease: no usable file for \"{}\"{}{}",
        meta.title,
        review_note,
        if errors.is_empty() {
            String::new()
        } else {
            format!(
                " ({})",
                errors.into_iter().take(3).collect::<Vec<_>>().join("; ")
            )
        }
    ))
}

// ---------------------------------------------------------------------------
// JioSaavn
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct JioSong {
    name: String,
    artist: String,
    duration: Option<f32>,
    encrypted_media_url: String,
    kbps320: bool,
}

async fn jiosaavn_search(client: &reqwest::Client, query: &str) -> Result<Vec<JioSong>> {
    let mut url = url::Url::parse(JIOSAAVN_API)?;
    url.query_pairs_mut()
        .append_pair("__call", "search.getResults")
        .append_pair("_format", "json")
        .append_pair("_marker", "0")
        .append_pair("api_version", "4")
        .append_pair("ctx", "android")
        .append_pair("q", query)
        .append_pair("p", "1")
        .append_pair("n", "10");
    let data = client
        .get(url)
        .header("Referer", "https://www.jiosaavn.com/")
        .header("Accept", "application/json")
        .send()
        .await
        .context("jiosaavn search request")?
        .error_for_status()
        .context("jiosaavn search HTTP")?
        .json::<Value>()
        .await
        .context("jiosaavn search JSON")?;
    let mut out = Vec::new();
    for row in data
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let more = row
            .get("more_info")
            .or_else(|| row.get("moreInfo"))
            .cloned()
            .unwrap_or(Value::Null);
        let mut artists = Vec::new();
        if let Some(primary) = more
            .pointer("/artistMap/primary_artists")
            .and_then(Value::as_array)
        {
            for a in primary {
                if let Some(name) = a.get("name").and_then(Value::as_str)
                    && !name.trim().is_empty()
                {
                    artists.push(name.trim().to_string());
                }
            }
        }
        if artists.is_empty()
            && let Some(singers) = more.get("singers")
        {
            match singers {
                Value::Array(items) => {
                    for item in items {
                        if let Some(name) = item.as_str()
                            && !name.trim().is_empty()
                        {
                            artists.push(name.trim().to_string());
                        }
                    }
                }
                Value::String(name) if !name.trim().is_empty() => {
                    artists.push(name.trim().to_string());
                }
                _ => {}
            }
        }
        if artists.is_empty() {
            for key in ["primary_artists", "singers"] {
                if let Some(s) = row.get(key) {
                    match s {
                        Value::String(name) if !name.trim().is_empty() => {
                            artists.push(name.trim().to_string());
                        }
                        Value::Array(items) => {
                            for item in items {
                                if let Some(name) = item
                                    .as_str()
                                    .or_else(|| item.get("name").and_then(Value::as_str))
                                    && !name.trim().is_empty()
                                {
                                    artists.push(name.trim().to_string());
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        let name = html_unescape(json_str(&row, &["title", "name", "song"]));
        let enc = json_str(&more, &["encrypted_media_url", "encryptedMediaUrl"]).to_string();
        let enc = if enc.is_empty() {
            json_str(&row, &["encrypted_media_url", "encryptedMediaUrl"]).to_string()
        } else {
            enc
        };
        let duration = json_num(&more, &["duration"])
            .or_else(|| json_num(&row, &["duration"]))
            .filter(|d| *d > 0.0)
            .map(|d| d as f32);
        let kbps320 = json_truthy(&more, "320kbps") || json_truthy(&row, "320kbps");
        if row.get("id").is_none() && name.is_empty() {
            continue;
        }
        out.push(JioSong {
            name,
            artist: artists.join(" "),
            duration,
            encrypted_media_url: enc,
            kbps320,
        });
    }
    Ok(out)
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut cleaned = String::with_capacity(input.len());
    let mut pad = 0usize;
    for ch in input.chars() {
        match ch {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '+' | '/' => cleaned.push(ch),
            '-' => cleaned.push('+'),
            '_' => cleaned.push('/'),
            '=' => pad += 1,
            c if c.is_whitespace() => {}
            _ => return None,
        }
    }
    if cleaned.len() % 4 == 1 {
        return None;
    }
    while !(cleaned.len() + pad).is_multiple_of(4) {
        pad += 1;
    }
    if pad > 2 && !cleaned.len().is_multiple_of(4) {
        return None;
    }
    while !cleaned.len().is_multiple_of(4) {
        cleaned.push('=');
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let bytes = cleaned.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.as_chunks::<4>().0 {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        let c = if chunk[2] == b'=' { 0 } else { val(chunk[2])? };
        let d = if chunk[3] == b'=' { 0 } else { val(chunk[3])? };
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            out.push((b << 4) | (c >> 2));
        }
        if chunk[3] != b'=' {
            out.push((c << 6) | d);
        }
    }
    Some(out)
}

/// Decrypt JioSaavn's `encrypted_media_url`: base64 of 3DES-EDE (ECB) with
/// `38346591` zero-padded to 24 bytes and PKCS#7 padding.
pub fn jiosaavn_decrypt(encrypted: &str) -> Result<String> {
    let raw = base64_decode(encrypted.trim())
        .ok_or_else(|| anyhow!("jiosaavn: encrypted_media_url is not base64"))?;
    if raw.is_empty() || raw.len() % 8 != 0 {
        bail!("jiosaavn: encrypted media payload has invalid length");
    }
    let mut key = [0u8; 24];
    key[..JIOSAAVN_KEY.len()].copy_from_slice(JIOSAAVN_KEY);
    let cipher =
        TdesEde3::new_from_slice(&key).map_err(|_| anyhow!("jiosaavn: invalid 3DES key"))?;
    let mut data = raw;
    for block in data.as_chunks_mut::<8>().0 {
        let mut arr = Block::<TdesEde3>::default();
        arr.copy_from_slice(block);
        cipher.decrypt_block(&mut arr);
        block.copy_from_slice(&arr);
    }
    // PKCS#7 unpad when valid; otherwise trim trailing NULs.
    let pad = *data.last().unwrap_or(&0) as usize;
    if (1..=8).contains(&pad)
        && data.len() >= pad
        && data[data.len() - pad..].iter().all(|b| *b as usize == pad)
    {
        data.truncate(data.len() - pad);
    } else {
        while data.last() == Some(&0) {
            data.pop();
        }
    }
    let text = String::from_utf8(data)
        .map_err(|_| anyhow!("jiosaavn: decrypted media URL is not UTF-8"))?;
    let text = text.trim().to_string();
    if !text.starts_with("http") {
        bail!("jiosaavn: decrypted media URL is invalid");
    }
    Ok(text)
}

fn jiosaavn_link(song: &JioSong, century: u32) -> Result<String> {
    if song.encrypted_media_url.is_empty() {
        bail!("no encrypted media URL");
    }
    let mut url = jiosaavn_decrypt(&song.encrypted_media_url)?;
    if song.kbps320
        && let Some(stem) = url.strip_suffix("_96.mp4")
    {
        url = format!("{stem}_320.mp4");
    }
    let _ = century;
    Ok(url)
}

async fn from_jiosaavn(
    client: &reqwest::Client,
    id: &str,
    work_dir: &Path,
    meta: &CatalogMeta,
    options: &DownloadOptions,
) -> Result<DownloadedAudio> {
    let clean = words(&meta.title).join(" ");
    let query = if clean.is_empty() {
        meta.title.clone()
    } else {
        clean
    };
    let mut songs = jiosaavn_search(client, &query).await?;
    if songs.is_empty() && query != meta.title {
        songs = jiosaavn_search(client, &meta.title).await?;
    }
    if songs.is_empty() {
        bail!("jiosaavn: nothing found for \"{}\"", meta.title);
    }
    let mut ranked: Vec<(JioSong, f32)> = songs
        .into_iter()
        .filter_map(|s| {
            score_candidate(&s.name, &s.artist, &s.name, meta, true)
                .filter(|score| score.sure)
                .map(|score| (s, score.score))
        })
        .collect();
    if ranked.is_empty() {
        bail!("jiosaavn: no song matched \"{}\"", meta.title);
    }
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut errors = Vec::new();
    for (song, _) in ranked.iter().take(MAX_TRIES) {
        if options.is_cancelled() {
            bail!("download cancelled");
        }
        if let Err(e) = duration_close(meta, song.duration) {
            errors.push(format!("{}: {e}", song.name));
            continue;
        }
        let link = match jiosaavn_link(song, 0) {
            Ok(link) => link,
            Err(e) => {
                errors.push(format!("{}: {e}", song.name));
                continue;
            }
        };
        let out = work_dir.join(format!("catalog-jiosaavn-{}.m4a", uuid::Uuid::new_v4()));
        let long = long_client()?;
        if let Err(e) = download_catalog_file(
            &long,
            &link,
            &out,
            &http_referer("https://www.jiosaavn.com/"),
            options.cancellation.clone(),
            options.progress.clone(),
        )
        .await
        {
            errors.push(format!("{}: {e}", song.name));
            continue;
        }
        let duration = meta.duration.or(song.duration);
        return Ok(DownloadedAudio {
            path: out,
            title: if meta.title.is_empty() {
                song.name.clone()
            } else {
                meta.title.clone()
            },
            channel: if meta.author.is_empty() {
                song.artist.clone()
            } else {
                meta.author.clone()
            },
            source_url: canonical_video_url(id),
            source_id: id.to_string(),
            duration_seconds: duration,
            description: format!(
                "Substitute recording from JioSaavn: {} — {}",
                song.name, song.artist
            ),
            source: "music-catalog:jiosaavn".into(),
            substituted: true,
            attempts: Vec::new(),
        });
    }
    Err(anyhow!(
        "jiosaavn: no usable file for \"{}\" ({})",
        meta.title,
        errors.into_iter().take(3).collect::<Vec<_>>().join("; ")
    ))
}

// ---------------------------------------------------------------------------
// Monochrome (optional session)
// ---------------------------------------------------------------------------

fn monochrome_session() -> String {
    let raw = std::env::var("MONOCHROME_SESSION").unwrap_or_default();
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    let mut value = if raw.starts_with('{') {
        serde_json::from_str::<Value>(raw)
            .ok()
            .and_then(|v| v.get("session").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default()
    } else {
        raw.to_string()
    };
    value = value.trim().to_string();
    if let Some(rest) = value.strip_prefix("s=") {
        value = rest.to_string();
    }
    value.trim().to_string()
}

fn monochrome_quality() -> String {
    let q = std::env::var("MONOCHROME_QUALITY")
        .unwrap_or_else(|_| "lossless".into())
        .trim()
        .to_ascii_lowercase();
    match q.as_str() {
        "lossless" | "high" | "low" => q,
        _ => "lossless".into(),
    }
}

#[derive(Debug, Clone)]
struct MonoTrack {
    id: String,
    name: String,
    artist: String,
    duration: Option<f32>,
    playable: bool,
}

async fn monochrome_search(client: &reqwest::Client, query: &str) -> Result<Vec<MonoTrack>> {
    let mut url = url::Url::parse(&format!("{MONOCHROME_API}/search/tracks"))?;
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("limit", "10");
    let response = client
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
        .context("monochrome search request")?;
    if response.status().as_u16() != 200 {
        bail!("monochrome: search failed (HTTP {})", response.status());
    }
    let data = response
        .json::<Value>()
        .await
        .context("monochrome search JSON")?;
    let mut out = Vec::new();
    for row in data
        .get("tracks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let id = row
            .get("trackId")
            .or_else(|| row.get("id"))
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| v.to_string())
            })
            .unwrap_or_default();
        if id.is_empty() || id == "null" {
            continue;
        }
        let name = row
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let artist = row
            .get("artistNames")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        let duration = row
            .get("duration")
            .and_then(Value::as_f64)
            .filter(|ms| *ms > 0.0)
            .map(|ms| (ms / 1000.0).round() as f32);
        let playable = row.get("playable").and_then(Value::as_bool).unwrap_or(true);
        out.push(MonoTrack {
            id,
            name,
            artist,
            duration,
            playable,
        });
    }
    Ok(out)
}

async fn from_monochrome(
    client: &reqwest::Client,
    id: &str,
    work_dir: &Path,
    meta: &CatalogMeta,
    options: &DownloadOptions,
) -> Result<DownloadedAudio> {
    let session = monochrome_session();
    if session.is_empty() {
        bail!("monochrome: no session (set MONOCHROME_SESSION)");
    }
    let quality = monochrome_quality();
    let clean = words(&meta.title).join(" ");
    let mut queries = Vec::new();
    for q in [
        if clean.is_empty() {
            meta.title.clone()
        } else {
            clean.clone()
        },
        format!("{clean} {}", meta.author).trim().to_string(),
        meta.title.clone(),
    ] {
        if !q.is_empty() && !queries.contains(&q) {
            queries.push(q);
        }
    }
    let mut ranked: Vec<(MonoTrack, f32)> = Vec::new();
    let mut saw_tracks = false;
    for q in &queries {
        let tracks = match monochrome_search(client, q).await {
            Ok(t) => t,
            Err(e) => {
                if !saw_tracks {
                    return Err(e);
                }
                continue;
            }
        };
        if tracks.is_empty() {
            continue;
        }
        saw_tracks = true;
        ranked = tracks
            .into_iter()
            .filter_map(|t| {
                score_candidate(&t.name, &t.artist, &t.name, meta, true)
                    .filter(|score| score.sure)
                    .map(|score| (t, score.score))
            })
            .collect();
        if !ranked.is_empty() {
            break;
        }
    }
    if !saw_tracks {
        bail!("monochrome: nothing found for \"{}\"", meta.title);
    }
    if ranked.is_empty() {
        bail!("monochrome: no track matched \"{}\"", meta.title);
    }
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut errors = Vec::new();
    for (track, _) in ranked.iter().take(MAX_TRIES) {
        if options.is_cancelled() {
            bail!("download cancelled");
        }
        if let Err(e) = duration_close(meta, track.duration) {
            errors.push(format!("{}: {e}", track.name));
            continue;
        }
        if !track.playable {
            errors.push(format!("{}: not playable", track.name));
            continue;
        }
        let mut url = url::Url::parse(&format!(
            "{MONOCHROME_API}/listen/{}",
            url::form_urlencoded::byte_serialize(track.id.as_bytes()).collect::<String>()
        ))?;
        url.query_pairs_mut()
            .append_pair("q", &quality)
            .append_pair("s", &session);
        let out = work_dir.join(format!("catalog-monochrome-{}.flac", uuid::Uuid::new_v4()));
        let long = long_client()?;
        if let Err(e) = download_catalog_file(
            &long,
            url.as_str(),
            &out,
            &[],
            options.cancellation.clone(),
            options.progress.clone(),
        )
        .await
        {
            errors.push(format!(
                "{}: no audio (session rejected/expired, or track unavailable): {e}",
                track.name
            ));
            continue;
        }
        let duration = meta.duration.or(track.duration);
        return Ok(DownloadedAudio {
            path: out,
            title: if meta.title.is_empty() {
                track.name.clone()
            } else {
                meta.title.clone()
            },
            channel: if meta.author.is_empty() {
                track.artist.clone()
            } else {
                meta.author.clone()
            },
            source_url: canonical_video_url(id),
            source_id: id.to_string(),
            duration_seconds: duration,
            description: format!(
                "Substitute recording from Monochrome: {} — {} (FLAC {})",
                track.name, track.artist, quality
            ),
            source: "music-catalog:monochrome".into(),
            substituted: true,
            attempts: Vec::new(),
        });
    }
    Err(anyhow!(
        "monochrome: no usable file for \"{}\" ({})",
        meta.title,
        errors.into_iter().take(3).collect::<Vec<_>>().join("; ")
    ))
}

pub(crate) async fn download_audio_music_catalog(
    id: &str,
    work_dir: &Path,
    options: &DownloadOptions,
) -> Result<DownloadedAudio> {
    let client = http_client()?;
    let meta = fetch_meta(&client, id).await?;
    let mut errors = Vec::new();
    if options.is_cancelled() {
        bail!("download cancelled");
    }
    match from_netease(&client, id, work_dir, &meta, options).await {
        Ok(audio) => return Ok(audio),
        Err(e) => {
            if options.is_cancelled() {
                bail!("download cancelled");
            }
            errors.push(e.to_string());
        }
    }
    match from_jiosaavn(&client, id, work_dir, &meta, options).await {
        Ok(audio) => return Ok(audio),
        Err(e) => {
            if options.is_cancelled() {
                bail!("download cancelled");
            }
            errors.push(e.to_string());
        }
    }
    if !monochrome_session().is_empty() {
        match from_monochrome(&client, id, work_dir, &meta, options).await {
            Ok(audio) => return Ok(audio),
            Err(e) => {
                if options.is_cancelled() {
                    bail!("download cancelled");
                }
                errors.push(e.to_string());
            }
        }
    }
    Err(anyhow!(
        "no matching music-catalog result for \"{}\": {}",
        meta.title,
        errors.join("; ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_strip_brackets_noise_and_accents() {
        let w = words("Café (Official Video) [4K Remaster] ft. Guest");
        assert!(w.contains(&"cafe".to_string()), "{w:?}");
        assert!(!w.contains(&"official".to_string()), "{w:?}");
        assert!(!w.contains(&"remaster".to_string()), "{w:?}");
        assert!(!w.contains(&"video".to_string()), "{w:?}");
        let w2 = words("The A-Team — M/V");
        assert_eq!(w2, vec!["team".to_string()]);
    }

    #[test]
    fn noise_filter_respects_video_title() {
        assert!(is_noise("Song (Karaoke Version)", "Artist - Song"));
        assert!(!is_noise(
            "Song (Karaoke Version)",
            "Artist - Song (Karaoke)"
        ));
        assert!(!is_noise("Just a Song", "Artist - Just a Song"));
        assert!(is_noise("Lo-Fi Cover", "Artist - Real Song"));
    }

    #[test]
    fn ranks_matching_song_and_rejects_unrelated() {
        let meta = CatalogMeta {
            title: "Great Song (Official Video)".into(),
            author: "Example Artist".into(),
            duration: Some(210.0),
        };
        let good =
            score_candidate("Great Song", "Example Artist", "Great Song", &meta, false).unwrap();
        assert!(good.sure);
        assert!(good.score > 40.0);
        assert!(score_candidate("Different Song", "Example Artist", "", &meta, false).is_none());
        let other_artist =
            score_candidate("Great Song", "Some Cover Band", "", &meta, false).unwrap();
        assert!(!other_artist.sure);
        assert!(score_candidate("Great Song", "Some Cover Band", "", &meta, true).is_none());
    }

    #[tokio::test]
    #[ignore = "live network: downloads a JioSaavn substitute and validates the audio"]
    async fn live_jiosaavn_downloads_valid_substitute() {
        let dir = std::env::temp_dir().join(format!("dlyt-catalog-live-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let client = http_client().unwrap();
        let meta = CatalogMeta {
            title: "Tum Hi Ho".into(),
            author: "T-Series".into(),
            duration: Some(262.0),
        };
        let options = DownloadOptions::default();
        let audio = from_jiosaavn(&client, "Umqb9KENgmk", &dir, &meta, &options)
            .await
            .expect("jiosaavn should find and download a substitute recording");
        assert!(audio.substituted);
        assert!(audio.source.starts_with("music-catalog:jiosaavn"));
        let duration = super::super::download::validate_audio(&audio.path, audio.duration_seconds)
            .await
            .expect("catalog file must pass the shared audio validation gate");
        assert!(duration > 60.0, "unexpected duration {duration}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn jiosaavn_decrypts_reference_payload() {
        // Generated with crypto.createCipheriv('des-ede3', Buffer.concat([Buffer.from('38346591'), Buffer.alloc(16)]), null)
        // over https://aac.saavncdn.com/966/d2ec7237dbb15329fa1f5b942fbf9cec_96.mp4
        let enc = "ID2ieOjCrwfgWvL5sXl4B1ImC5QfbsDykg1RYx/2amA9RLu+T14PtvUG92Y0ssI/b2c29w7c6mj24XiWF80BjRw7tS9a8Gtq";
        assert_eq!(
            jiosaavn_decrypt(enc).unwrap(),
            "https://aac.saavncdn.com/966/d2ec7237dbb15329fa1f5b942fbf9cec_96.mp4"
        );
    }
}
