use super::client::NativeClient;
use super::diagnose::{ErrorKind, classify_message};
use super::external::YtDlpSource;
use super::mirrors::{
    CatalogSource, EndpointSource, GenDownloadSource, InvidiousSource, PipedSource,
    SamplecutSource, TubeOfflineSource, YtDlSource,
};
use super::session;
use crate::youtube::{AttemptReport, DownloadOptions, DownloadedAudio};
use anyhow::{Result, anyhow};
use futures::future::BoxFuture;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct SourceContext {
    pub video_id: String,
    pub url: String,
    pub work_dir: PathBuf,
    pub options: DownloadOptions,
    pub deadline: Instant,
}

impl SourceContext {
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

fn effective_budget(options: &DownloadOptions) -> Duration {
    if options.total_budget.is_zero() {
        Duration::from_secs(90)
    } else {
        options.total_budget
    }
}

pub trait AudioSource: Send + Sync {
    fn name(&self) -> &'static str;
    fn available(&self, _ctx: &SourceContext) -> bool {
        true
    }
    /// True when `fetch` already runs the full audio validation gate before
    /// returning, so the shared gate below does not have to decode the file a
    /// second time.
    fn validated_output(&self) -> bool {
        false
    }
    fn fetch<'a>(&'a self, ctx: &'a SourceContext) -> BoxFuture<'a, Result<DownloadedAudio>>;
}

pub struct NativeSource;

impl AudioSource for NativeSource {
    fn name(&self) -> &'static str {
        "native-youtubei"
    }

    fn validated_output(&self) -> bool {
        true
    }

    fn fetch<'a>(&'a self, ctx: &'a SourceContext) -> BoxFuture<'a, Result<DownloadedAudio>> {
        Box::pin(async move {
            let cookie_header = match &ctx.options.cookies {
                Some(path) => Some(session::load_cookie_header(path)?),
                None => None,
            };
            let client = NativeClient::new(ctx.options.proxy.as_deref(), cookie_header)?;
            client
                .download_audio(&ctx.video_id, &ctx.work_dir, &ctx.options)
                .await
        })
    }
}

#[derive(Default)]
struct Health {
    failures: u32,
    cooldown_until: Option<Instant>,
    last_error: Option<String>,
}

static HEALTH: OnceLock<Mutex<HashMap<String, Health>>> = OnceLock::new();

fn health() -> &'static Mutex<HashMap<String, Health>> {
    HEALTH.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn in_cooldown(name: &str) -> bool {
    let guard = match health().lock() {
        Ok(g) => g,
        Err(_) => return false,
    };
    guard
        .get(name)
        .and_then(|h| h.cooldown_until)
        .map(|until| Instant::now() < until)
        .unwrap_or(false)
}

pub(crate) fn note_success(name: &str) {
    if let Ok(mut guard) = health().lock() {
        guard.remove(name);
    }
}

pub(crate) fn note_failure(name: &str, detail: &str) {
    if let Ok(mut guard) = health().lock() {
        let entry = guard.entry(name.to_string()).or_default();
        entry.failures = entry.failures.saturating_add(1);
        entry.last_error = Some(detail.to_string());
        if entry.failures >= 2 {
            let exponent = (entry.failures - 2).min(5);
            let secs = 30u64.saturating_mul(1u64 << exponent).min(600);
            entry.cooldown_until = Some(Instant::now() + Duration::from_secs(secs));
        }
    }
}

pub(crate) fn instance_key(url: &str) -> String {
    format!("instance:{}", url.trim().trim_end_matches('/'))
}

pub(crate) fn instance_in_cooldown(url: &str) -> bool {
    in_cooldown(&instance_key(url))
}

pub(crate) fn note_instance_success(url: &str) {
    note_success(&instance_key(url));
}

pub(crate) fn note_instance_failure(url: &str, detail: &str) {
    note_failure(&instance_key(url), detail);
}

fn build_sources(ctx: &SourceContext) -> Vec<Box<dyn AudioSource>> {
    // Native first, then optional external/configured endpoints. Public mirrors
    // follow in observed reliability order so dead or slow mirrors cannot delay
    // a working source; the substitute catalog stays last and strictly opt-in.
    let mut sources: Vec<Box<dyn AudioSource>> = vec![Box::new(NativeSource)];
    if ctx.options.allow_ytdlp {
        sources.push(Box::new(YtDlpSource));
    }
    if EndpointSource::configured() {
        sources.push(Box::new(EndpointSource));
    }
    sources.push(Box::new(YtDlSource));
    sources.push(Box::new(TubeOfflineSource));
    sources.push(Box::new(InvidiousSource));
    sources.push(Box::new(PipedSource));
    sources.push(Box::new(SamplecutSource));
    sources.push(Box::new(GenDownloadSource));
    if ctx.options.allow_catalog {
        sources.push(Box::new(CatalogSource));
    }
    sources.retain(|s| s.available(ctx));
    sources
}

