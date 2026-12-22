use super::ProgressCallback;
use anyhow::{Context, Result, bail};
use futures::StreamExt;
use reqwest::header::{CONTENT_RANGE, CONTENT_TYPE, RANGE};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// Upper bound for any single audio download. Longer audio (multi-hour sets)
/// is still far below this; anything above is a misbehaving or malicious server.
pub const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
pub const MIN_AUDIO_BYTES: u64 = 4096;
const ONE_MIB: u64 = 1024 * 1024;

/// Reject obvious non-audio HTTP payloads before reading the body.
pub fn reject_content_type(value: &str) -> Result<()> {
    let ct = value.trim().to_ascii_lowercase();
    if ct.is_empty() {
        return Ok(());
    }
    let media = ct.split(';').next().unwrap_or("").trim();
    if media.starts_with("text/")
        || media.contains("html")
        || media.contains("json")
        || media.contains("xml")
        || media.contains("javascript")
        || media.contains("x-shockwave-flash")
    {
        bail!("stream returned non-audio content-type ({ct})");
    }
    Ok(())
}

/// Inspect the leading bytes of a payload. Returns the detected container name
/// when the bytes look like a known audio container, or a descriptive error
/// when they look like text or an unknown format.
pub fn sniff_audio_bytes(head: &[u8]) -> Result<&'static str> {
    let trimmed: Vec<u8> = head
        .iter()
        .copied()
        .skip_while(|b| b.is_ascii_whitespace())
        .collect();
    if trimmed.is_empty() {
        bail!("invalid audio: empty payload");
    }
    match trimmed[0] {
        b'<' => bail!("invalid audio: payload looks like HTML/XML text, not audio"),
        b'{' | b'[' => bail!("invalid audio: payload looks like JSON text, not audio"),
        _ => {}
    }
    if trimmed.starts_with(b"ID3") {
        return Ok("mp3");
    }
    if trimmed.len() >= 2 && trimmed[0] == 0xFF && (trimmed[1] & 0xE0) == 0xE0 {
        return Ok("mpeg");
    }
    if trimmed.len() >= 8 && &trimmed[4..8] == b"ftyp" {
        return Ok("mp4");
    }
    if trimmed.len() >= 4 && trimmed[0..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        return Ok("webm");
    }
    if trimmed.len() >= 4 && &trimmed[0..4] == b"OggS" {
        return Ok("ogg");
    }
    if trimmed.len() >= 4 && &trimmed[0..4] == b"fLaC" {
        return Ok("flac");
    }
    if trimmed.len() >= 12 && &trimmed[0..4] == b"RIFF" && &trimmed[8..12] == b"WAVE" {
        return Ok("wav");
    }
    bail!("invalid audio: unrecognized container signature")
}

fn parse_content_range_total(value: &str) -> Option<u64> {
    let (range, total) = value.split_once('/')?;
    let total = total.trim();
    if total == "*" {
        return None;
    }
    let total = total.parse::<u64>().ok()?;
    // Only full-file responses starting at byte zero are accepted.
    let start = range
        .trim()
        .strip_prefix("bytes ")
        .and_then(|r| r.split('-').next())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    (start == 0).then_some(total)
}

fn cancelled(token: &Option<Arc<AtomicBool>>) -> bool {
    token
        .as_ref()
        .map(|t| t.load(Ordering::Relaxed))
        .unwrap_or(false)
}

pub async fn download_stream(
    client: &reqwest::Client,
    url: &str,
    output: &Path,
    headers: &[(String, String)],
    cancellation: Option<Arc<AtomicBool>>,
    progress: Option<ProgressCallback>,
) -> Result<u64> {
    download_stream_with_expected(client, url, output, headers, cancellation, progress, None).await
}

