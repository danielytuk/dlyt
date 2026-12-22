use super::catalog;
use super::download;
use super::fallback::{
    AudioSource, SourceContext, instance_in_cooldown, note_instance_failure, note_instance_success,
};
use crate::youtube::{DownloadedAudio, USER_AGENT, canonical_video_url, extension_from_mime};
use anyhow::{Context, Result, anyhow};
use futures::future::BoxFuture;
use serde_json::Value;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn api_client() -> Result<reqwest::Client> {
    static CLIENT: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();
    let built = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(20))
            .pool_max_idle_per_host(16)
            .tcp_nodelay(true)
            .build()
            .map_err(|e| e.to_string())
    });
    match built {
        Ok(client) => Ok(client.clone()),
        Err(err) => Err(anyhow!("build mirror API client: {err}")),
    }
}

fn download_client() -> Result<reqwest::Client> {
    static CLIENT: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();
    let built = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(300))
            .pool_max_idle_per_host(16)
            .tcp_nodelay(true)
            .build()
            .map_err(|e| e.to_string())
    });
    match built {
        Ok(client) => Ok(client.clone()),
        Err(err) => Err(anyhow!("build mirror download client: {err}")),
    }
}

fn json_str(v: &Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(s) = v.get(*key).and_then(Value::as_str) {
            let s = s.trim();
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    String::new()
}

fn json_u64(v: &Value, keys: &[&str]) -> Option<u64> {
    for key in keys {
        let Some(x) = v.get(*key) else { continue };
        if let Some(n) = x.as_u64() {
            return Some(n);
        }
        if let Some(n) = x.as_i64().filter(|n| *n >= 0) {
            return Some(n as u64);
        }
        if let Some(n) = x.as_f64().filter(|n| n.is_finite() && *n >= 0.0) {
            return Some(n as u64);
        }
        if let Some(n) = x.as_str().and_then(|s| s.trim().parse::<u64>().ok()) {
            return Some(n);
        }
    }
    None
}

fn json_f32(v: &Value, keys: &[&str]) -> Option<f32> {
    for key in keys {
        let Some(x) = v.get(*key) else { continue };
        if let Some(n) = x.as_f64()
            && n > 0.0
        {
            return Some(n as f32);
        }
        if let Some(n) = x
            .as_str()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|n| *n > 0.0)
        {
            return Some(n as f32);
        }
    }
    None
}

fn resolve_url(base: &str, raw: &str) -> String {
    let raw = raw.trim();
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return raw.to_string();
    }
    if raw.starts_with('/')
        && let Ok(base) = url::Url::parse(base)
        && let Ok(joined) = base.join(raw)
    {
        return joined.to_string();
    }
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        raw.trim_start_matches('/')
    )
}

async fn oembed_meta(id: &str) -> (String, String) {
    let Ok(client) = api_client() else {
        return (String::new(), String::new());
    };
    let mut url = match url::Url::parse("https://www.youtube.com/oembed") {
        Ok(u) => u,
        Err(_) => return (String::new(), String::new()),
    };
    url.query_pairs_mut()
        .append_pair("format", "json")
        .append_pair("url", &canonical_video_url(id));
    let value = match client
        .get(url)
        .timeout(Duration::from_secs(8))
        .header("Accept", "application/json")
        .send()
        .await
    {
        Ok(resp) => match resp.error_for_status() {
            Ok(ok) => ok.json::<Value>().await.unwrap_or(Value::Null),
            Err(_) => Value::Null,
        },
        Err(_) => Value::Null,
    };
    (
        json_str(&value, &["title"]),
        json_str(&value, &["author_name"]),
    )
}

async fn fetch_stream(
    client: &reqwest::Client,
    url: &str,
    output: &Path,
    headers: &[(String, String)],
    expected_len: Option<u64>,
    ctx: &SourceContext,
) -> Result<u64> {
    download::download_stream_with_expected(
        client,
        url,
        output,
        headers,
        ctx.options.cancellation.clone(),
        ctx.options.progress.clone(),
        expected_len,
    )
    .await
}

fn default_headers() -> Vec<(String, String)> {
    vec![
        (
            "Referer".to_string(),
            "https://www.youtube.com/".to_string(),
        ),
        ("Accept".to_string(), "*/*".to_string()),
    ]
}

