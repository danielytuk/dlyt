use anyhow::{Context, Result, anyhow};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use url::Url;

pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";

#[derive(Debug, Clone)]
pub struct DownloadedAudio {
    pub path: PathBuf,
    pub title: String,
    pub channel: String,
    pub source_url: String,
    pub source_id: String,
    pub duration_seconds: Option<f32>,
    pub description: String,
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
    Regex::new(r"(?i)(https?://)?(www\.)?(youtube\.com/watch\?v=[\w-]{6,}.*|youtu\.be/[\w-]{6,}.*|youtube\.com/shorts/[\w-]{6,}.*|youtube\.com/playlist\?list=[\w-]{6,}.*)").unwrap()
}
pub fn valid_youtube_url(text: &str) -> bool {
    youtube_regex().is_match(text.trim())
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
    if let Some((_, v)) = p.query_pairs().find(|(k, _)| k == "v") {
        if !v.is_empty() {
            return v.into_owned();
        }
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
    std::fs::create_dir_all(work_dir)?;
    match download_audio_native(url, work_dir).await {
        Ok(x) => Ok(x),
        Err(native_err) => {
            let id = extract_youtube_id(url);
            if id.is_empty() {
                return Err(native_err);
            }
            let mut fallback_errors = vec![format!("native YouTube: {native_err}")];
            match download_audio_piped(&id, work_dir).await {
                Ok(x) => return Ok(x),
                Err(e) => fallback_errors.push(format!("Piped: {e}")),
            }
            match download_audio_invidious(&id, work_dir).await {
                Ok(x) => return Ok(x),
                Err(e) => fallback_errors.push(format!("Invidious: {e}")),
            }
            Err(anyhow!(
                "download failed; ordered public fallbacks exhausted\n{}",
                fallback_errors.join("\n")
            ))
        }
    }
}

#[cfg(feature = "youtube")]
async fn download_audio_native(url: &str, work_dir: &Path) -> Result<DownloadedAudio> {
    use rusty_ytdl::Video;
    let video = Video::new(url)?;
    let info = video.get_basic_info().await.context("YouTube info")?;
    let details = &info.video_details;
    if details.is_private {
        anyhow::bail!("private/restricted video; not attempting access-control bypass");
    }
    if details.age_restricted {
        anyhow::bail!(
            "age-restricted video; explicitly authorized formats are not attempted without user authorization"
        );
    }
    let title = details.title.clone();
    let channel = details.owner_channel_name.clone();
    let source_id = details
        .video_id
        .clone()
        .if_empty_owned(extract_youtube_id(url));
    let source_url = if details.video_url.is_empty() {
        canonical_video_url(&source_id)
    } else {
        details.video_url.clone()
    };
    let duration_seconds = details
        .length_seconds
        .parse::<f32>()
        .ok()
        .filter(|x| *x > 0.0);
    let format = choose_native_audio_format(&info.formats)
        .ok_or_else(|| anyhow!("no publicly accessible audio-only or audio format found"))?;
    let stream_url = format.url.clone();
    let ext = extension_from_mime(
        &format.mime_type.mime.to_string(),
        &format.mime_type.container,
    );
    let output = work_dir.join(format!("native-{}.{ext}", uuid::Uuid::new_v4()));
    download_stream_to_file(&stream_url, &output).await?;
    Ok(DownloadedAudio {
        path: output,
        title,
        channel,
        source_url,
        source_id,
        duration_seconds,
        description: details.description.clone(),
    })
}

#[cfg(not(feature = "youtube"))]
async fn download_audio_native(_url: &str, _work_dir: &Path) -> Result<DownloadedAudio> {
    Err(anyhow!("native YouTube support not compiled"))
}

#[cfg(feature = "youtube")]
fn choose_native_audio_format(
    formats: &[rusty_ytdl::VideoFormat],
) -> Option<&rusty_ytdl::VideoFormat> {
    let mut scored = formats
        .iter()
        .filter(|f| !f.url.is_empty() && f.has_audio && !f.is_live)
        .map(|f| {
            let mime = f.mime_type.mime.to_string().to_lowercase();
            let audio_only = !f.has_video;
            let mime_audio = mime.starts_with("audio");
            let direct = !f.is_hls && !f.is_dash_mpd;
            let webm = mime.contains("webm");
            let score = (audio_only as i32 * 1000)
                + (mime_audio as i32 * 500)
                + (direct as i32 * 250)
                + (webm as i32 * 20)
                + (f.bitrate as i32 / 1000);
            (f, score)
        })
        .collect::<Vec<_>>();
    scored.sort_by(|a, b| b.1.cmp(&a.1));
    scored.first().map(|x| x.0)
}

async fn download_stream_to_file(stream_url: &str, output: &Path) -> Result<()> {
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(std::time::Duration::from_secs(300))
        .build()?;
    let response = client
        .get(stream_url)
        .header(reqwest::header::REFERER, "https://www.youtube.com/")
        .send()
        .await?
        .error_for_status()?;
    let tmp = output.with_extension(format!("part-{}", uuid::Uuid::new_v4()));
    let mut file = tokio::fs::File::create(&tmp).await?;
    let mut stream = response.bytes_stream();
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    drop(file);
    tokio::fs::rename(&tmp, output).await?;
    Ok(())
}

async fn download_audio_piped(id: &str, work_dir: &Path) -> Result<DownloadedAudio> {
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let data = client
        .get(format!("https://piped.video/api/v1/streams/{id}"))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let streams = data
        .get("audioStreams")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| {
            data.get("adaptiveFormats")
                .and_then(Value::as_array)
                .cloned()
        })
        .unwrap_or_default();
    let mut choices = Vec::new();
    for s in streams {
        let url = s
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if url.is_empty() {
            continue;
        }
        let mime = s
            .get("mimeType")
            .and_then(Value::as_str)
            .or_else(|| s.get("mime").and_then(Value::as_str))
            .unwrap_or("")
            .to_lowercase();
        if !mime.starts_with("audio") && !mime.contains("audio") && !url.contains("audio") {
            continue;
        }
        let bitrate = s
            .get("bitrate")
            .and_then(Value::as_i64)
            .or_else(|| s.get("averageBitrate").and_then(Value::as_i64))
            .unwrap_or(0);
        choices.push((url, mime, bitrate));
    }
    choices.sort_by(|a, b| b.2.cmp(&a.2));
    let (stream_url, mime, _) = choices
        .first()
        .cloned()
        .ok_or_else(|| anyhow!("no audio stream"))?;
    let output = work_dir.join(format!("piped-{}.m4a", uuid::Uuid::new_v4()));
    let output = if mime.contains("webm") {
        output.with_extension("webm")
    } else {
        output
    };
    download_stream_to_file(&stream_url, &output).await?;
    Ok(DownloadedAudio {
        path: output,
        title: s(&data, "title"),
        channel: s(&data, "uploader"),
        source_url: canonical_video_url(id),
        source_id: id.into(),
        duration_seconds: data
            .get("duration")
            .and_then(Value::as_f64)
            .map(|x| x as f32),
        description: s(&data, "description"),
    })
}