/// Stream a full audio file to a temporary sibling file, enforce content-type,
/// content-length/range completeness and size bounds, then atomically rename it
/// to `output`. The temporary file is always removed on failure or cancel.
pub async fn download_stream_with_expected(
    client: &reqwest::Client,
    url: &str,
    output: &Path,
    headers: &[(String, String)],
    cancellation: Option<Arc<AtomicBool>>,
    progress: Option<ProgressCallback>,
    expected_len: Option<u64>,
) -> Result<u64> {
    if cancelled(&cancellation) {
        bail!("download cancelled");
    }
    let tmp = output.with_extension(format!("part-{}", uuid::Uuid::new_v4()));
    let mut req = client.get(url).timeout(Duration::from_secs(300));
    let has_range = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("range"));
    if !has_range {
        match expected_len {
            Some(n) if n > 0 => {
                req = req.header(RANGE, format!("bytes=0-{}", n - 1));
            }
            _ => {
                req = req.header(RANGE, "bytes=0-");
            }
        }
    }
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let response = req.send().await.context("stream request")?;
    let status = response.status();
    if !(status.is_success() || status.as_u16() == 206) {
        bail!("stream HTTP {status}");
    }
    if let Some(ct) = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    {
        reject_content_type(ct)?;
    }
    let content_range = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let declared_total = match content_range.as_deref() {
        Some(cr) => parse_content_range_total(cr),
        None => response.content_length(),
    };
    if let Some(total) = declared_total
        && total > MAX_DOWNLOAD_BYTES
    {
        bail!("stream too large ({total} bytes)");
    }
    if let Some(exp) = expected_len
        && exp > MAX_DOWNLOAD_BYTES
    {
        bail!("expected stream too large ({exp} bytes)");
    }

    let result: Result<u64> = async {
        let file = tokio::fs::File::create(&tmp)
            .await
            .with_context(|| format!("create temp download {}", tmp.display()))?;
        let mut file = tokio::io::BufWriter::with_capacity(64 * 1024, file);
        let mut stream = response.bytes_stream();
        let mut downloaded: u64 = 0;
        let mut last_report: u64 = 0;
        let mut head: Vec<u8> = Vec::new();
        let mut head_checked = false;
        while let Some(chunk) = stream.next().await {
            if cancelled(&cancellation) {
                bail!("download cancelled");
            }
            let chunk = chunk.context("read stream chunk")?;
            if chunk.is_empty() {
                continue;
            }
            if !head_checked {
                head.extend_from_slice(&chunk[..chunk.len().min(512 - head.len())]);
                if head.len() >= 512 {
                    sniff_audio_bytes(&head)?;
                    head_checked = true;
                }
            }
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            if downloaded > MAX_DOWNLOAD_BYTES {
                bail!("stream exceeded maximum size of {MAX_DOWNLOAD_BYTES} bytes");
            }
            file.write_all(&chunk).await?;
            if downloaded.saturating_sub(last_report) >= 256 * 1024 {
                last_report = downloaded;
                if let Some(cb) = &progress {
                    match declared_total.or(expected_len) {
                        Some(total) if total > 0 => cb(format!(
                            "Downloading audio… {:.0}% ({} / {} bytes)",
                            downloaded as f64 * 100.0 / total as f64,
                            downloaded,
                            total
                        )),
                        _ => cb(format!("Downloading audio… {downloaded} bytes")),
                    }
                }
            }
        }
        if !head_checked && !head.is_empty() {
            sniff_audio_bytes(&head)?;
        }
        tokio::io::AsyncWriteExt::flush(&mut file).await?;
        drop(file);

        if downloaded < 1024 {
            bail!("stream too small ({downloaded} bytes)");
        }
        if let Some(total) = declared_total
            && downloaded != total {
                if downloaded <= ONE_MIB + 65536 && downloaded < total {
                    bail!(
                        "truncated stream: server capped download at ~1 MiB (got {downloaded} of {total} bytes)"
                    );
                }
                bail!("truncated stream: got {downloaded} of {total} declared bytes");
            }
        if let Some(exp) = expected_len
            && downloaded < exp {
                if downloaded <= ONE_MIB + 65536 {
                    bail!(
                        "truncated stream: server capped download at ~1 MiB (got {downloaded} bytes, expected {exp})"
                    );
                }
                bail!("truncated stream: got {downloaded} bytes, expected {exp}");
            }
        Ok(downloaded)
    }
    .await;

    match result {
        Ok(downloaded) => {
            if let Err(err) = tokio::fs::rename(&tmp, output).await {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(err)
                    .with_context(|| format!("rename {} to {}", tmp.display(), output.display()));
            }
            if let Some(cb) = &progress {
                cb(format!("Downloaded {downloaded} bytes"));
            }
            Ok(downloaded)
        }
        Err(err) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            Err(err)
        }
    }
}