fn make_audio(
    path: std::path::PathBuf,
    ctx: &SourceContext,
    title: String,
    channel: String,
    duration: Option<f32>,
    description: String,
    source: &str,
) -> DownloadedAudio {
    DownloadedAudio {
        path,
        title,
        channel,
        source_url: canonical_video_url(&ctx.video_id),
        source_id: ctx.video_id.clone(),
        duration_seconds: duration,
        description,
        source: source.to_string(),
        substituted: false,
        attempts: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Samplecut
// ---------------------------------------------------------------------------

pub struct SamplecutSource;

fn samplecut_key_from(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn samplecut_api_key() -> Option<String> {
    samplecut_key_from(std::env::var("DLYT_SAMPLECUT_KEY").ok())
}

fn samplecut_error_detail(status: reqwest::StatusCode, text: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(text)
        && let Some(err) = value.get("error")
    {
        let code = json_str(err, &["code"]);
        let message = json_str(err, &["message"]);
        let retryable = err.get("retryable").and_then(Value::as_bool);
        if !code.is_empty() || !message.is_empty() {
            let flag = match retryable {
                Some(true) => " [retryable]",
                Some(false) => " [not retryable]",
                None => "",
            };
            return format!("samplecut HTTP {status} {code}: {message}{flag}");
        }
    }
    format!(
        "samplecut HTTP {status}: {}",
        text.chars().take(200).collect::<String>()
    )
}

impl AudioSource for SamplecutSource {
    fn name(&self) -> &'static str {
        "samplecut"
    }

    fn available(&self, _ctx: &SourceContext) -> bool {
        samplecut_api_key().is_some()
    }

    fn fetch<'a>(&'a self, ctx: &'a SourceContext) -> BoxFuture<'a, Result<DownloadedAudio>> {
        Box::pin(async move {
            let api_key = samplecut_api_key().ok_or_else(|| {
                anyhow!("samplecut requires DLYT_SAMPLECUT_KEY (free API key from samplecut.app)")
            })?;
            std::fs::create_dir_all(&ctx.work_dir)?;
            ctx.options.report("Requesting Samplecut conversion…");
            let api = api_client()?;
            let source_url = canonical_video_url(&ctx.video_id);
            let response = api
                .post("https://api.samplecut.app/v1/downloads")
                .header("Accept", "application/json")
                .header("Authorization", format!("Bearer {api_key}"))
                .header("Origin", "https://samplecut.app")
                .header("Referer", "https://samplecut.app/")
                .json(&serde_json::json!({
                    "url": source_url,
                    "format": "mp3",
                    "response": "url"
                }))
                // The endpoint is synchronous and documents calls up to 210s;
                // the overall download budget still bounds this attempt.
                .timeout(Duration::from_secs(210))
                .send()
                .await
                .context("samplecut request")?;
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            if !status.is_success() {
                anyhow::bail!("{}", samplecut_error_detail(status, &text));
            }
            let value: Value = serde_json::from_str(&text).context("samplecut response JSON")?;
            if value.get("full").and_then(Value::as_bool) == Some(false)
                || value.get("start_sec").is_some()
                || value.get("end_sec").is_some()
            {
                anyhow::bail!("samplecut returned a trimmed clip instead of the full track");
            }
            let raw = json_str(
                &value,
                &[
                    "download_url",
                    "downloadUrl",
                    "url",
                    "file",
                    "audio_url",
                    "audioUrl",
                ],
            );
            let raw = if raw.is_empty() {
                json_str(&value, &["data"])
            } else {
                raw
            };
            let raw = if raw.is_empty() {
                // Some responses wrap the link one level deeper.
                let nested = value
                    .pointer("/data/download_url")
                    .or_else(|| value.pointer("/data/url"))
                    .or_else(|| value.pointer("/result/url"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if nested.is_empty() {
                    anyhow::bail!(
                        "samplecut returned no download URL: {}",
                        text.chars().take(200).collect::<String>()
                    );
                }
                nested
            } else {
                raw
            };
            let response_title = json_str(&value, &["title"]);
            let duration = json_f32(&value, &["track_duration_sec"]);
            let url = resolve_url("https://api.samplecut.app/", &raw);
            let out = ctx
                .work_dir
                .join(format!("samplecut-{}.mp3", uuid::Uuid::new_v4()));
            let headers = vec![
                ("Referer".to_string(), "https://samplecut.app/".to_string()),
                ("Origin".to_string(), "https://samplecut.app".to_string()),
                ("Accept".to_string(), "*/*".to_string()),
            ];
            let dl = download_client()?;
            fetch_stream(&dl, &url, &out, &headers, None, ctx).await?;
            let (oembed_title, channel) = oembed_meta(&ctx.video_id).await;
            let title = if oembed_title.is_empty() {
                response_title
            } else {
                oembed_title
            };
            Ok(make_audio(
                out,
                ctx,
                title,
                channel,
                duration,
                String::new(),
                "samplecut",
            ))
        })
    }
}

// ---------------------------------------------------------------------------
// GenDownload
// ---------------------------------------------------------------------------

pub struct GenDownloadSource;

fn collect_gendownload_urls(
    value: &Value,
    key_hint: &str,
    score_hint: i32,
    out: &mut Vec<(String, i32)>,
) {
    match value {
        Value::String(s) => {
            let s = s.trim();
            if s.starts_with("http://") || s.starts_with("https://") {
                let hint = key_hint.to_ascii_lowercase();
                let lower = s.to_ascii_lowercase();
                let mut score = score_hint;
                if hint.contains("audio") || hint.contains("mp3") || hint.contains("m4a") {
                    score += 60;
                }
                if hint.contains("video") || hint.contains("thumb") || hint.contains("image") {
                    score -= 60;
                }
                if lower.contains(".mp3")
                    || lower.contains(".m4a")
                    || lower.contains("audio")
                    || lower.contains("mime=audio")
                    || lower.contains("format=mp3")
                {
                    score += 35;
                }
                if lower.contains("dl.gendownload.com/api/stream") {
                    score += 25;
                }
                if lower.contains(".jpg")
                    || lower.contains(".jpeg")
                    || lower.contains(".png")
                    || lower.contains(".webp")
                    || lower.contains("thumbnail")
                {
                    score -= 100;
                }
                if lower.contains("googlevideo.com/videoplayback") {
                    // Direct googlevideo URLs from a server-side extractor are
                    // frequently IP-bound to that server.
                    score -= 20;
                }
                out.push((s.to_string(), score));
            }
        }
        Value::Object(map) => {
            let object_lower = serde_json::to_string(value)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let audio_object = object_lower.contains("audio/mpeg")
                || object_lower.contains("audio/mp4")
                || object_lower.contains("audio/m4a")
                || object_lower.contains("\"mp3\"")
                || object_lower.contains("\"m4a\"");
            let video_object = object_lower.contains("video/mp4")
                && !object_lower.contains("audio/mpeg")
                && !object_lower.contains("\"mp3\"");
            for (k, v) in map {
                let mut hint = format!("{key_hint} {k}").trim().to_string();
                let mut rule = score_hint;
                if audio_object && !video_object {
                    rule += 15;
                }
                if k.eq_ignore_ascii_case("audio")
                    || k.eq_ignore_ascii_case("mp3")
                    || k.eq_ignore_ascii_case("audio_url")
                    || k.eq_ignore_ascii_case("audioUrl")
                {
                    rule += 50;
                    hint.push_str(" audio");
                }
                if k.eq_ignore_ascii_case("title")
                    || k.eq_ignore_ascii_case("filename")
                    || k.eq_ignore_ascii_case("name")
                {
                    // String values under these keys are not URLs, but nested
                    // objects may still exist; keep hint harmless.
                }
                collect_gendownload_urls(v, &hint, rule, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_gendownload_urls(item, key_hint, score_hint, out);
            }
        }
        _ => {}
    }
}

impl AudioSource for GenDownloadSource {
    fn name(&self) -> &'static str {
        "gendownload"
    }

    fn validated_output(&self) -> bool {
        true
    }

    fn fetch<'a>(&'a self, ctx: &'a SourceContext) -> BoxFuture<'a, Result<DownloadedAudio>> {
        Box::pin(async move {
            std::fs::create_dir_all(&ctx.work_dir)?;
            ctx.options.report("Requesting GenDownload conversion…");
            let api = api_client()?;
            let source_url = canonical_video_url(&ctx.video_id);
            let response = api
                .post("https://api.gendownload.com/api/extract")
                .header("Accept", "application/json")
                .header("Origin", "https://gendownload.com")
                .header("Referer", "https://gendownload.com/")
                .json(&serde_json::json!({ "url": source_url }))
                .timeout(Duration::from_secs(45))
                .send()
                .await
                .context("gendownload request")?;
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            if !status.is_success() {
                anyhow::bail!(
                    "gendownload HTTP {status}: {}",
                    text.chars().take(200).collect::<String>()
                );
            }
            let value: Value = serde_json::from_str(&text).context("gendownload response JSON")?;
            let mut candidates = Vec::new();
            collect_gendownload_urls(&value, "", 0, &mut candidates);
            // Deduplicate, keeping the highest score for each URL.
            let mut best: std::collections::HashMap<String, i32> = std::collections::HashMap::new();
            for (url, score) in candidates {
                let entry = best.entry(url).or_insert(score);
                if score > *entry {
                    *entry = score;
                }
            }
            let mut list: Vec<(String, i32)> = best.into_iter().collect();
            list.sort_by_key(|a| std::cmp::Reverse(a.1));
            let urls: Vec<String> = list
                .into_iter()
                .filter(|(_, score)| *score > -50)
                .take(6)
                .map(|(url, _)| url)
                .collect();
            if urls.is_empty() {
                anyhow::bail!(
                    "gendownload returned no audio URL: {}",
                    text.chars().take(200).collect::<String>()
                );
            }
            let dl = download_client()?;
            let headers = vec![
                (
                    "Referer".to_string(),
                    "https://gendownload.com/".to_string(),
                ),
                ("Origin".to_string(), "https://gendownload.com".to_string()),
                ("Accept".to_string(), "*/*".to_string()),
            ];
            let (title, channel) = oembed_meta(&ctx.video_id).await;
            let mut errors = Vec::new();
            for (index, url) in urls.iter().enumerate() {
                if ctx.options.is_cancelled() {
                    anyhow::bail!("download cancelled");
                }
                if index > 0 {
                    ctx.options.report("Trying next GenDownload stream…");
                }
                let out = ctx
                    .work_dir
                    .join(format!("gendownload-{}.mp3", uuid::Uuid::new_v4()));
                if let Err(e) = fetch_stream(&dl, url, &out, &headers, None, ctx).await {
                    let _ = std::fs::remove_file(&out);
                    errors.push(format!("candidate {}: {e}", index + 1));
                    continue;
                }
                match download::validate_audio(&out, None).await {
                    Ok(actual) => {
                        let mut audio = make_audio(
                            out,
                            ctx,
                            title.clone(),
                            channel.clone(),
                            Some(actual),
                            String::new(),
                            "gendownload",
                        );
                        audio.duration_seconds = Some(actual);
                        return Ok(audio);
                    }
                    Err(e) => {
                        let _ = std::fs::remove_file(&out);
                        errors.push(format!("candidate {}: {e}", index + 1));
                    }
                }
            }
            Err(anyhow!(
                "gendownload returned no valid audio: {}",
                errors.join("; ")
            ))
        })
    }
}

// ---------------------------------------------------------------------------
// yt-dl (public testing instance or self-hosted override)
// ---------------------------------------------------------------------------

const YTDL_PUBLIC_BASE: &str = "https://yt.gifted.co.ke";

pub struct YtDlSource;

fn ytdl_base_from(value: Option<String>) -> String {
    value
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| YTDL_PUBLIC_BASE.to_string())
}

fn ytdl_base_url() -> String {
    ytdl_base_from(std::env::var("DLYT_YTDL_URL").ok())
}

fn ytdl_error_detail(status: reqwest::StatusCode, text: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        let error = json_str(&value, &["error"]);
        if !error.is_empty() {
            return format!("yt-dl HTTP {status}: {error}");
        }
    }
    format!(
        "yt-dl HTTP {status}: {}",
        text.chars().take(200).collect::<String>()
    )
}

struct YtDlLink {
    title: String,
    author: String,
    duration: Option<f32>,
    audio_url: String,
    ext: &'static str,
}

fn parse_ytdl_response(base: &str, value: &Value) -> Result<YtDlLink> {
    let results = value.get("results").ok_or_else(|| {
        let error = json_str(value, &["error"]);
        if error.is_empty() {
            anyhow!("yt-dl response missing results")
        } else {
            anyhow!("yt-dl: {error}")
        }
    })?;
    let probe = results.get("probe");
    let probe_ok = probe.and_then(|p| p.get("ok")).and_then(Value::as_bool);
    let probe_detail = probe.map(|p| json_str(p, &["detail"])).unwrap_or_default();
    if probe_ok != Some(true) {
        if probe_detail.is_empty() {
            anyhow::bail!("yt-dl did not confirm a complete stream (route probe failed)");
        }
        anyhow::bail!("yt-dl route probe failed: {probe_detail}");
    }
    let streaming = results
        .pointer("/streaming/audioUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let raw_url = if streaming.is_empty() {
        results
            .pointer("/download/audioUrl")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
    } else {
        streaming
    };
    if raw_url.is_empty() {
        anyhow::bail!("yt-dl returned no audio URL");
    }
    let audio_url = resolve_url(base, raw_url);
    if !(audio_url.starts_with("http://") || audio_url.starts_with("https://")) {
        anyhow::bail!("yt-dl returned an invalid audio URL");
    }
    let format = results
        .pointer("/audio/format")
        .and_then(Value::as_str)
        .unwrap_or("m4a")
        .trim()
        .to_ascii_lowercase();
    let ext = match format.as_str() {
        "" | "m4a" | "mp4" | "aac" => "m4a",
        "mp3" => "mp3",
        other => anyhow::bail!("yt-dl returned unsupported audio format: {other}"),
    };
    Ok(YtDlLink {
        title: json_str(results, &["title"]),
        author: json_str(results, &["author", "channel"]),
        duration: json_f32(results, &["durationSeconds"]),
        audio_url,
        ext,
    })
}

impl AudioSource for YtDlSource {
    fn name(&self) -> &'static str {
        "yt-dl"
    }

    fn fetch<'a>(&'a self, ctx: &'a SourceContext) -> BoxFuture<'a, Result<DownloadedAudio>> {
        Box::pin(async move {
            std::fs::create_dir_all(&ctx.work_dir)?;
            ctx.options.report("Requesting yt-dl audio…");
            let base = ytdl_base_url();
            if !(base.starts_with("http://") || base.starts_with("https://")) {
                anyhow::bail!("yt-dl base URL must start with http:// or https://: {base}");
            }
            let api = api_client()?;
            let mut endpoint =
                url::Url::parse(&format!("{base}/api/dl")).context("yt-dl endpoint URL")?;
            endpoint
                .query_pairs_mut()
                .append_pair("url", &canonical_video_url(&ctx.video_id))
                .append_pair("quality", "240")
                .append_pair("audioFormat", "m4a");
            let response = api
                .get(endpoint)
                .header("Accept", "application/json")
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .context("yt-dl request")?;
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            if !status.is_success() {
                anyhow::bail!("{}", ytdl_error_detail(status, &text));
            }
            let value: Value = serde_json::from_str(&text).context("yt-dl response JSON")?;
            let link = parse_ytdl_response(&base, &value)?;
            let out = ctx
                .work_dir
                .join(format!("ytdl-{}.{}", uuid::Uuid::new_v4(), link.ext));
            let headers = vec![
                ("Referer".to_string(), format!("{base}/")),
                ("Accept".to_string(), "*/*".to_string()),
            ];
            let dl = download_client()?;
            // The API's audio.sizeBytes describes the source stream, but the
            // server remuxes with FFmpeg before serving, so the delivered file
            // can differ slightly. Let the download check Content-Length and
            // the shared decode/duration gate verify completeness instead.
            fetch_stream(&dl, &link.audio_url, &out, &headers, None, ctx).await?;
            let mut title = link.title;
            let mut channel = link.author;
            if title.is_empty() || channel.is_empty() {
                let (oembed_title, oembed_channel) = oembed_meta(&ctx.video_id).await;
                if title.is_empty() {
                    title = oembed_title;
                }
                if channel.is_empty() {
                    channel = oembed_channel;
                }
            }
            if title.is_empty() {
                title = format!("YouTube {}", ctx.video_id);
            }
            Ok(make_audio(
                out,
                ctx,
                title,
                channel,
                link.duration,
                String::new(),
                "yt-dl",
            ))
        })
    }
}

// ---------------------------------------------------------------------------
// TubeOffline / ivigo job API
// ---------------------------------------------------------------------------

pub struct TubeOfflineSource;

impl AudioSource for TubeOfflineSource {
    fn name(&self) -> &'static str {
        "tubeoffline"
    }

    fn fetch<'a>(&'a self, ctx: &'a SourceContext) -> BoxFuture<'a, Result<DownloadedAudio>> {
        Box::pin(async move {
            std::fs::create_dir_all(&ctx.work_dir)?;
            let api = api_client()?;
            let source_url = canonical_video_url(&ctx.video_id);
            let start = api
                .post("https://api.tubeoffline.top/v1/job")
                .header("Origin", "https://ivigo.cc")
                .header("Referer", "https://ivigo.cc/")
                .json(&serde_json::json!({
                    "type": "ytcrawler",
                    "params": {
                        "video_url": source_url,
                        "token": "835d948d-f96d-4869-9086-3c326f73322b"
                    }
                }))
                .timeout(Duration::from_secs(20))
                .send()
                .await
                .context("tubeoffline job request")?;
            let start_status = start.status();
            let start_text = start.text().await.unwrap_or_default();
            if !start_status.is_success() {
                anyhow::bail!(
                    "tubeoffline HTTP {start_status}: {}",
                    start_text.chars().take(200).collect::<String>()
                );
            }
            let start: Value = serde_json::from_str(&start_text).context("tubeoffline job JSON")?;
            if start.get("code").and_then(Value::as_i64).unwrap_or(-1) != 0 {
                anyhow::bail!(
                    "tubeoffline no job ({})",
                    start
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("bad answer")
                );
            }
            let job = start
                .pointer("/data/job_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let typ = start
                .pointer("/data/type")
                .and_then(Value::as_str)
                .unwrap_or("ytcrawler")
                .to_string();
            if job.is_empty() {
                anyhow::bail!("tubeoffline returned no job id");
            }
            let deadline = Instant::now() + Duration::from_secs(25);
            let data = loop {
                if ctx.options.is_cancelled() {
                    anyhow::bail!("download cancelled");
                }
                if Instant::now() > deadline {
                    anyhow::bail!("tubeoffline job timed out");
                }
                let check_url =
                    format!("https://api.tubeoffline.top/v1/check?type={typ}&job_id={job}");
                let res = api
                    .get(&check_url)
                    .header("Origin", "https://ivigo.cc")
                    .header("Referer", "https://ivigo.cc/")
                    .timeout(Duration::from_secs(15))
                    .send()
                    .await?
                    .error_for_status()?
                    .json::<Value>()
                    .await?;
                if res.get("code").and_then(Value::as_i64).unwrap_or(-1) != 0 {
                    anyhow::bail!(
                        "tubeoffline check failed ({})",
                        res.get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("bad answer")
                    );
                }
                let d = res.get("data").cloned().unwrap_or(Value::Null);
                let state = d
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if state == "completed" {
                    break d;
                }
                if ["failed", "none", "error", "cancelled"].contains(&state.as_str()) {
                    anyhow::bail!("tubeoffline job {state}");
                }
                tokio::time::sleep(Duration::from_millis(900)).await;
            };
            let formats = data
                .get("formats")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut choices = Vec::new();
            for f in formats {
                let url = json_str(&f, &["url"]);
                if !url.starts_with("http") {
                    continue;
                }
                let vcodec = {
                    let v = json_str(&f, &["vcodec"]);
                    if v.is_empty() { "none".into() } else { v }
                };
                let acodec = {
                    let v = json_str(&f, &["acodec"]);
                    if v.is_empty() { "none".into() } else { v }
                };
                if vcodec != "none" || acodec == "none" {
                    continue;
                }
                let ext = json_str(&f, &["ext"]).to_ascii_lowercase();
                if !matches!(ext.as_str(), "m4a" | "mp4" | "webm" | "mp3") {
                    continue;
                }
                let abr = json_f32(&f, &["abr", "bitrate"]).unwrap_or(0.0);
                let expected = json_u64(&f, &["contentLength", "filesize", "size"]);
                choices.push((url, ext, abr, expected));
            }
            choices.sort_by(|a, b| {
                let am = (a.1 == "m4a" || a.1 == "mp4") as i32;
                let bm = (b.1 == "m4a" || b.1 == "mp4") as i32;
                (bm, (b.2 * 1000.0) as i64).cmp(&(am, (a.2 * 1000.0) as i64))
            });
            if choices.is_empty() {
                anyhow::bail!("tubeoffline returned no separate audio stream");
            }
            let dl = download_client()?;
            let headers = vec![
                ("Referer".to_string(), "https://ivigo.cc/".to_string()),
                ("Origin".to_string(), "https://ivigo.cc".to_string()),
                ("Accept".to_string(), "*/*".to_string()),
            ];
            let (mut title, channel) = oembed_meta(&ctx.video_id).await;
            if title.is_empty() {
                title = json_str(&data, &["title"]);
            }
            let mut errors = Vec::new();
            for (url, ext, _, expected) in choices.into_iter().take(3) {
                if ctx.options.is_cancelled() {
                    anyhow::bail!("download cancelled");
                }
                let out =
                    ctx.work_dir
                        .join(format!("tubeoffline-{}.{}", uuid::Uuid::new_v4(), ext));
                match fetch_stream(&dl, &url, &out, &headers, expected, ctx).await {
                    Ok(_) => {
                        let duration = json_f32(&data, &["duration", "lengthSeconds"]);
                        return Ok(make_audio(
                            out,
                            ctx,
                            if title.is_empty() {
                                format!("YouTube {}", ctx.video_id)
                            } else {
                                title.clone()
                            },
                            channel,
                            duration,
                            String::new(),
                            "tubeoffline",
                        ));
                    }
                    Err(e) => {
                        let _ = std::fs::remove_file(&out);
                        errors.push(e.to_string());
                    }
                }
            }
            Err(anyhow!(
                "tubeoffline download failed: {}",
                errors.join("; ")
            ))
        })
    }
}

// ---------------------------------------------------------------------------
// Invidious (instance list + configured endpoint)
// ---------------------------------------------------------------------------

static INVIDIOUS_INSTANCES: OnceLock<Vec<String>> = OnceLock::new();
static PIPED_INSTANCES: OnceLock<Vec<String>> = OnceLock::new();
static PREFERRED_INVIDIOUS: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static PREFERRED_PIPED: OnceLock<Mutex<Option<String>>> = OnceLock::new();

/// A single mirror may accept the API request but stall on the media download.
/// Bound each instance so one dead mirror cannot consume the whole track budget
/// before later sources get a chance.
const MIRROR_INSTANCE_TIMEOUT: Duration = Duration::from_secs(45);

const INVIDIOUS_SEEDS: &[&str] = &[
    "https://yt.chocolatemoo53.com",
    "https://yewtu.be",
    "https://inv.nadeko.net",
    "https://invidious.nerdvpn.de",
    "https://invidious.f5.si",
    "https://iv.ggtyler.dev",
    "https://invidious.privacyredirect.com",
];

const PIPED_SEEDS: &[&str] = &[
    "https://api.piped.private.coffee",
    "https://pipedapi.kavin.rocks",
    "https://pipedapi.reallyaweso.me",
    "https://pipedapi.darkness.services",
    "https://pipedapi.adminforge.de",
    "https://piped.video",
];

async fn discover_invidious_instances(client: &reqwest::Client) -> Vec<String> {
    let response = match client
        .get("https://api.invidious.io/instances.json?sort_by=health")
        .timeout(Duration::from_secs(8))
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    let Ok(data) = response.json::<Value>().await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let Some(rows) = data.as_array() else {
        return out;
    };
    for row in rows {
        let Some(item) = row.as_array().and_then(|a| a.get(1)) else {
            continue;
        };
        let Some(api) = item.get("api").and_then(Value::as_bool) else {
            continue;
        };
        if !api {
            continue;
        }
        let Some(uri) = item.get("uri").and_then(Value::as_str) else {
            continue;
        };
        if !uri.starts_with("https://") {
            continue;
        }
        let daily = item
            .pointer("/monitor/dailyRatios")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(last) = daily.last() {
            let ratio = last
                .get("ratio")
                .and_then(|v| {
                    v.as_f64()
                        .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
                })
                .unwrap_or(100.0);
            if ratio < 60.0 {
                continue;
            }
        }
        out.push(uri.trim_end_matches('/').to_string());
        if out.len() >= 12 {
            break;
        }
    }
    out
}

async fn discover_piped_instances(client: &reqwest::Client) -> Vec<String> {
    let response = match client
        .get("https://piped-instances.kavin.rocks/")
        .timeout(Duration::from_secs(8))
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    let Ok(data) = response.json::<Value>().await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(items) = data.as_array() {
        for item in items {
            let api = item
                .get("api_url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if api.starts_with("https://") {
                let api = api.trim_end_matches('/').to_string();
                if !out.contains(&api) {
                    out.push(api);
                }
            }
            if out.len() >= 12 {
                break;
            }
        }
    }
    out
}

fn merge_instance_lists(discovered: Vec<String>, seeds: &[&str]) -> Vec<String> {
    // Keep seeds available even when discovery fails, putting previously known
    // useful instances first, then discovered healthy entries.
    let mut out = Vec::new();
    for seed in seeds {
        let s = seed.trim_end_matches('/').to_string();
        if !out.contains(&s) {
            out.push(s);
        }
    }
    for url in discovered {
        let s = url.trim_end_matches('/').to_string();
        if s.starts_with("https://") && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

pub(crate) async fn invidious_instance_urls(client: &reqwest::Client) -> Vec<String> {
    if let Some(v) = INVIDIOUS_INSTANCES.get() {
        return v.clone();
    }
    let list = if let Some(cached) =
        super::components::load_instance_cache("invidious", Duration::from_secs(24 * 3600))
    {
        cached
    } else {
        let discovered = discover_invidious_instances(client).await;
        let list = merge_instance_lists(discovered, INVIDIOUS_SEEDS);
        super::components::store_instance_cache("invidious", &list);
        list
    };
    let _ = INVIDIOUS_INSTANCES.set(list.clone());
    list
}

pub(crate) async fn piped_instance_urls(client: &reqwest::Client) -> Vec<String> {
    if let Some(v) = PIPED_INSTANCES.get() {
        return v.clone();
    }
    let list = if let Some(cached) =
        super::components::load_instance_cache("piped", Duration::from_secs(24 * 3600))
    {
        cached
    } else {
        let discovered = discover_piped_instances(client).await;
        let list = merge_instance_lists(discovered, PIPED_SEEDS);
        super::components::store_instance_cache("piped", &list);
        list
    };
    let _ = PIPED_INSTANCES.set(list.clone());
    list
}

fn prioritized_instances(instances: Vec<String>, preferred: Option<&str>) -> Vec<String> {
    let Some(preferred) = preferred.map(|p| p.trim().trim_end_matches('/')) else {
        return instances;
    };
    let Some(pos) = instances
        .iter()
        .position(|url| url.trim_end_matches('/') == preferred)
    else {
        return instances;
    };
    let mut ordered = instances;
    let chosen = ordered.remove(pos);
    ordered.insert(0, chosen);
    ordered
}

fn ordered_instances(instances: Vec<String>, preferred: Option<&str>) -> Vec<String> {
    let healthy: Vec<String> = instances
        .iter()
        .filter(|url| !instance_in_cooldown(url))
        .cloned()
        .collect();
    let chosen = if healthy.is_empty() {
        instances
    } else {
        healthy
    };
    prioritized_instances(chosen, preferred)
}

fn preferred_instance(slot: &'static OnceLock<Mutex<Option<String>>>) -> Option<String> {
    slot.get()
        .and_then(|lock| lock.lock().ok())
        .and_then(|guard| guard.clone())
}

fn remember_preferred_instance(slot: &'static OnceLock<Mutex<Option<String>>>, url: &str) {
    let slot = slot.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(url.trim_end_matches('/').to_string());
    }
}

async fn try_instance<T, F>(
    ctx: &SourceContext,
    future: F,
) -> std::result::Result<Result<T>, String>
where
    F: std::future::Future<Output = Result<T>>,
{
    let remaining = ctx.remaining();
    if remaining.is_zero() {
        return Err("download budget exhausted".to_string());
    }
    let limit = remaining.min(MIRROR_INSTANCE_TIMEOUT);
    match tokio::time::timeout(limit, future).await {
        Ok(result) => Ok(result),
        Err(_) => Err(format!(
            "instance attempt timed out after {:.1}s",
            limit.as_secs_f32()
        )),
    }
}

async fn download_invidious_instance(
    api: &reqwest::Client,
    dl: &reqwest::Client,
    base: &str,
    ctx: &SourceContext,
    source_label: &str,
) -> Result<DownloadedAudio> {
    let base = base.trim_end_matches('/');
    let endpoint = format!(
        "{base}/api/v1/videos/{}?fields=title,author,lengthSeconds,description,adaptiveFormats,formatStreams&local=true",
        ctx.video_id
    );
    let response = api
        .get(&endpoint)
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .with_context(|| format!("invidious {base} request"))?;
    let status = response.status();
    if !status.is_success() {
        anyhow::bail!("invidious {base} HTTP {status}");
    }
    let data: Value = response
        .json()
        .await
        .with_context(|| format!("invidious {base} JSON"))?;
    let mut formats = data
        .get("adaptiveFormats")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(progressive) = data.get("formatStreams").and_then(Value::as_array) {
        formats.extend(progressive.iter().cloned());
    }
    let mut choices = Vec::new();
    for f in formats {
        let raw = json_str(&f, &["url"]);
        if raw.is_empty() {
            continue;
        }
        let mime = json_str(&f, &["type", "mimeType"]).to_ascii_lowercase();
        if !mime.starts_with("audio/") {
            continue;
        }
        let url = resolve_url(base, &raw);
        let bitrate = json_u64(&f, &["bitrate", "averageBitrate"]).unwrap_or(0);
        let expected = json_u64(&f, &["clen", "contentLength", "size"]);
        choices.push((url, mime, bitrate, expected));
    }
    choices.sort_by(|a, b| {
        let am = (a.1.contains("mp4") || a.1.contains("m4a") || a.1.contains("aac")) as i32;
        let bm = (b.1.contains("mp4") || b.1.contains("m4a") || b.1.contains("aac")) as i32;
        bm.cmp(&am).then_with(|| b.2.cmp(&a.2))
    });
    if choices.is_empty() {
        anyhow::bail!("invidious {base}: no audio stream");
    }
    let title = json_str(&data, &["title"]);
    let channel = json_str(&data, &["author"]);
    let duration = json_f32(&data, &["lengthSeconds"]);
    let description = json_str(&data, &["description"]);
    let headers = default_headers();
    let mut errors = Vec::new();
    for (url, mime, _, expected) in choices.into_iter().take(3) {
        if ctx.options.is_cancelled() {
            anyhow::bail!("download cancelled");
        }
        let ext = extension_from_mime(&mime, "");
        let out = ctx
            .work_dir
            .join(format!("invidious-{}.{}", uuid::Uuid::new_v4(), ext));
        match fetch_stream(dl, &url, &out, &headers, expected, ctx).await {
            Ok(_) => {
                return Ok(make_audio(
                    out,
                    ctx,
                    title,
                    channel,
                    duration,
                    description,
                    source_label,
                ));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&out);
                errors.push(e.to_string());
            }
        }
    }
    Err(anyhow!("invidious {base}: {}", errors.join("; ")))
}

pub struct InvidiousSource;

impl AudioSource for InvidiousSource {
    fn name(&self) -> &'static str {
        "invidious"
    }

    fn fetch<'a>(&'a self, ctx: &'a SourceContext) -> BoxFuture<'a, Result<DownloadedAudio>> {
        Box::pin(async move {
            std::fs::create_dir_all(&ctx.work_dir)?;
            let api = api_client()?;
            let dl = download_client()?;
            let preferred = preferred_instance(&PREFERRED_INVIDIOUS);
            let instances =
                ordered_instances(invidious_instance_urls(&api).await, preferred.as_deref());
            let mut errs = Vec::new();
            for base in instances {
                if ctx.options.is_cancelled() {
                    anyhow::bail!("download cancelled");
                }
                if ctx.remaining().is_zero() {
                    errs.push(format!("{base}: skipped (download budget exhausted)"));
                    break;
                }
                match try_instance(
                    ctx,
                    download_invidious_instance(&api, &dl, &base, ctx, "invidious"),
                )
                .await
                {
                    Ok(Ok(audio)) => {
                        note_instance_success(&base);
                        remember_preferred_instance(&PREFERRED_INVIDIOUS, &base);
                        return Ok(audio);
                    }
                    Ok(Err(e)) => {
                        let msg = format!("{e:#}");
                        note_instance_failure(&base, &msg);
                        errs.push(format!("{base}: {msg}"));
                    }
                    Err(msg) => {
                        note_instance_failure(&base, &msg);
                        errs.push(format!("{base}: {msg}"));
                    }
                }
            }
            Err(anyhow!("Invidious failed:\n{}", errs.join("\n")))
        })
    }
}