async fn download_audio_invidious(id: &str, work_dir: &Path) -> Result<DownloadedAudio> {
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let data = client
        .get(format!("https://yewtu.be/api/v1/videos/{id}"))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let fmts = data
        .get("adaptiveFormats")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| data.get("formatStreams").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    let mut choices = Vec::new();
    for f in fmts {
        let url = s(&f, "url");
        if url.is_empty() {
            continue;
        }
        let mime = s(&f, "type")
            .if_empty_owned(s(&f, "mimeType"))
            .to_lowercase();
        if !mime.starts_with("audio") {
            continue;
        }
        let bitrate = f.get("bitrate").and_then(Value::as_i64).unwrap_or(0);
        choices.push((url, mime, bitrate));
    }
    choices.sort_by(|a, b| b.2.cmp(&a.2));
    let (stream_url, mime, _) = choices
        .first()
        .cloned()
        .ok_or_else(|| anyhow!("no audio stream"))?;
    let output = work_dir.join(format!("invidious-{}.m4a", uuid::Uuid::new_v4()));
    let output = if mime.contains("webm") {
        output.with_extension("webm")
    } else {
        output
    };
    download_stream_to_file(&stream_url, &output).await?;
    Ok(DownloadedAudio {
        path: output,
        title: s(&data, "title"),
        channel: s(&data, "author"),
        source_url: canonical_video_url(id),
        source_id: id.into(),
        duration_seconds: s(&data, "lengthSeconds").parse::<f32>().ok(),
        description: s(&data, "description"),
    })
}

pub async fn list_playlist(url: &str) -> Result<Playlist> {
    let id = extract_playlist_id(url);
    if id.is_empty() {
        anyhow::bail!("not a YouTube playlist URL");
    }
    match list_playlist_invidious(&id).await {
        Ok(p) if !p.entries.is_empty() => return Ok(p),
        _ => {}
    }
    list_playlist_html(&id).await
}

async fn list_playlist_invidious(id: &str) -> Result<Playlist> {
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let data = client
        .get(format!("https://yewtu.be/api/v1/playlists/{id}"))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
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
    Ok(Playlist {
        title: s(&data, "title").if_empty_owned("Playlist".into()),
        entries,
    })
}

async fn list_playlist_html(id: &str) -> Result<Playlist> {
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let url = format!("https://www.youtube.com/playlist?list={id}");
    let html = client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let video_re = Regex::new(r#"(?:"videoId"\s*:\s*"|"videoId":"|watch\?v=)([\w-]{11})"#).unwrap();
    let mut seen = BTreeSet::new();
    let mut entries = Vec::new();
    for cap in video_re.captures_iter(&html) {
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
    let title_re = Regex::new(r"(?is)<title>(.*?)</title>").unwrap();
    let title = title_re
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

fn extension_from_mime(mime: &str, container: &str) -> &'static str {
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
