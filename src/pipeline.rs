use crate::matching::{sanitize_filename, unique_path_reserve};
use crate::model::*;
use crate::youtube;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub type ProgressFn = Arc<dyn Fn(ProgressEvent) + Send + Sync>;
pub type CancellationToken = Arc<AtomicBool>;
pub type ReviewFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<TrackMeta>>> + Send>>;
pub type ReviewHandler =
    Arc<dyn Fn(Vec<ScoredCandidate>, SourceHints) -> ReviewFuture + Send + Sync>;

pub struct ProcessOptions {
    pub output_dir: PathBuf,
    pub format: OutputFormat,
    pub id3_version: Id3Version,
    pub playlist_index: Option<u32>,
    pub playlist_total: Option<u32>,
    pub playlist_title: String,
    pub review: bool,
    pub review_handler: Option<ReviewHandler>,
    pub no_metadata: bool,
    pub skip_existing: bool,
    pub source_url: String,
    pub reserved_outputs: Option<Arc<Mutex<BTreeSet<PathBuf>>>>,
    pub duplicates: Option<crate::metadata::DuplicateRegistry>,
    pub cancellation: Option<CancellationToken>,
    pub progress: Option<ProgressFn>,
}

impl Default for ProcessOptions {
    fn default() -> Self {
        Self {
            output_dir: downloads_dir(),
            format: OutputFormat::Mp3,
            id3_version: Id3Version::V23,
            playlist_index: None,
            playlist_total: None,
            playlist_title: String::new(),
            review: false,
            review_handler: None,
            no_metadata: false,
            skip_existing: false,
            source_url: String::new(),
            reserved_outputs: None,
            duplicates: None,
            cancellation: None,
            progress: None,
        }
    }
}