pub struct EndpointSource;

impl EndpointSource {
    pub fn configured() -> bool {
        endpoint_base().is_some()
    }
}

fn endpoint_base() -> Option<String> {
    for key in [
        "DLYT_TUBEHAUS_URL",
        "DLYT_INVIDIOUS_URL",
        "DLYT_SELFHOSTED_URL",
    ] {
        if let Ok(v) = std::env::var(key) {
            let v = v.trim().trim_end_matches('/').to_string();
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

impl AudioSource for EndpointSource {
    fn name(&self) -> &'static str {
        "self-hosted-endpoint"
    }

    fn available(&self, _ctx: &SourceContext) -> bool {
        Self::configured()
    }

    fn fetch<'a>(&'a self, ctx: &'a SourceContext) -> BoxFuture<'a, Result<DownloadedAudio>> {
        Box::pin(async move {
            let base = endpoint_base().ok_or_else(|| {
                anyhow!("no self-hosted Invidious-compatible endpoint configured")
            })?;
            std::fs::create_dir_all(&ctx.work_dir)?;
            let api = api_client()?;
            let dl = download_client()?;
            match download_invidious_instance(&api, &dl, &base, ctx, "self-hosted-endpoint").await {
                Ok(audio) => {
                    note_instance_success(&base);
                    Ok(audio)
                }
                Err(e) => {
                    note_instance_failure(&base, &e.to_string());
                    Err(e)
                }
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Piped
// ---------------------------------------------------------------------------

async fn download_piped_instance(
    api: &reqwest::Client,
    dl: &reqwest::Client,
    base: &str,
    ctx: &SourceContext,
) -> Result<DownloadedAudio> {
    let base = base.trim_end_matches('/');
    let response = api
        .get(format!("{base}/streams/{}", ctx.video_id))
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .with_context(|| format!("piped {base} request"))?;
    let status = response.status();
    if !status.is_success() {
        anyhow::bail!("piped {base} HTTP {status}");
    }
    let data: Value = response
        .json()
        .await
        .with_context(|| format!("piped {base} JSON"))?;
    let (audio_streams, from_audio_list) =
        if let Some(list) = data.get("audioStreams").and_then(Value::as_array) {
            (list.clone(), true)
        } else {
            (
                data.get("adaptiveFormats")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
                false,
            )
        };
    let mut choices = Vec::new();
    for f in audio_streams {
        let raw = match f.get("url").and_then(Value::as_str) {
            Some(u) if !u.trim().is_empty() => u.trim().to_string(),
            _ => continue,
        };
        let mime = json_str(&f, &["mimeType", "mime", "type"]).to_ascii_lowercase();
        if mime.starts_with("video/") {
            continue;
        }
        if !from_audio_list && !mime.contains("audio") {
            continue;
        }
        if from_audio_list && !mime.is_empty() && !mime.contains("audio") {
            continue;
        }
        let url = resolve_url(base, &raw);
        let bitrate = json_u64(&f, &["bitrate", "averageBitrate"]).unwrap_or(0);
        let expected = json_u64(&f, &["contentLength", "clen", "size"]);
        choices.push((url, mime, bitrate, expected, raw.starts_with('/')));
    }
    choices.sort_by(|a, b| {
        let am = (a.1.contains("mp4") || a.1.contains("m4a") || a.1.contains("aac")) as i32;
        let bm = (b.1.contains("mp4") || b.1.contains("m4a") || b.1.contains("aac")) as i32;
        bm.cmp(&am).then_with(|| b.2.cmp(&a.2))
    });
    if choices.is_empty() {
        anyhow::bail!("piped {base}: no audio stream");
    }
    let title = json_str(&data, &["title"]);
    let channel = json_str(&data, &["uploader", "uploaderName"]);
    let duration = json_f32(&data, &["duration", "lengthSeconds"]);
    let description = json_str(&data, &["description"]);
    let mut errors = Vec::new();
    for (url, mime, _, expected, proxied) in choices.into_iter().take(3) {
        if ctx.options.is_cancelled() {
            anyhow::bail!("download cancelled");
        }
        let ext = if mime.contains("webm") {
            "webm"
        } else if mime.contains("mp4") || mime.contains("m4a") || mime.contains("aac") {
            "m4a"
        } else {
            extension_from_mime(&mime, "")
        };
        let out = ctx
            .work_dir
            .join(format!("piped-{}.{}", uuid::Uuid::new_v4(), ext));
        let headers = if proxied {
            vec![
                ("Referer".to_string(), format!("{base}/")),
                ("Accept".to_string(), "*/*".to_string()),
            ]
        } else {
            default_headers()
        };
        match fetch_stream(dl, &url, &out, &headers, expected, ctx).await {
            Ok(_) => {
                return Ok(make_audio(
                    out,
                    ctx,
                    title,
                    channel,
                    duration,
                    description,
                    "piped",
                ));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&out);
                errors.push(e.to_string());
            }
        }
    }
    Err(anyhow!("piped {base}: {}", errors.join("; ")))
}

pub struct PipedSource;

impl AudioSource for PipedSource {
    fn name(&self) -> &'static str {
        "piped"
    }

    fn fetch<'a>(&'a self, ctx: &'a SourceContext) -> BoxFuture<'a, Result<DownloadedAudio>> {
        Box::pin(async move {
            std::fs::create_dir_all(&ctx.work_dir)?;
            let api = api_client()?;
            let dl = download_client()?;
            let preferred = preferred_instance(&PREFERRED_PIPED);
            let instances =
                ordered_instances(piped_instance_urls(&api).await, preferred.as_deref());
            let mut errs = Vec::new();
            for base in instances {
                if ctx.options.is_cancelled() {
                    anyhow::bail!("download cancelled");
                }
                if ctx.remaining().is_zero() {
                    errs.push(format!("{base}: skipped (download budget exhausted)"));
                    break;
                }
                match try_instance(ctx, download_piped_instance(&api, &dl, &base, ctx)).await {
                    Ok(Ok(audio)) => {
                        note_instance_success(&base);
                        remember_preferred_instance(&PREFERRED_PIPED, &base);
                        return Ok(audio);
                    }
                    Ok(Err(e)) => {
                        let msg = format!("{e:#}");
                        note_instance_failure(&base, &msg);
                        errs.push(format!("{base}: {msg}"));
                    }
                    Err(msg) => {
                        note_instance_failure(&base, &msg);
                        errs.push(format!("{base}: {msg}"));
                    }
                }
            }
            Err(anyhow!("Piped failed:\n{}", errs.join("\n")))
        })
    }
}

// ---------------------------------------------------------------------------
// Opt-in music catalogue
// ---------------------------------------------------------------------------

pub struct CatalogSource;

impl AudioSource for CatalogSource {
    fn name(&self) -> &'static str {
        "music-catalog"
    }

    fn available(&self, ctx: &SourceContext) -> bool {
        ctx.options.allow_catalog
    }

    fn fetch<'a>(&'a self, ctx: &'a SourceContext) -> BoxFuture<'a, Result<DownloadedAudio>> {
        Box::pin(async move {
            std::fs::create_dir_all(&ctx.work_dir)?;
            let mut audio =
                catalog::download_audio_music_catalog(&ctx.video_id, &ctx.work_dir, &ctx.options)
                    .await?;
            if audio.source.is_empty() {
                audio.source = "music-catalog".into();
            }
            audio.substituted = true;
            Ok(audio)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samplecut_key_ignores_blank_values() {
        assert_eq!(samplecut_key_from(None), None);
        assert_eq!(samplecut_key_from(Some("   ".into())), None);
        assert_eq!(
            samplecut_key_from(Some(" sc_test ".into())),
            Some("sc_test".into())
        );
    }

    #[test]
    fn preferred_instance_moves_to_front() {
        let instances = vec![
            "https://a.example".to_string(),
            "https://b.example/".to_string(),
            "https://c.example".to_string(),
        ];
        assert_eq!(
            prioritized_instances(instances.clone(), Some("https://b.example")),
            vec![
                "https://b.example/".to_string(),
                "https://a.example".to_string(),
                "https://c.example".to_string(),
            ]
        );
        assert_eq!(prioritized_instances(instances.clone(), None), instances);
        assert_eq!(
            prioritized_instances(instances.clone(), Some("https://missing.example")),
            instances
        );
    }

    #[test]
    fn ytdl_base_normalizes_override_and_defaults_to_public_instance() {
        assert_eq!(ytdl_base_from(None), YTDL_PUBLIC_BASE);
        assert_eq!(ytdl_base_from(Some("   ".into())), YTDL_PUBLIC_BASE);
        assert_eq!(
            ytdl_base_from(Some(" https://yt.example/ ".into())),
            "https://yt.example"
        );
    }

    #[test]
    fn ytdl_response_parses_confirmed_audio() {
        let value = serde_json::json!({
            "creator": "Gifted Tech",
            "results": {
                "title": "Track Title",
                "author": "Channel",
                "durationSeconds": 285,
                "probe": { "ok": true, "detail": "hls last segment 200" },
                "audio": { "format": "m4a", "sizeBytes": 4613618 },
                "streaming": {
                    "audioUrl": "https://yt.example/api/file/token/audio"
                },
                "download": {
                    "audioUrl": "https://yt.example/api/file/token/audio?download=true"
                }
            }
        });
        let link = parse_ytdl_response("https://yt.example", &value).unwrap();
        assert_eq!(link.title, "Track Title");
        assert_eq!(link.author, "Channel");
        assert_eq!(link.duration, Some(285.0));
        assert_eq!(link.audio_url, "https://yt.example/api/file/token/audio");
        assert_eq!(link.ext, "m4a");
    }

    #[test]
    fn ytdl_response_falls_back_to_download_url_and_requires_probe() {
        let value = serde_json::json!({
            "results": {
                "probe": { "ok": true },
                "download": { "audioUrl": "/api/file/token/audio?download=true" }
            }
        });
        let link = parse_ytdl_response("https://yt.example", &value).unwrap();
        assert_eq!(
            link.audio_url,
            "https://yt.example/api/file/token/audio?download=true"
        );
        assert_eq!(link.ext, "m4a");

        let failed_probe = serde_json::json!({
            "results": {
                "probe": { "ok": false, "detail": "preview only" },
                "streaming": { "audioUrl": "https://yt.example/audio" }
            }
        });
        let err = parse_ytdl_response("https://yt.example", &failed_probe)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("preview only"), "{err}");

        let missing_probe = serde_json::json!({
            "results": { "streaming": { "audioUrl": "https://yt.example/audio" } }
        });
        assert!(parse_ytdl_response("https://yt.example", &missing_probe).is_err());
    }

    #[test]
    fn ytdl_response_surfaces_api_error() {
        let value = serde_json::json!({ "error": "rate limited" });
        let err = parse_ytdl_response("https://yt.example", &value)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("rate limited"), "{err}");
    }
}
