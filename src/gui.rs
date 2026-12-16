#[cfg(feature = "gui")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum StartMode {
    Auto,
    Single,
    Playlist,
}

#[cfg(feature = "gui")]
pub fn run() -> anyhow::Result<()> {
    use crate::model::{Id3Version, OutputFormat};
    use std::rc::Rc;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let instance = single_instance::SingleInstance::new("DLYT_SINGLE_INSTANCE")
        .map_err(|e| anyhow::anyhow!("single instance: {e}"))?;
    if !instance.is_single() {
        eprintln!("DLYT is already running.");
        return Ok(());
    }
    let rt = tokio::runtime::Handle::current();
    let app = AppWindow::new()?;
    let cancellation = Arc::new(AtomicBool::new(false));

    let start_download = {
        let weak = app.as_weak();
        let rt_start = rt.clone();
        let cancellation_start = cancellation.clone();
        Rc::new(move |url_override: Option<String>, mode: StartMode| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            if app.get_running() {
                return;
            }
            let url = url_override
                .unwrap_or_else(|| app.get_url().to_string())
                .trim()
                .to_string();
            if url.is_empty() {
                return;
            }
            if !crate::youtube::valid_youtube_url(&url) {
                // Don't spam errors while the user is still typing/pasting.
                if url.contains("youtube.com/") || url.contains("youtu.be/") {
                    app.set_status("That doesn't look like a complete YouTube link yet.".into());
                }
                return;
            }

            let modes_playlist = match mode {
                StartMode::Single => false,
                StartMode::Playlist => true,
                StartMode::Auto => {
                    let classified = crate::youtube::classify_youtube_url(&url);
                    classified.is_playlist && crate::youtube::extract_youtube_id(&url).is_empty()
                }
            };
            let playlist_mode = modes_playlist;
            let source_url = if playlist_mode {
                url.clone()
            } else {
                // Watch/shorts link (possibly with a list param): download the current track only.
                crate::youtube::strip_playlist_from_watch_url(&url)
            };
            app.set_playlist_prompt(false);

            let output_dir = crate::pipeline::downloads_dir();
            let format = OutputFormat::Mp3;
            let id3_version = Id3Version::V23;
            app.set_running(true);
            app.set_progress(0);
            app.set_status(if playlist_mode {
                "Playlist detected. Starting…".into()
            } else {
                "Video detected. Starting…".into()
            });
            let cancellation = cancellation_start.clone();
            cancellation.store(false, Ordering::Relaxed);
            let weak_progress = app.as_weak();
            let progress: crate::pipeline::ProgressFn = Arc::new(move |e| {
                let weak = weak_progress.clone();
                let msg = format!("Track {}/{}: {}", e.track_index, e.track_total, e.message);
                let pct = e.overall_percent;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = weak.upgrade() {
                        app.set_progress(pct as i32);
                        app.set_status(msg.into());
                    }
                });
            });
            let weak_done = app.as_weak();
            let weak_err = app.as_weak();
            let cancellation_for_task = cancellation.clone();
            let review_handler: Option<crate::pipeline::ReviewHandler> =
                Some(Arc::new(|candidates, hints| {
                    Box::pin(async move { review_candidates(candidates, hints).await })
                }));
            rt_start.spawn(async move {
                let base = crate::pipeline::ProcessOptions {
                    output_dir,
                    format,
                    id3_version,
                    review: false, // adaptive: pipeline will ask only when confirmation is needed
                    review_handler,
                    no_metadata: false,
                    skip_existing: false,
                    cancellation: Some(cancellation_for_task),
                    progress: Some(progress),
                    ..Default::default()
                };
                let result = if playlist_mode {
                    crate::pipeline::run_playlist(
                        &source_url,
                        crate::pipeline::PlaylistOptions {
                            base,
                            jobs: 1,
                            resume: false,
                            retry_failed: false,
                            checkpoint_path: None,
                        },
                    )
                    .await
                    .map(|r| {
                        let mut msg = format!(
                            "Saved {} · skipped {} · failed {}\n{}",
                            r.completed,
                            r.skipped,
                            r.failed,
                            r.output_dir.display()
                        );
                        if !r.errors.is_empty() {
                            msg.push_str("\n\nErrors:\n");
                            msg.push_str(&r.errors.join("\n"));
                        }
                        (msg, r.outputs.len() as i32)
                    })
                } else {
                    crate::pipeline::process_single_video(&source_url, base)
                        .await
                        .map(|t| (format!("Saved:\n{}", t.output_path.display()), 1))
                };
                match result {
                    Ok((message, _count)) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = weak_done.upgrade() {
                                app.set_running(false);
                                app.set_progress(100);
                                app.set_status(message.into());
                                app.set_url("".into());
                            }
                        });
                    }
                    Err(err) => {
                        let msg = format!("{err:#}");
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(app) = weak_err.upgrade() {
                                app.set_running(false);
                                app.set_progress(0);
                                app.set_status(format!("Error:\n{msg}").into());
                            }
                        });
                    }
                }
            });
        })
    };

    let start_accept = start_download.clone();
    let weak_accept = app.as_weak();
    app.on_start_download(move || {
        let text = weak_accept
            .upgrade()
            .map(|app| app.get_url().to_string())
            .unwrap_or_default();
        if prompt_for_playlist(weak_accept.upgrade().as_ref(), &text) {
            return;
        }
        start_accept(None, StartMode::Auto);
    });

    let start_edited = start_download.clone();
    let weak_edited = app.as_weak();
    app.on_url_edited(move |text| {
        let text = text.to_string();
        // Auto-start when a full YouTube URL is pasted/entered.
        if crate::youtube::valid_youtube_url(&text)
            && !prompt_for_playlist(weak_edited.upgrade().as_ref(), &text)
        {
            start_edited(Some(text), StartMode::Auto);
        }
    });

    let start_choice = start_download.clone();
    let weak_choice = app.as_weak();
    app.on_playlist_choice(move |choice| {
        let url = weak_choice.upgrade().map(|app| {
            app.set_playlist_prompt(false);
            app.get_url().to_string()
        });
        match choice {
            0 => start_choice(url, StartMode::Single),
            1 => start_choice(url, StartMode::Playlist),
            _ => {}
        }
    });

    let cancellation_cancel = cancellation.clone();
    app.on_cancel(move || {
        cancellation_cancel.store(true, Ordering::Relaxed);
    });
    tokio::task::block_in_place(|| app.run())?;
    Ok(())
}