impl Clone for ProcessOptions {
    fn clone(&self) -> Self {
        Self {
            output_dir: self.output_dir.clone(),
            format: self.format,
            id3_version: self.id3_version,
            playlist_index: self.playlist_index,
            playlist_total: self.playlist_total,
            playlist_title: self.playlist_title.clone(),
            review: self.review,
            review_handler: self.review_handler.clone(),
            no_metadata: self.no_metadata,
            skip_existing: self.skip_existing,
            source_url: self.source_url.clone(),
            reserved_outputs: self.reserved_outputs.clone(),
            duplicates: self.duplicates.clone(),
            cancellation: self.cancellation.clone(),
            progress: self.progress.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressEvent {
    pub track_index: u32,
    pub track_total: u32,
    pub stage_percent: u32,
    pub message: String,
    pub overall_percent: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessedTrack {
    pub output_path: PathBuf,
    pub meta: TrackMeta,
    pub source_url: String,
    pub playlist_index: Option<u32>,
    pub auto_filled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TrackResult {
    Completed(ProcessedTrack),
    Skipped {
        reason: String,
        output_path: Option<PathBuf>,
    },
    Failed {
        error: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SingleTrackReport {
    pub result: TrackResult,
    pub diagnostics: Vec<String>,
    pub candidates: Vec<ScoredCandidate>,
}

pub async fn process_single_video(url: &str, options: ProcessOptions) -> Result<ProcessedTrack> {
    let report = process_single_video_report(url, options).await?;
    match report.result {
        TrackResult::Completed(t) => Ok(t),
        TrackResult::Skipped { reason, .. } => anyhow::bail!("skipped: {reason}"),
        TrackResult::Failed { error } => anyhow::bail!("{error}"),
    }
}

pub async fn process_single_video_report(
    url: &str,
    options: ProcessOptions,
) -> Result<SingleTrackReport> {
    let mut diagnostics = Vec::new();
    let mut candidates = Vec::new();
    check_cancelled(&options)?;
    std::fs::create_dir_all(&options.output_dir)?;
    let work = temp_work_dir();
    let _cleanup = TempDir(work.clone());
    std::fs::create_dir_all(&work)?;

    let source_url = if options.source_url.is_empty() {
        url.to_string()
    } else {
        options.source_url.clone()
    };
    emit(&options, 8, "Fetching title + audio…");
    let downloaded = youtube::download_audio(url, &work.join("dl"))
        .await
        .context("download audio")?;
    check_cancelled(&options)?;

    let raw_title = downloaded.title.clone();
    let channel = downloaded.channel.clone();
    let source_id = downloaded.source_id.clone();
    let duration_seconds = downloaded.duration_seconds;
    let source_for_meta = if source_url.is_empty() {
        downloaded.source_url.clone()
    } else {
        source_url.clone()
    };
    emit(&options, 25, "Decoding + resampling audio…");
    let decoded = crate::audio::decode_to_44k_stereo_detailed(&downloaded.path)
        .context("decode downloaded audio")?;
    check_cancelled(&options)?;

    let hints = crate::metadata::hints_from_title(
        &raw_title,
        &channel,
        &source_for_meta,
        &source_id,
        duration_seconds.or(Some(decoded.duration_seconds())),
        &options.playlist_title,
        options.playlist_index,
        options.playlist_total,
    );
    let mut meta = TrackMeta::new(Provider::YouTubeTitle);
    meta.title = hints.parsed_title.clone().if_empty_owned(raw_title.clone());
    meta.artist = hints.parsed_artist.clone().if_empty_owned(channel.clone());
    meta.album_artist = meta.artist.clone();
    meta.source_url = source_for_meta.clone();
    meta.source = Provider::YouTubeTitle.name().into();
    if !source_id.is_empty() {
        meta.provider_ids.insert("youtube".into(), source_id);
    }
    if let Some(index) = options.playlist_index.filter(|x| *x > 0) {
        meta.extra_fields
            .insert("playlist_index".into(), index.to_string());
    }
    if let Some(total) = options.playlist_total.filter(|x| *x > 0) {
        meta.extra_fields
            .insert("playlist_total".into(), total.to_string());
    }

    let mut auto_filled = false;
    if !options.no_metadata {
        emit(&options, 45, "Metadata: Shazam + tiered providers…");
        let engine = crate::metadata::MetadataEngine::new(providers_client()?);
        let result = engine
            .identify_with_review(
                hints.clone(),
                &decoded.samples,
                options.review,
                options.duplicates.as_ref(),
            )
            .await;
        diagnostics.extend(result.diagnostics.clone());
        candidates = result.candidates.clone();
        auto_filled = result.auto_filled;
        let current = result.chosen.clone();
        if let Some(chosen) = current.clone() {
            meta = chosen;
        }
        if options.review {
            let reviewed = if let Some(handler) = &options.review_handler {
                handler(candidates.clone(), hints.clone()).await?
            } else {
                crate::review::interactive_review_async(candidates.clone(), &hints, current).await?
            };
            match reviewed {
                Some(user_confirmed) => {
                    meta = user_confirmed;
                    auto_filled = true;
                }
                None => {
                    diagnostics.push("review skipped track".into());
                    return Ok(SingleTrackReport {
                        result: TrackResult::Skipped {
                            reason: "review skipped".into(),
                            output_path: None,
                        },
                        diagnostics,
                        candidates,
                    });
                }
            }
        }
    }

    meta.source_url = source_for_meta.clone();
    meta.extra_fields
        .insert("source".into(), source_for_meta.clone());
    meta.extra_fields
        .insert("comment_source".into(), source_for_meta.clone());
    meta.extra_fields
        .entry("source_type".into())
        .or_insert_with(|| "YouTube".into());
    if let Some(extra) = meta.extra_fields.get("comment").cloned() {
        let _ = extra;
    }
    if meta.album_artist.trim().is_empty() {
        meta.album_artist = meta.artist.clone();
    }
    meta.album = crate::matching::clean_album_name(&meta.album);

    // Preserve real album/disc/track numbering when known; playlist ordering is only a fallback.
    if let Some(index) = options.playlist_index.filter(|x| *x > 0) {
        if meta.track_number.trim().is_empty() {
            meta.track_number = index.to_string();
        }
        if meta.track_total.trim().is_empty() {
            if let Some(total) = options.playlist_total.filter(|x| *x > 0) {
                meta.track_total = total.to_string();
            }
        }
        meta.extra_fields
            .insert("playlist_order".into(), index.to_string());
    }

    // Save a sidecar provenance record next to temporary rendering, not inside the audio unless supported.
    let stem = meta.output_stem(options.playlist_index, options.playlist_total);
    let safe = sanitize_filename(&stem);
    let extension = options.format.extension();
    let output_dir = options.output_dir.clone();
    std::fs::create_dir_all(&output_dir)?;
    let desired = output_dir.join(format!("{safe}.{extension}"));
    if options.skip_existing && desired.exists() {
        diagnostics.push("skip-existing: output exists".into());
        return Ok(SingleTrackReport {
            result: TrackResult::Skipped {
                reason: "output exists".into(),
                output_path: Some(desired.clone()),
            },
            diagnostics,
            candidates,
        });
    }

    let reserved = options
        .reserved_outputs
        .clone()
        .unwrap_or_else(|| Arc::new(Mutex::new(BTreeSet::new())));
    let output_path = {
        let r = reserved.lock().unwrap();
        unique_path_reserve(&output_dir, &safe, extension, Some(&*r))?
    };
    if let Ok(mut r) = reserved.lock() {
        r.insert(output_path.clone());
    }

    emit(
        &options,
        75,
        match options.format {
            OutputFormat::Mp3 => "Encoding + tagging MP3…",
            OutputFormat::Flac => "Encoding + tagging FLAC…",
        },
    );
    let tmp = output_dir.join(format!(
        ".dlyt-render-{}.{}",
        uuid::Uuid::new_v4(),
        extension
    ));
    let render_result = (|| -> Result<()> {
        crate::audio::encode_audio(&decoded.samples, &tmp, options.format)?;
        crate::tagging::write_tags(&tmp, &meta, options.format, options.id3_version)?;
        if output_path.exists() {
            anyhow::bail!(
                "output appeared before atomic rename: {}",
                output_path.display()
            );
        }
        std::fs::rename(&tmp, &output_path)?;
        Ok(())
    })();
    if let Err(err) = render_result {
        let _ = std::fs::remove_file(&tmp);
        if let Ok(mut r) = reserved.lock() {
            r.remove(&output_path);
        }
        return Err(err);
    }

    emit(&options, 100, "Done.");
    Ok(SingleTrackReport {
        result: TrackResult::Completed(ProcessedTrack {
            output_path,
            meta,
            source_url: source_for_meta,
            playlist_index: options.playlist_index,
            auto_filled,
        }),
        diagnostics,
        candidates,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PlaylistCheckpoint {
    pub source_url: String,
    pub playlist_title: String,
    pub total: usize,
    pub tracks: BTreeMap<String, CheckpointTrack>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointTrack {
    pub status: CheckpointStatus,
    pub output_path: Option<PathBuf>,
    pub error: Option<String>,
    pub attempts: u32,
    pub source_url: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum CheckpointStatus {
    Pending,
    Completed,
    Failed,
    Skipped,
}

#[derive(Clone)]
pub struct PlaylistOptions {
    pub base: ProcessOptions,
    pub jobs: usize,
    pub resume: bool,
    pub retry_failed: bool,
    pub checkpoint_path: Option<PathBuf>,
}

pub async fn run_playlist(url: &str, mut options: PlaylistOptions) -> Result<PlaylistRunReport> {
    let jobs = options.jobs.clamp(1, MAX_PLAYLIST_JOBS);
    let cancellation = options
        .base
        .cancellation
        .clone()
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
    options.base.cancellation = Some(cancellation.clone());
    emit_base(&options.base, 0, 0, 0, "Reading playlist…");
    let playlist = youtube::list_playlist(url).await?;
    if playlist.entries.is_empty() {
        anyhow::bail!("playlist detected, but no entries could be extracted");
    }
    let total = playlist.entries.len();
    let output_root = options.base.output_dir.clone();
    let playlist_folder = if output_root == downloads_dir() {
        output_root
    } else {
        output_root
    };
    let playlist_name = sanitize_filename(if playlist.title.trim().is_empty() {
        "Playlist"
    } else {
        &playlist.title
    });
    let out_dir = playlist_folder.join(playlist_name);
    std::fs::create_dir_all(&out_dir)?;
    options.base.output_dir = out_dir.clone();
    options.base.playlist_title = playlist.title.clone();
    options.base.playlist_total = Some(total as u32);
    let checkpoint_path = options
        .checkpoint_path
        .clone()
        .unwrap_or_else(|| out_dir.join(".dlyt-checkpoint.json"));
    let mut checkpoint = if options.resume || options.retry_failed {
        load_checkpoint(&checkpoint_path).unwrap_or_default()
    } else {
        PlaylistCheckpoint::default()
    };
    checkpoint.source_url = url.into();
    checkpoint.playlist_title = playlist.title.clone();
    checkpoint.total = total;

    let reserved = Arc::new(Mutex::new(BTreeSet::new()));
    options.base.reserved_outputs = Some(reserved);
    let duplicates = crate::metadata::DuplicateRegistry::new();
    options.base.duplicates = Some(duplicates);
    let shared_checkpoint = Arc::new(tokio::sync::Mutex::new(checkpoint));
    let checkpoint_for_tasks = shared_checkpoint.clone();
    let checkpoint_file = checkpoint_path.clone();
    let cancellation_for_tasks = cancellation.clone();

    let jobs_input = playlist.entries.clone();
    let base = options.base.clone();
    let retry_failed = options.retry_failed;
    let resume = options.resume;
    let results = futures::stream::iter(jobs_input.into_iter().enumerate()).map(|(idx, entry)| {
        let mut opts = base.clone();
        let shared_checkpoint = checkpoint_for_tasks.clone();
        let checkpoint_file = checkpoint_file.clone();
        let cancellation = cancellation_for_tasks.clone();
        let playlist_url = entry.url.clone();
        let source_url = entry.url.clone();
        async move {
            let key = idx.to_string();
            let index = idx as u32 + 1;
            if cancellation.load(Ordering::Relaxed) {
                return (
                    idx,
                    TrackResult::Failed {
                        error: "cancelled".into(),
                    },
                );
            }
            {
                let cp = shared_checkpoint.lock().await;
                if let Some(existing) = cp.tracks.get(&key) {
                    let completed_ok = existing.status == CheckpointStatus::Completed
                        && existing
                            .output_path
                            .as_ref()
                            .map(|p| p.exists())
                            .unwrap_or(false);
                    let skipped_ok = existing.status == CheckpointStatus::Skipped;
                    if resume && (completed_ok || skipped_ok) {
                        return (
                            idx,
                            if completed_ok {
                                TrackResult::Completed(ProcessedTrack {
                                    output_path: existing.output_path.clone().unwrap(),
                                    meta: TrackMeta::default(),
                                    source_url,
                                    playlist_index: Some(index),
                                    auto_filled: true,
                                })
                            } else {
                                TrackResult::Skipped {
                                    reason: "checkpoint skipped".into(),
                                    output_path: existing.output_path.clone(),
                                }
                            },
                        );
                    }
                    if retry_failed
                        && existing.status != CheckpointStatus::Failed
                        && existing.status != CheckpointStatus::Pending
                    {
                        return (
                            idx,
                            TrackResult::Skipped {
                                reason: "not retrying completed/skipped checkpoint entry".into(),
                                output_path: existing.output_path.clone(),
                            },
                        );
                    }
                }
            }
            opts.playlist_index = Some(index);
            opts.source_url = playlist_url.clone();
            let attempts = {
                let mut cp = shared_checkpoint.lock().await;
                let e = cp.tracks.entry(key.clone()).or_insert(CheckpointTrack {
                    status: CheckpointStatus::Pending,
                    output_path: None,
                    error: None,
                    attempts: 0,
                    source_url: source_url.clone(),
                });
                e.attempts += 1;
                e.attempts
            };
            let result = match process_single_video_report(&playlist_url, opts).await {
                Ok(report) => match report.result {
                    TrackResult::Completed(t) => TrackResult::Completed(t),
                    TrackResult::Skipped {
                        reason,
                        output_path,
                    } => TrackResult::Skipped {
                        reason,
                        output_path,
                    },
                    TrackResult::Failed { error } => TrackResult::Failed { error },
                },
                Err(err) => TrackResult::Failed {
                    error: err.to_string(),
                },
            };
            let status = match &result {
                TrackResult::Completed(_) => CheckpointStatus::Completed,
                TrackResult::Skipped { .. } => CheckpointStatus::Skipped,
                TrackResult::Failed { .. } => CheckpointStatus::Failed,
            };
            let output_path = match &result {
                TrackResult::Completed(t) => Some(t.output_path.clone()),
                TrackResult::Skipped { output_path, .. } => output_path.clone(),
                _ => None,
            };
            let error = match &result {
                TrackResult::Failed { error } => Some(error.clone()),
                _ => None,
            };
            {
                let mut cp = shared_checkpoint.lock().await;
                let e = cp.tracks.entry(key).or_insert(CheckpointTrack {
                    status: CheckpointStatus::Pending,
                    output_path: None,
                    error: None,
                    attempts,
                    source_url: source_url.clone(),
                });
                e.status = status;
                e.output_path = output_path;
                e.error = error;
                let snapshot = cp.clone();
                drop(cp);
                let _ = save_checkpoint(&checkpoint_file, &snapshot);
            }
            (idx, result)
        }
    });
    use futures::StreamExt;
    // Bounded parallelism; results are restored to stable playlist order.
    let mut collected = results.buffer_unordered(jobs).collect::<Vec<_>>().await;
    collected.sort_by_key(|x| x.0);
    let checkpoint_snapshot = shared_checkpoint.lock().await.clone();
    let _ = save_checkpoint(&checkpoint_path, &checkpoint_snapshot);

    let mut outputs = Vec::new();
    let mut completed = 0;
    let mut skipped = 0;
    let mut failed = 0;
    let mut errors = Vec::new();
    for (idx, result) in collected {
        match result {
            TrackResult::Completed(t) => {
                completed += 1;
                outputs.push(t.output_path);
            }
            TrackResult::Skipped { output_path, .. } => {
                skipped += 1;
                if let Some(p) = output_path {
                    outputs.push(p);
                }
            }
            TrackResult::Failed { error } => {
                failed += 1;
                errors.push(format!("track {}: {error}", idx + 1));
            }
        }
    }
    Ok(PlaylistRunReport {
        playlist_title: playlist.title,
        output_dir: out_dir,
        outputs,
        completed,
        skipped,
        failed,
        errors,
        checkpoint_path,
        cancelled: cancellation.load(Ordering::Relaxed),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaylistRunReport {
    pub playlist_title: String,
    pub output_dir: PathBuf,
    pub outputs: Vec<PathBuf>,
    pub completed: usize,
    pub skipped: usize,
    pub failed: usize,
    pub errors: Vec<String>,
    pub checkpoint_path: PathBuf,
    pub cancelled: bool,
}

pub fn load_checkpoint(path: &Path) -> Result<PlaylistCheckpoint> {
    Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
}
pub fn save_checkpoint(path: &Path, checkpoint: &PlaylistCheckpoint) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(checkpoint)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

fn providers_client() -> Result<reqwest::Client> {
    crate::providers::http_client()
}
fn check_cancelled(options: &ProcessOptions) -> Result<()> {
    if options
        .cancellation
        .as_ref()
        .map(|c| c.load(Ordering::Relaxed))
        .unwrap_or(false)
    {
        anyhow::bail!("cancelled");
    }
    Ok(())
}
fn emit(options: &ProcessOptions, stage_percent: u32, message: &str) {
    let index = options.playlist_index.unwrap_or(1);
    let total = options.playlist_total.unwrap_or(1);
    emit_base(options, index, total, stage_percent, message);
}
fn emit_base(options: &ProcessOptions, index: u32, total: u32, stage_percent: u32, message: &str) {
    if let Some(cb) = &options.progress {
        let overall = if total == 0 {
            stage_percent
        } else {
            (((index.saturating_sub(1)) as f32 + stage_percent as f32 / 100.0) / total as f32
                * 100.0)
                .clamp(0.0, 100.0) as u32
        };
        cb(ProgressEvent {
            track_index: index,
            track_total: total,
            stage_percent,
            message: message.into(),
            overall_percent: overall,
        });
    }
}

pub fn downloads_dir() -> PathBuf {
    if let Ok(x) = std::env::var("DLYT_DOWNLOADS") {
        return PathBuf::from(x);
    }
    if let Ok(x) = std::env::var("USERPROFILE") {
        return PathBuf::from(x).join("Downloads");
    }
    if let Ok(x) = std::env::var("HOME") {
        return PathBuf::from(x).join("Downloads");
    }
    PathBuf::from("Downloads")
}

fn temp_work_dir() -> PathBuf {
    temp_work_dir_public()
}
pub fn temp_work_dir_public() -> PathBuf {
    std::env::temp_dir().join(format!("dlyt-run-{}", uuid::Uuid::new_v4()))
}
struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

trait IfEmptyOwned {
    fn if_empty_owned(self, other: String) -> String;
}
impl IfEmptyOwned for String {
    fn if_empty_owned(self, other: String) -> String {
        if self.is_empty() { other } else { self }
    }
}