/// Validate that a downloaded file is safe, genuine, complete, decodable audio.
/// This catches HTML/JSON error pages, tiny files, unknown containers, decode
/// corruption, and streams that YouTube or a mirror cut off part way.
pub async fn validate_audio(path: &Path, expected_duration: Option<f32>) -> Result<f32> {
    let len = tokio::fs::metadata(path)
        .await
        .with_context(|| format!("stat downloaded audio {}", path.display()))?
        .len();
    if len < MIN_AUDIO_BYTES {
        bail!("invalid audio: file is only {len} bytes");
    }
    if len > MAX_DOWNLOAD_BYTES {
        bail!("invalid audio: file is too large ({len} bytes)");
    }
    let path_owned = path.to_path_buf();
    let probe = tokio::task::spawn_blocking(move || -> Result<crate::audio::AudioProbe> {
        {
            use std::io::Read;
            let mut head = [0u8; 64];
            let mut f = std::fs::File::open(&path_owned)
                .with_context(|| format!("open downloaded audio {}", path_owned.display()))?;
            let n = f.read(&mut head).unwrap_or(0);
            sniff_audio_bytes(&head[..n])?;
        }
        crate::audio::probe_audio(&path_owned)
            .with_context(|| format!("invalid audio: could not decode {}", path_owned.display()))
    })
    .await
    .context("audio validation worker")??;
    if probe.truncated {
        bail!(
            "truncated audio: container {} ended early ({} packets, {} frames)",
            probe.container,
            probe.packets,
            probe.decoded_frames
        );
    }
    if probe.failed_packets > 0 {
        bail!(
            "invalid audio: {} packet(s) failed to decode ({} decoded packets)",
            probe.failed_packets,
            probe.packets
        );
    }
    if probe.sample_rate < 8_000 || probe.sample_rate > 192_000 || probe.channels == 0 {
        bail!(
            "invalid audio: implausible stream parameters ({} Hz, {} channels)",
            probe.sample_rate,
            probe.channels
        );
    }
    let actual = probe.duration_seconds;
    if actual < 0.5 {
        bail!("invalid audio: decoded duration is only {actual:.2}s");
    }
    if let Some(expected) = expected_duration.filter(|x| *x > 1.0) {
        let tolerance = (expected * 0.04).max(3.0);
        if actual + tolerance < expected {
            bail!("truncated audio: decoded {actual:.1}s but expected about {expected:.1}s");
        }
        if actual > expected + tolerance {
            bail!(
                "invalid audio: decoded {actual:.1}s but expected about {expected:.1}s (wrong-speed or mismatched audio)"
            );
        }
        // Catch common sample-rate confusion (e.g. 48k decoded as 44.1k => ~8.8% longer)
        // that can slip under loose tolerances for long tracks.
        let ratio = actual / expected;
        let wrong_rate = [(48000.0f32 / 44100.0), (44100.0f32 / 48000.0)]
            .iter()
            .any(|r| (ratio - r).abs() < 0.015);
        if wrong_rate {
            bail!(
                "invalid audio: decoded {actual:.1}s but expected about {expected:.1}s (likely sample-rate mismatch)"
            );
        }
    }
    Ok(actual)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn validates_generated_audio_and_detects_truncation() {
        let path = crate::audio::temp_path("wav");
        crate::audio::generated_test_wav(&path, 2, 440.0).unwrap();
        let duration = validate_audio(&path, Some(2.0)).await.unwrap();
        assert!((duration - 2.0).abs() < 0.2, "duration was {duration}");
        let err = validate_audio(&path, Some(20.0)).await.unwrap_err();
        assert!(err.to_string().contains("truncated"), "{err}");
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn rejects_audio_much_longer_than_expected() {
        let path = crate::audio::temp_path("wav");
        crate::audio::generated_test_wav(&path, 12, 440.0).unwrap();
        let err = validate_audio(&path, Some(5.5)).await.unwrap_err();
        assert!(
            err.to_string().contains("wrong-speed or mismatched audio"),
            "{err}"
        );
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn rejects_tiny_or_non_audio_files() {
        let path = crate::audio::temp_path("mp3");
        std::fs::write(&path, b"<html>not audio</html>").unwrap();
        assert!(validate_audio(&path, None).await.is_err());
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn rejects_large_html_and_json_payloads() {
        let path = crate::audio::temp_path("mp3");
        let mut html = b"<!DOCTYPE html><html><body>".to_vec();
        html.resize(8192, b' ');
        std::fs::write(&path, &html).unwrap();
        let err = validate_audio(&path, None).await.unwrap_err();
        assert!(err.to_string().contains("HTML"), "{err}");
        let json = format!("{{\"error\":\"blocked\"}}{}", " ".repeat(8192));
        std::fs::write(&path, json).unwrap();
        let err = validate_audio(&path, None).await.unwrap_err();
        assert!(err.to_string().contains("JSON"), "{err}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn sniffs_containers_and_content_types() {
        assert_eq!(sniff_audio_bytes(b"ID3\x04\x00").unwrap(), "mp3");
        assert_eq!(
            sniff_audio_bytes(&[0xFF, 0xFB, 0x90, 0x00]).unwrap(),
            "mpeg"
        );
        assert_eq!(
            sniff_audio_bytes(b"\x00\x00\x00\x20ftypM4A ").unwrap(),
            "mp4"
        );
        assert_eq!(sniff_audio_bytes(b"OggS\x00").unwrap(), "ogg");
        assert_eq!(sniff_audio_bytes(b"fLaC\x00").unwrap(), "flac");
        assert_eq!(
            sniff_audio_bytes(b"RIFF\x24\x00\x00\x00WAVEfmt ").unwrap(),
            "wav"
        );
        assert!(sniff_audio_bytes(b"<html>error</html>").is_err());
        assert!(sniff_audio_bytes(b"{\"status\":\"error\"}").is_err());
        assert!(sniff_audio_bytes(b"plain text").is_err());
        assert!(reject_content_type("audio/mpeg").is_ok());
        assert!(reject_content_type("application/octet-stream").is_ok());
        assert!(reject_content_type("text/html; charset=utf-8").is_err());
        assert!(reject_content_type("application/json").is_err());
    }
}
