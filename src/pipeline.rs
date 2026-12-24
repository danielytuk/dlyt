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
    pub cookies: Option<PathBuf>,
    pub proxy: Option<String>,
    pub allow_ytdlp: bool,
    pub allow_catalog: bool,
    pub download_budget_secs: u64,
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
            cookies: None,
            proxy: None,
            allow_ytdlp: false,
            allow_catalog: false,
            download_budget_secs: 90,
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
            cookies: self.cookies.clone(),
            proxy: self.proxy.clone(),
            allow_ytdlp: self.allow_ytdlp,
            allow_catalog: self.allow_catalog,
            download_budget_secs: self.download_budget_secs,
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
    Completed(Box<ProcessedTrack>),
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
        TrackResult::Completed(t) => Ok(*t),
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
    tokio::fs::create_dir_all(&options.output_dir).await?;
    let work = temp_work_dir();
    let _cleanup = TempDir(work.clone());
    tokio::fs::create_dir_all(&work).await?;

    let source_url = if options.source_url.is_empty() {
        url.to_string()
    } else {
        options.source_url.clone()
    };
    emit(&options, 8, "Fetching title + audio…");
    let mut download_options = youtube::DownloadOptions::from_env();
    if options.cookies.is_some() {
        download_options.cookies = options.cookies.clone();
    }
    if options.proxy.is_some() {
        download_options.proxy = options.proxy.clone();
    }
    if options.allow_ytdlp {
        download_options.allow_ytdlp = true;
    }
    if options.allow_catalog {
        download_options.allow_catalog = true;
    }
    if options.download_budget_secs > 0 {
        download_options.total_budget =
            std::time::Duration::from_secs(options.download_budget_secs);
    }
    download_options.cancellation = options.cancellation.clone();
    download_options.progress = options.progress.clone().map(|cb| {
        let index = options.playlist_index.unwrap_or(1);
        let total = options.playlist_total.unwrap_or(1);
        Arc::new(move |message: String| {
            let stage = 12u32;
            let overall = if total == 0 {
                stage
            } else {
                (((index.saturating_sub(1)) as f32 + stage as f32 / 100.0) / total as f32 * 100.0)
                    .clamp(0.0, 100.0) as u32
            };
            cb(ProgressEvent {
                track_index: index,
                track_total: total,
                stage_percent: stage,
                message,
                overall_percent: overall,
            });
        }) as youtube::ProgressCallback
    });
    let downloaded = youtube::download_audio_with_options(url, &work.join("dl"), &download_options)
        .await
        .context("download audio")?;
    for attempt in &downloaded.attempts {
        diagnostics.push(format!(
            "download attempt {}: ok={} {}ms {}",
            attempt.source, attempt.ok, attempt.elapsed_ms, attempt.detail
        ));
    }
    if !downloaded.source.is_empty() {
        diagnostics.push(format!("audio source: {}", downloaded.source));
    }
    if downloaded.substituted {
        diagnostics.push(
            "audio source: catalog substitute recording (not the original YouTube audio)".into(),
        );
    }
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
    emit(&options, 25, "Decoding audio (native quality)…");
    let decode_path = downloaded.path.clone();
    let native =
        tokio::task::spawn_blocking(move || crate::audio::decode_native_audio(&decode_path))
            .await
            .context("audio decode worker")?
            .context("decode downloaded audio")?;
    check_cancelled(&options)?;

    let hints = crate::metadata::hints_from_title(
        &raw_title,
        &channel,
        &source_for_meta,
        &source_id,
        duration_seconds.or(Some(native.duration_seconds())),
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
    let mut user_reviewed = false;
    if !options.no_metadata {
        emit(&options, 45, "Metadata: Shazam + tiered providers…");
        let engine = crate::metadata::MetadataEngine::new(providers_client()?);
        // The 44.1 kHz stereo conversion exists only for fingerprinting;
        // final encoding below uses the untouched native samples.
        let result = {
            let samples_44k = native
                .to_44k_stereo_cow()
                .context("convert audio for recognition")?;
            engine
                .identify_with_review(
                    hints.clone(),
                    &samples_44k,
                    options.review,
                    options.duplicates.as_ref(),
                )
                .await
        };
        diagnostics.extend(result.diagnostics.clone());
        candidates = result.candidates.clone();
        auto_filled = result.auto_filled;
        let current = result.chosen.clone();
        if let Some(chosen) = current.clone() {
            meta = chosen;
        }
        let needs_confirmation = !auto_filled
            || current
                .as_ref()
                .map(|c| c.confidence < CONFIDENCE_THRESHOLD)
                .unwrap_or(true);
        let should_review =
            options.review || (options.review_handler.is_some() && needs_confirmation);
        if should_review {
            let reviewed = if let Some(handler) = &options.review_handler {
                handler(candidates.clone(), hints.clone()).await?
            } else {
                crate::review::interactive_review_async(candidates.clone(), &hints, current).await?
            };
            match reviewed {
                Some(user_confirmed) => {
                    meta = user_confirmed;
                    auto_filled = true;
                    user_reviewed = true;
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
    if !downloaded.source.is_empty() {
        meta.extra_fields
            .insert("audio_source".into(), downloaded.source.clone());
    }
    if downloaded.substituted {
        meta.extra_fields
            .insert("audio_substitute".into(), "catalog".into());
    }
    if let Some(extra) = meta.extra_fields.get("comment").cloned() {
        let _ = extra;
    }
    if meta.album_artist.trim().is_empty() {
        meta.album_artist = meta.artist.clone();
    }
    meta.album = crate::matching::clean_album_name(&meta.album);

    // Never silently save a remix/live/etc. as the original recording: when
    // the source title declares an identity version the chosen candidate
    // lacks (and nobody reviewed the match), preserve the source version
    // suffix and remixer credit on the output instead of dropping them.
    if !user_reviewed {
        let source_title = if hints.parsed_title.is_empty() {
            hints.raw_title.as_str()
        } else {
            hints.parsed_title.as_str()
        };
        if crate::matching::has_blocking_version_conflict(source_title, &meta.title)
            && let Some(suffix) = crate::matching::source_version_suffix(source_title)
                .or_else(|| crate::matching::source_version_suffix(&hints.raw_title))
        {
            let suffix_words = suffix.trim_matches(|c| c == '(' || c == ')').to_lowercase();
            if !meta.title.to_lowercase().contains(&suffix_words) {
                diagnostics.push(format!(
                    "source declares a version the matched candidate lacks; preserved suffix {suffix}"
                ));
                meta.title = format!("{} {}", meta.title.trim(), suffix);
            }
        }
        if meta.remixer.trim().is_empty()
            && let Some(remixer) = crate::matching::extract_remixer(source_title)
                .or_else(|| crate::matching::extract_remixer(&hints.raw_title))
        {
            meta.remixer = remixer;
        }
    }

    // Preserve real album/disc/track numbering when known; playlist ordering is only a fallback.
    // Derived version candidates deliberately cleared track/disc numbers;
    // don't refill them from playlist position.
    if let Some(index) = options.playlist_index.filter(|x| *x > 0) {
        if meta.track_number.trim().is_empty()
            && !meta.provenance.contains_key("derived_from_original")
        {
            meta.track_number = index.to_string();
        }
        if meta.track_total.trim().is_empty()
            && !meta.provenance.contains_key("derived_from_original")
            && let Some(total) = options.playlist_total.filter(|x| *x > 0)
        {
            meta.track_total = total.to_string();
        }
        meta.extra_fields
            .insert("playlist_order".into(), index.to_string());
    }

    // Save a sidecar provenance record next to temporary rendering, not inside the audio unless supported.
    let stem = meta.output_stem(options.playlist_index, options.playlist_total);
    let safe = sanitize_filename(&stem);
    let extension = options.format.extension();
    let output_dir = options.output_dir.clone();
    tokio::fs::create_dir_all(&output_dir).await?;
    let desired = output_dir.join(format!("{safe}.{extension}"));
    if options.skip_existing && tokio::fs::try_exists(&desired).await.unwrap_or(false) {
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
    let output_path = reserve_output_path(
        output_dir.clone(),
        safe.clone(),
        extension,
        reserved.clone(),
    )
    .await?;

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
    let format = options.format;
    let id3_version = options.id3_version;
    let render_tmp = tmp.clone();
    let render_out = output_path.clone();
    let source_for_render = downloaded.path.clone();
    let joined = tokio::task::spawn_blocking(move || {
        let result: Result<TrackMeta> = (|| {
            crate::audio::encode_audio_from_source(
                &source_for_render,
                &native.samples,
                native.channels,
                native.sample_rate,
                native.bits_per_sample,
                &render_tmp,
                format,
            )?;
            crate::tagging::write_tags(&render_tmp, &meta, format, id3_version)?;
            if render_out.exists() {
                anyhow::bail!(
                    "output appeared before atomic rename: {}",
                    render_out.display()
                );
            }
            std::fs::rename(&render_tmp, &render_out)?;
            Ok(meta)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&render_tmp);
        }
        result
    })
    .await;
    let meta = match joined {
        Ok(Ok(meta)) => meta,
        Ok(Err(err)) => {
            if let Ok(mut r) = reserved.lock() {
                r.remove(&output_path);
            }
            return Err(err);
        }
        Err(err) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            if let Ok(mut r) = reserved.lock() {
                r.remove(&output_path);
            }
            return Err(anyhow::Error::new(err).context("render worker"));
        }
    };

    emit(&options, 100, "Done.");
    Ok(SingleTrackReport {
        result: TrackResult::Completed(Box::new(ProcessedTrack {
            output_path,
            meta,
            source_url: source_for_meta,
            playlist_index: options.playlist_index,
            auto_filled,
        })),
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
    /// When provided, skip playlist discovery and use this selection (used by GUI track selection).
    pub selected_playlist: Option<crate::youtube::Playlist>,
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
    let playlist = if let Some(selected) = options.selected_playlist.take() {
        selected
    } else {
        youtube::list_playlist(url).await?
    };
    if playlist.entries.is_empty() {
        anyhow::bail!("no playlist tracks selected");
    }
    let total = playlist.entries.len();
    let out_dir = playlist_output_dir(&options.base.output_dir, &playlist.title);
    tokio::fs::create_dir_all(&out_dir).await?;
    options.base.output_dir = out_dir.clone();
    options.base.playlist_title = playlist.title.clone();
    options.base.playlist_total = Some(total as u32);
    let checkpoint_path = options
        .checkpoint_path
        .clone()
        .unwrap_or_else(|| out_dir.join(".dlyt-checkpoint.json"));
    let mut checkpoint = if options.resume || options.retry_failed {
        let path = checkpoint_path.clone();
        tokio::task::spawn_blocking(move || load_checkpoint(&path).unwrap_or_default())
            .await
            .unwrap_or_default()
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
    let cancellation_for_tasks = cancellation.clone();
    let (checkpoint_tx, mut checkpoint_rx) =
        tokio::sync::mpsc::unbounded_channel::<PlaylistCheckpoint>();
    let checkpoint_writer = {
        let path = checkpoint_path.clone();
        tokio::spawn(async move {
            while let Some(mut snapshot) = checkpoint_rx.recv().await {
                while let Ok(newer) = checkpoint_rx.try_recv() {
                    snapshot = newer;
                }
                let path = path.clone();
                let _ =
                    tokio::task::spawn_blocking(move || save_checkpoint(&path, &snapshot)).await;
            }
        })
    };

    let jobs_input = playlist.entries.clone();
    let base = options.base.clone();
    let retry_failed = options.retry_failed;
    let resume = options.resume;
    let results = futures::stream::iter(jobs_input.into_iter().enumerate()).map(|(idx, entry)| {
        let mut opts = base.clone();
        let shared_checkpoint = checkpoint_for_tasks.clone();
        let checkpoint_tx = checkpoint_tx.clone();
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
            let existing_track = {
                let cp = shared_checkpoint.lock().await;
                cp.tracks.get(&key).cloned()
            };
            if let Some(existing) = existing_track {
                let completed_ok = existing.status == CheckpointStatus::Completed
                    && match existing.output_path.as_ref() {
                        Some(p) => tokio::fs::try_exists(p).await.unwrap_or(false),
                        None => false,
                    };
                let skipped_ok = existing.status == CheckpointStatus::Skipped;
                if resume && (completed_ok || skipped_ok) {
                    return (
                        idx,
                        if completed_ok {
                            TrackResult::Completed(Box::new(ProcessedTrack {
                                output_path: existing.output_path.clone().unwrap(),
                                meta: TrackMeta::default(),
                                source_url,
                                playlist_index: Some(index),
                                auto_filled: true,
                            }))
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
                // Send while holding the checkpoint lock so snapshots reach the writer
                // in the same order in which they were produced.
                let _ = checkpoint_tx.send(cp.clone());
            }
            (idx, result)
        }
    });
    use futures::StreamExt;
    // Bounded parallelism; results are restored to stable playlist order.
    let mut collected = results.buffer_unordered(jobs).collect::<Vec<_>>().await;
    collected.sort_by_key(|x| x.0);
    {
        let cp = shared_checkpoint.lock().await;
        let _ = checkpoint_tx.send(cp.clone());
    }
    drop(checkpoint_tx);
    let _ = checkpoint_writer.await;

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
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let tmp = PathBuf::from(tmp_os);
    std::fs::write(&tmp, serde_json::to_vec_pretty(checkpoint)?)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            Err(err.into())
        }
    }
}

async fn reserve_output_path(
    output_dir: PathBuf,
    safe: String,
    extension: &'static str,
    reserved: Arc<Mutex<BTreeSet<PathBuf>>>,
) -> Result<PathBuf> {
    loop {
        let existing = reserved
            .lock()
            .map_err(|_| anyhow::anyhow!("output reservation lock poisoned"))?
            .clone();
        let dir = output_dir.clone();
        let base = safe.clone();
        let candidate = tokio::task::spawn_blocking(move || {
            unique_path_reserve(&dir, &base, extension, Some(&existing))
        })
        .await
        .context("output path worker")??;
        let mut guard = reserved
            .lock()
            .map_err(|_| anyhow::anyhow!("output reservation lock poisoned"))?;
        if guard.insert(candidate.clone()) {
            return Ok(candidate);
        }
    }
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

pub const DEFAULT_DOWNLOAD_SUBDIR: &str = "- YT Downloads -";

fn default_downloads_for_home(home: &Path) -> PathBuf {
    home.join("Downloads").join(DEFAULT_DOWNLOAD_SUBDIR)
}

pub fn downloads_dir() -> PathBuf {
    if let Ok(x) = std::env::var("DLYT_DOWNLOADS") {
        let trimmed = x.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(x) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        let trimmed = x.trim();
        if !trimmed.is_empty() {
            return default_downloads_for_home(Path::new(trimmed));
        }
    }
    PathBuf::from("Downloads").join(DEFAULT_DOWNLOAD_SUBDIR)
}

pub(crate) fn playlist_output_dir(base: &Path, playlist_title: &str) -> PathBuf {
    let playlist_name = sanitize_filename(if playlist_title.trim().is_empty() {
        "Playlist"
    } else {
        playlist_title
    });
    base.join(playlist_name)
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
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let path = self.0.clone();
            handle.spawn_blocking(move || {
                let _ = std::fs::remove_dir_all(path);
            });
        } else {
            let _ = std::fs::remove_dir_all(&self.0);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_roundtrip_is_atomic_and_leaves_no_temp_files() {
        let root = std::env::temp_dir().join(format!("dlyt-cp-{}", uuid::Uuid::new_v4()));
        let path = root.join(".dlyt-checkpoint.json");
        let mut cp = PlaylistCheckpoint {
            source_url: "https://www.youtube.com/playlist?list=PLtest".into(),
            playlist_title: "Test".into(),
            total: 2,
            ..Default::default()
        };
        cp.tracks.insert(
            "0".into(),
            CheckpointTrack {
                status: CheckpointStatus::Completed,
                output_path: Some(root.join("01 A - T.mp3")),
                error: None,
                attempts: 1,
                source_url: "https://www.youtube.com/watch?v=aaaa".into(),
            },
        );
        cp.tracks.insert(
            "1".into(),
            CheckpointTrack {
                status: CheckpointStatus::Failed,
                output_path: None,
                error: Some("network".into()),
                attempts: 2,
                source_url: "https://www.youtube.com/watch?v=bbbb".into(),
            },
        );
        save_checkpoint(&path, &cp).unwrap();
        let loaded = load_checkpoint(&path).unwrap();
        assert_eq!(loaded.tracks.len(), 2);
        assert_eq!(loaded.tracks["0"].status, CheckpointStatus::Completed);
        assert_eq!(loaded.tracks["1"].attempts, 2);
        assert_eq!(loaded.tracks["1"].error.as_deref(), Some("network"));

        // Overwriting an existing checkpoint must succeed without leaving temp files.
        let entry = cp.tracks.get_mut("1").unwrap();
        entry.status = CheckpointStatus::Completed;
        entry.error = None;
        entry.output_path = Some(root.join("02 A - T.mp3"));
        save_checkpoint(&path, &cp).unwrap();
        let loaded = load_checkpoint(&path).unwrap();
        assert_eq!(loaded.tracks["1"].status, CheckpointStatus::Completed);
        let names: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec![".dlyt-checkpoint.json".to_string()]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn default_downloads_dir_is_nested_under_home_downloads() {
        assert_eq!(
            default_downloads_for_home(Path::new("/home/user")),
            PathBuf::from("/home/user/Downloads/- YT Downloads -")
        );
        assert_eq!(
            PathBuf::from("Downloads").join(DEFAULT_DOWNLOAD_SUBDIR),
            PathBuf::from("Downloads/- YT Downloads -")
        );
    }

    #[test]
    fn playlist_output_dir_uses_sanitized_folder_under_base() {
        let base = Path::new("/home/user/Downloads/- YT Downloads -");
        assert_eq!(
            playlist_output_dir(base, "Road Trip: 2026"),
            base.join("Road Trip_ 2026")
        );
        assert_eq!(playlist_output_dir(base, "   "), base.join("Playlist"));
    }

    #[test]
    fn concurrent_checkpoint_writes_do_not_corrupt_state() {
        let root = std::env::temp_dir().join(format!("dlyt-cp-race-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(".dlyt-checkpoint.json");
        let handles: Vec<_> = (0..8)
            .map(|worker| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for round in 0..20 {
                        let mut cp = PlaylistCheckpoint {
                            source_url: format!("worker-{worker}"),
                            total: 32,
                            ..Default::default()
                        };
                        for i in 0..32 {
                            cp.tracks.insert(
                                i.to_string(),
                                CheckpointTrack {
                                    status: if (i + worker + round) % 2 == 0 {
                                        CheckpointStatus::Completed
                                    } else {
                                        CheckpointStatus::Pending
                                    },
                                    output_path: None,
                                    error: None,
                                    attempts: round,
                                    source_url: format!("https://example.invalid/{worker}/{i}"),
                                },
                            );
                        }
                        save_checkpoint(&path, &cp).unwrap();
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let cp = load_checkpoint(&path).unwrap();
        assert_eq!(cp.tracks.len(), 32);
        assert!(cp.source_url.starts_with("worker-"));
        let temps: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .filter(|name| name != ".dlyt-checkpoint.json")
            .collect();
        assert!(temps.is_empty(), "leftover temp files: {temps:?}");
        let _ = std::fs::remove_dir_all(root);
    }
}