#[cfg(feature = "gui")]
slint::include_modules!();

/// When the pasted link is a watch/shorts URL that also carries a playlist,
/// show the current-track vs whole-playlist prompt instead of guessing.
#[cfg(feature = "gui")]
fn prompt_for_playlist(app: Option<&AppWindow>, text: &str) -> bool {
    let Some(app) = app else {
        return false;
    };
    if crate::youtube::playlist_choice_needed(text) {
        app.set_playlist_prompt(true);
        app.set_status("Playlist detected. Choose current track or whole playlist.".into());
        true
    } else {
        false
    }
}

#[cfg(feature = "gui")]
pub async fn review_candidates(
    mut candidates: Vec<crate::model::ScoredCandidate>,
    hints: crate::model::SourceHints,
) -> anyhow::Result<Option<crate::model::TrackMeta>> {
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    if candidates.is_empty() {
        candidates.push(crate::model::ScoredCandidate {
            meta: crate::metadata::source_hint_candidate(&hints),
            score: Default::default(),
        });
    }

    let (tx, rx) = tokio::sync::oneshot::channel::<Option<crate::model::TrackMeta>>();
    let tx = Arc::new(Mutex::new(Some(tx)));
    let candidates_for_ui = candidates.clone();
    let hints_for_ui = hints.clone();

    slint::invoke_from_event_loop(move || {
        let app = Rc::new(ReviewWindow::new().expect("review window"));
        let labels: Vec<slint::SharedString> = candidates_for_ui
            .iter()
            .map(|c| crate::matching::format_candidate_label(&c.meta).into())
            .collect();
        app.set_candidates(slint::ModelRc::new(slint::VecModel::from(labels)));
        app.set_original_title(hints_for_ui.raw_title.clone().into());
        app.set_original_parsed(
            format!(
                "{} — {}",
                hints_for_ui.parsed_artist, hints_for_ui.parsed_title
            )
            .into(),
        );

        let chosen = candidates_for_ui
            .first()
            .map(|c| c.meta.clone())
            .unwrap_or_default();
        fill_review(app.as_ref(), &chosen);
        let conflicts = candidates_for_ui
            .first()
            .map(|c| {
                c.score
                    .conflicts
                    .iter()
                    .chain(c.score.blocking_conflicts.iter())
                    .take(12)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        app.set_conflicts(if conflicts.is_empty() {
            "No conflicts reported".into()
        } else {
            conflicts.into()
        });
        let provenance = chosen
            .provenance
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .take(16)
            .collect::<Vec<_>>()
            .join("\n");
        app.set_provenance(if provenance.is_empty() {
            "No provenance details".into()
        } else {
            provenance.into()
        });
        app.set_artwork_available(chosen.artwork.is_some() || !chosen.artwork_url.is_empty());

        let app_select = app.clone();
        let candidates_select = candidates_for_ui.clone();
        app.on_select(move |index| {
            let i = index.clamp(0, candidates_select.len().saturating_sub(1) as i32) as usize;
            if let Some(candidate) = candidates_select.get(i) {
                fill_review(app_select.as_ref(), &candidate.meta);
                let conflicts = candidate
                    .score
                    .conflicts
                    .iter()
                    .chain(candidate.score.blocking_conflicts.iter())
                    .take(12)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n");
                app_select.set_conflicts(if conflicts.is_empty() {
                    "No conflicts reported".into()
                } else {
                    conflicts.into()
                });
                let provenance = candidate
                    .meta
                    .provenance
                    .iter()
                    .map(|(k, v)| format!("{k}: {v}"))
                    .take(16)
                    .collect::<Vec<_>>()
                    .join("\n");
                app_select.set_provenance(if provenance.is_empty() {
                    "No provenance details".into()
                } else {
                    provenance.into()
                });
                app_select.set_artwork_available(
                    candidate.meta.artwork.is_some() || !candidate.meta.artwork_url.is_empty(),
                );
            }
        });

        let app_accept = app.clone();
        let tx_accept = tx.clone();
        let original = chosen.clone();
        app.on_accept(move || {
            let mut meta = original.clone();
            meta.title = app_accept.get_title_field().to_string();
            meta.artist = app_accept.get_artist_field().to_string();
            meta.album_artist = app_accept.get_album_artist_field().to_string();
            meta.album = app_accept.get_album_field().to_string();
            meta.release_date = app_accept.get_release_date_field().to_string();
            meta.year = app_accept.get_year_field().to_string();
            meta.genre = app_accept.get_genre_field().to_string();
            meta.track_number = app_accept.get_track_number_field().to_string();
            meta.track_total = app_accept.get_track_total_field().to_string();
            meta.disc_number = app_accept.get_disc_number_field().to_string();
            meta.disc_total = app_accept.get_disc_total_field().to_string();
            meta.composer = app_accept.get_composer_field().to_string();
            meta.label = app_accept.get_label_field().to_string();
            meta.copyright = app_accept.get_copyright_field().to_string();
            meta.bpm = app_accept.get_bpm_field().to_string();
            meta.key = app_accept.get_key_field().to_string();
            meta.remixer = app_accept.get_remixer_field().to_string();
            meta.isrc = app_accept.get_isrc_field().to_string();
            meta.lyrics = app_accept.get_lyrics_field().to_string();
            meta.source = app_accept.get_source_field().to_string();
            let comment = app_accept.get_comment_field().to_string();
            if !comment.trim().is_empty() {
                meta.extra_fields.insert("comment".into(), comment);
            }
            let artwork_path = app_accept.get_artwork_path().to_string();
            if artwork_path.trim() == "-" {
                meta.artwork = None;
                meta.artwork_url.clear();
            } else if !artwork_path.trim().is_empty() {
                match std::fs::read(artwork_path.trim()) {
                    Ok(data) => {
                        let mime_type = crate::tagging::guess_mime(&data).to_string();
                        meta.artwork = Some(crate::model::Artwork {
                            data,
                            mime_type,
                            source_url: artwork_path.clone(),
                            provider: Some(crate::model::Provider::User),
                        });
                    }
                    Err(err) => {
                        eprintln!("artwork read failed: {err}");
                    }
                }
            }
            send_review(&tx_accept, Some(meta));
            let _ = app_accept.hide();
        });

        let app_cancel = app.clone();
        let tx_cancel = tx.clone();
        let first = candidates_for_ui.first().map(|c| c.meta.clone());
        app.on_cancel(move || {
            send_review(&tx_cancel, first.clone());
            let _ = app_cancel.hide();
        });
        let app_source = app.clone();
        let source = crate::metadata::source_hint_candidate(&hints_for_ui);
        app.on_source_hint(move || {
            fill_review(app_source.as_ref(), &source);
        });

        let _ = app.show();
        // Keep window + callbacks alive for this modal-style review. Simple per-track review windows are released on process teardown.
        std::mem::forget(app);
    })
    .map_err(|e| anyhow::anyhow!(e.to_string()))?;

    let chosen = rx.await.unwrap_or(None);
    if let Some(confirmed) = chosen.clone() {
        // Learning is recorded after explicit confirmation in review; unreviewed auto-fill is not trained on.
        let original = candidates
            .first()
            .map(|c| c.meta.clone())
            .unwrap_or_default();
        let _ = crate::learning::record_confirmed_correction(&original, &confirmed, &hints);
    }
    Ok(chosen)
}

#[cfg(feature = "gui")]
fn send_review(
    tx: &std::sync::Arc<
        std::sync::Mutex<Option<tokio::sync::oneshot::Sender<Option<crate::model::TrackMeta>>>>,
    >,
    value: Option<crate::model::TrackMeta>,
) {
    if let Some(tx) = tx.lock().ok().and_then(|mut x| x.take()) {
        let _ = tx.send(value);
    }
}

#[cfg(feature = "gui")]
fn fill_review(app: &ReviewWindow, meta: &crate::model::TrackMeta) {
    app.set_title_field(meta.title.clone().into());
    app.set_artist_field(meta.artist.clone().into());
    app.set_album_artist_field(meta.album_artist.clone().into());
    app.set_album_field(meta.album.clone().into());
    app.set_release_date_field(meta.release_date.clone().into());
    app.set_year_field(meta.year.clone().into());
    app.set_genre_field(meta.genre.clone().into());
    app.set_track_number_field(meta.track_number.clone().into());
    app.set_track_total_field(meta.track_total.clone().into());
    app.set_disc_number_field(meta.disc_number.clone().into());
    app.set_disc_total_field(meta.disc_total.clone().into());
    app.set_composer_field(meta.composer.clone().into());
    app.set_label_field(meta.label.clone().into());
    app.set_copyright_field(meta.copyright.clone().into());
    app.set_bpm_field(meta.bpm.clone().into());
    app.set_key_field(meta.key.clone().into());
    app.set_remixer_field(meta.remixer.clone().into());
    app.set_isrc_field(meta.isrc.clone().into());
    app.set_lyrics_field(meta.lyrics.clone().into());
    app.set_source_field(meta.source.clone().into());
}