pub async fn download_audio(
    url: &str,
    work_dir: &Path,
    options: &DownloadOptions,
) -> Result<DownloadedAudio> {
    // Best-effort, bounded once-per-process refresh of solver scripts, player
    // profiles and cached instance lists. Failure never blocks a download.
    super::components::refresh_if_stale().await;
    tokio::fs::create_dir_all(work_dir).await?;
    let video_id = super::extract_youtube_id(url);
    if video_id.is_empty() {
        anyhow::bail!("not a YouTube video URL: {url}");
    }
    let ctx = SourceContext {
        video_id,
        url: url.to_string(),
        work_dir: work_dir.to_path_buf(),
        options: options.clone(),
        deadline: Instant::now() + effective_budget(options),
    };
    let sources = build_sources(&ctx);
    run_sources(&sources, &ctx).await
}

async fn run_sources(
    sources: &[Box<dyn AudioSource>],
    ctx: &SourceContext,
) -> Result<DownloadedAudio> {
    let deadline = ctx.deadline;
    let mut attempts: Vec<AttemptReport> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    // Prefer sources that are not cooling down after repeated failures. If every
    // source is cooling down, try them all anyway rather than failing early.
    let mut ordered: Vec<&Box<dyn AudioSource>> =
        sources.iter().filter(|s| !in_cooldown(s.name())).collect();
    if ordered.is_empty() {
        ordered = sources.iter().collect();
    }

    for source in ordered {
        if ctx.options.is_cancelled() {
            anyhow::bail!("download cancelled");
        }
        let now = Instant::now();
        if now >= deadline {
            errors.push(format!(
                "{}: skipped (download budget exhausted)",
                source.name()
            ));
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        ctx.options.report(&format!("Trying {}…", source.name()));
        let started = Instant::now();
        let result = tokio::time::timeout(remaining, source.fetch(ctx)).await;
        let elapsed_ms = started.elapsed().as_millis() as u64;
        match result {
            Ok(Ok(mut audio)) => {
                if audio.source.is_empty() {
                    audio.source = source.name().to_string();
                }
                // One shared validation gate for every source: reject truncated,
                // corrupt or non-audio data before it can be tagged or handed to
                // the caller. Sources that already validated their output skip
                // the redundant full decode here.
                if !source.validated_output() || audio.duration_seconds.is_none() {
                    match super::download::validate_audio(&audio.path, audio.duration_seconds).await
                    {
                        Ok(actual) => {
                            if audio.duration_seconds.is_none() {
                                audio.duration_seconds = Some(actual);
                            }
                        }
                        Err(err) => {
                            let _ = std::fs::remove_file(&audio.path);
                            let full = format!("{err:#}");
                            let kind = classify_message(&full);
                            let detail =
                                format!("{:?}: {} (remedy: {})", kind, full, kind.remedy());
                            note_failure(source.name(), &detail);
                            errors.push(format!("{}: {detail}", source.name()));
                            attempts.push(AttemptReport {
                                source: source.name().to_string(),
                                ok: false,
                                elapsed_ms: started.elapsed().as_millis() as u64,
                                detail,
                            });
                            continue;
                        }
                    }
                }
                note_success(source.name());
                let detail = format!("ok in {elapsed_ms} ms");
                attempts.push(AttemptReport {
                    source: source.name().to_string(),
                    ok: true,
                    elapsed_ms,
                    detail,
                });
                audio.attempts = attempts;
                return Ok(audio);
            }
            Ok(Err(err)) => {
                let full = format!("{err:#}");
                let kind = classify_message(&full);
                let detail = format!("{:?}: {} (remedy: {})", kind, full, kind.remedy());
                note_failure(source.name(), &detail);
                errors.push(format!("{}: {detail}", source.name()));
                attempts.push(AttemptReport {
                    source: source.name().to_string(),
                    ok: false,
                    elapsed_ms,
                    detail,
                });
                if kind == ErrorKind::Cancelled || ctx.options.is_cancelled() {
                    anyhow::bail!("download cancelled");
                }
            }
            Err(_) => {
                let detail = format!(
                    "Timeout: attempt exceeded remaining download budget ({:.1}s)",
                    remaining.as_secs_f32()
                );
                note_failure(source.name(), &detail);
                errors.push(format!("{}: {detail}", source.name()));
                attempts.push(AttemptReport {
                    source: source.name().to_string(),
                    ok: false,
                    elapsed_ms,
                    detail,
                });
            }
        }
    }

    Err(anyhow!(
        "download failed; all sources exhausted\n{}",
        errors.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn working_public_mirrors_are_enabled_by_default() {
        let ctx = SourceContext {
            video_id: "YcVPnX-nML4".into(),
            url: "https://www.youtube.com/watch?v=YcVPnX-nML4".into(),
            work_dir: std::env::temp_dir(),
            options: DownloadOptions::default(),
            deadline: Instant::now() + Duration::from_secs(90),
        };
        let names: Vec<&str> = build_sources(&ctx)
            .iter()
            .map(|source| source.name())
            .collect();
        for expected in ["yt-dl", "tubeoffline", "invidious", "piped", "gendownload"] {
            assert!(names.contains(&expected), "missing {expected} in {names:?}");
        }
        assert!(
            names.iter().position(|name| *name == "yt-dl")
                < names.iter().position(|name| *name == "tubeoffline"),
            "yt-dl should run before TubeOffline: {names:?}"
        );
    }
}
