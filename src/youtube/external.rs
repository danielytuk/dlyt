use super::download;
use super::fallback::{AudioSource, SourceContext};
use crate::youtube::{DownloadedAudio, canonical_video_url};
use anyhow::{Context, Result, anyhow};
use futures::future::BoxFuture;
use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::process::Command;

pub struct YtDlpSource;

fn is_truthy(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn is_falsey(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off"
    )
}

/// Locate the optional yt-dlp executable. Nothing is required for the default
/// build; this is only called when the user enables the add-on.
pub fn binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("DLYT_YTDLP_PATH") {
        let p = PathBuf::from(p.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(v) = std::env::var("DLYT_YTDLP") {
        let v = v.trim();
        if !is_falsey(v) && !is_truthy(v) {
            let p = PathBuf::from(v);
            if p.is_file() {
                return Some(p);
            }
            if !v.contains(std::path::MAIN_SEPARATOR) && !v.contains('/') && !v.contains('\\') {
                return Some(p);
            }
        }
    }
    let path = std::env::var_os("PATH")?;
    let pathext =
        std::env::var_os("PATHEXT").unwrap_or_else(|| OsString::from(".EXE;.CMD;.BAT;.COM"));
    let exts: Vec<String> = pathext
        .to_string_lossy()
        .split(';')
        .filter(|x| !x.is_empty())
        .map(|x| x.to_string())
        .collect();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join("yt-dlp");
        if candidate.is_file() {
            return Some(candidate);
        }
        for ext in &exts {
            let candidate = dir.join(format!("yt-dlp{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
            let candidate = dir.join(format!("yt-dlp{}", ext.to_ascii_lowercase()));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

async fn wait_for_cancel(cancel: Option<Arc<AtomicBool>>) {
    match cancel {
        Some(token) => loop {
            if token.load(Ordering::Relaxed) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        },
        None => std::future::pending::<()>().await,
    }
}

async fn run_with_cancel_timeout(
    mut cmd: Command,
    cancel: Option<Arc<AtomicBool>>,
    timeout: Duration,
) -> Result<std::process::Output> {
    let output = cmd.output();
    tokio::pin!(output);
    tokio::select! {
        res = &mut output => res.context("run yt-dlp"),
        _ = wait_for_cancel(cancel) => anyhow::bail!("download cancelled"),
        _ = tokio::time::sleep(timeout) => anyhow::bail!("yt-dlp timed out after {}s", timeout.as_secs()),
    }
}

fn find_downloaded_file(dir: &Path, prefix: &str) -> Result<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(prefix)
            && !name.ends_with(".part")
            && !name.ends_with(".ytdl")
            && !name.ends_with(".json")
        {
            let path = entry.path();
            if path.is_file() {
                found.push(path);
            }
        }
    }
    found.sort_by_key(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0));
    found
        .pop()
        .ok_or_else(|| anyhow!("yt-dlp reported success but no output file was found"))
}

impl AudioSource for YtDlpSource {
    fn name(&self) -> &'static str {
        "yt-dlp"
    }

    fn validated_output(&self) -> bool {
        true
    }

    fn available(&self, ctx: &SourceContext) -> bool {
        ctx.options.allow_ytdlp
    }

    fn fetch<'a>(&'a self, ctx: &'a SourceContext) -> BoxFuture<'a, Result<DownloadedAudio>> {
        Box::pin(async move {
            let binary = binary().ok_or_else(|| {
                anyhow!(
                    "yt-dlp enabled but executable not found (set DLYT_YTDLP_PATH or install yt-dlp)"
                )
            })?;
            std::fs::create_dir_all(&ctx.work_dir)?;
            let prefix = format!("ytdlp-{}", uuid::Uuid::new_v4());
            let template = ctx.work_dir.join(format!("{prefix}.%(ext)s"));
            let mut cmd = Command::new(&binary);
            cmd.arg("--no-playlist")
                .arg("--no-warnings")
                .arg("--no-progress")
                .arg("--no-simulate")
                .arg("--print-json")
                .arg("-f")
                .arg("bestaudio[ext=m4a]/bestaudio/best")
                .arg("--socket-timeout")
                .arg("20")
                .arg("--retries")
                .arg("2")
                .arg("-o")
                .arg(&template)
                .arg(canonical_video_url(&ctx.video_id));
            if let Some(cookies) = &ctx.options.cookies {
                cmd.arg("--cookies").arg(cookies);
            }
            if let Some(proxy) = ctx
                .options
                .proxy
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
            {
                cmd.arg("--proxy").arg(proxy);
            }
            cmd.stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let output = run_with_cancel_timeout(
                cmd,
                ctx.options.cancellation.clone(),
                Duration::from_secs(180),
            )
            .await?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let tail: String = stderr
                    .lines()
                    .rev()
                    .take(4)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join(" | ");
                anyhow::bail!("yt-dlp exited with {}: {}", output.status, tail);
            }
            let stdout = String::from_utf8_lossy(&output.stdout);
            let json = stdout.lines().rev().find_map(|line| {
                let t = line.trim();
                if t.starts_with('{') {
                    serde_json::from_str::<Value>(t).ok()
                } else {
                    None
                }
            });
            let path = find_downloaded_file(&ctx.work_dir, &prefix)?;
            let duration = json
                .as_ref()
                .and_then(|v| v.get("duration").and_then(Value::as_f64))
                .map(|x| x as f32);
            let actual = download::validate_audio(&path, duration).await?;
            let title = json
                .as_ref()
                .and_then(|v| v.get("title").and_then(Value::as_str))
                .unwrap_or("")
                .trim()
                .to_string();
            let channel = json
                .as_ref()
                .and_then(|v| {
                    v.get("channel")
                        .or_else(|| v.get("uploader"))
                        .and_then(Value::as_str)
                })
                .unwrap_or("")
                .trim()
                .to_string();
            let description = json
                .as_ref()
                .and_then(|v| v.get("description").and_then(Value::as_str))
                .unwrap_or("")
                .trim()
                .to_string();
            Ok(DownloadedAudio {
                path,
                title,
                channel,
                source_url: canonical_video_url(&ctx.video_id),
                source_id: ctx.video_id.clone(),
                duration_seconds: duration.or(Some(actual)),
                description,
                source: "yt-dlp".into(),
                substituted: false,
                attempts: Vec::new(),
            })
        })
    }
}
