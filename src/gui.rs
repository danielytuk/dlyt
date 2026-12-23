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
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    let mut instance = single_instance::SingleInstance::new("DLYT_SINGLE_INSTANCE")
        .map_err(|e| anyhow::anyhow!("single instance: {e}"))?;
    if !instance.is_single() {
        // A just-updated instance may still be exiting; give it a moment
        // before deciding another copy is already running.
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(200));
            instance = single_instance::SingleInstance::new("DLYT_SINGLE_INSTANCE")
                .map_err(|e| anyhow::anyhow!("single instance: {e}"))?;
            if instance.is_single() {
                break;
            }
        }
    }
    if !instance.is_single() {
        eprintln!("DLYT is already running.");
        return Ok(());
    }
    let rt = tokio::runtime::Handle::current();
    let app = AppWindow::new()?;
    let cancellation = Arc::new(AtomicBool::new(false));

    // Check GitHub releases in the background and offer an update in the
    // main window when a newer version exists. Failures are silent.
    let pending_update: Arc<Mutex<Option<crate::updater::UpdateInfo>>> = Arc::new(Mutex::new(None));
    {
        let weak_update = app.as_weak();
        let pending_update_check = pending_update.clone();
        rt.spawn(async move {
            if let Ok(info) = crate::updater::check_for_update(None, None).await
                && info.update_available
            {
                let text = format!(
                    "A newer version of DLYT is available (v{}). You're using v{}. Update now to get the latest fixes.",
                    info.latest_version, info.current_version
                );
                if let Ok(mut slot) = pending_update_check.lock() {
                    *slot = Some(info);
                }
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = weak_update.upgrade() {
                        app.set_update_available(true);
                        app.set_update_text(text.into());
                    }
                });
            }
        });
    }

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
            let format = if app.get_format_flac() {
                OutputFormat::Flac
            } else {
                OutputFormat::Mp3
            };
            let id3_version = Id3Version::V23;
            app.set_running(true);
            app.set_progress(0);
            app.set_status(if playlist_mode {
                "Playlist detected. StartingÔÇª".into()
            } else {
                "Video detected. StartingÔÇª".into()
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
                    let weak_status = weak_done.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = weak_status.upgrade() {
                            app.set_status("Reading playlist...".into());
                            app.set_progress(0);
                        }
                    });
                    match crate::youtube::list_playlist(&source_url).await {
                        Ok(playlist) => {
                            if playlist.entries.is_empty() {
                                Err(anyhow::anyhow!("playlist detected, but no entries could be extracted"))
                            } else {
                                match select_playlist_tracks(playlist).await {
                                    Ok(Some(selected)) => {
                                        if selected.entries.is_empty() {
                                            Ok(("No tracks selected.".to_string(), 0i32))
                                        } else {
                                            let weak_status = weak_done.clone();
                                            let count = selected.entries.len();
                                            let _ = slint::invoke_from_event_loop(move || {
                                                if let Some(app) = weak_status.upgrade() {
                                                    app.set_status(format!("Starting download for {count} selected track(s)...").into());
                                                }
                                            });
                                            crate::pipeline::run_playlist(
                                                &source_url,
                                                crate::pipeline::PlaylistOptions {
                                                    base,
                                                    jobs: 1,
                                                    resume: false,
                                                    retry_failed: false,
                                                    checkpoint_path: None,
                                                    selected_playlist: Some(selected),
                                                },
                                            )
                                            .await
                                            .map(|r| {
                                                let mut msg = format!("Saved {} - skipped {} - failed {}\n{}", r.completed, r.skipped, r.failed, r.output_dir.display());
                                                if !r.errors.is_empty() { msg.push_str("\n\nErrors:\n"); msg.push_str(&r.errors.join("\n")); }
                                                (msg, r.outputs.len() as i32)
                                            })
                                        }
                                    }
                                    Ok(None) => Ok(("Playlist download cancelled.".to_string(), 0i32)),
                                    Err(e) => Err(e),
                                }
                            }
                        }
                        Err(e) => Err(e),
                    }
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

    let pending_update_now = pending_update.clone();
    let weak_update_now = app.as_weak();
    app.on_update_now(move || {
        let Some(info) = pending_update_now
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
        else {
            return;
        };
        let Some(app) = weak_update_now.upgrade() else {
            return;
        };
        app.set_update_available(false);
        app.set_progress(0);
        app.set_status("Downloading update...".into());
        let weak_done = weak_update_now.clone();
        rt.spawn(async move {
            // On success install_update replaces this executable and
            // restarts the process, so this only returns after a failure.
            if let Err(err) = crate::updater::install_update(info).await {
                let msg = format!("{err:#}");
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = weak_done.upgrade() {
                        app.set_status(
                            format!("Update failed: {msg}\nYour current version is unchanged.")
                                .into(),
                        );
                    }
                });
            }
        });
    });

    let weak_update_dismiss = app.as_weak();
    app.on_update_dismiss(move || {
        if let Some(app) = weak_update_dismiss.upgrade() {
            app.set_update_available(false);
        }
    });

    app.on_open_downloads(|| {
        let dir = crate::pipeline::downloads_dir();
        let _ = std::fs::create_dir_all(&dir);
        open_folder(&dir);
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

/// Open a folder with the platform file manager (best-effort).
#[cfg(feature = "gui")]
fn open_folder(dir: &std::path::Path) {
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("explorer");
        c.arg(dir);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(dir);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(dir);
        c
    };
    #[cfg(any(windows, target_os = "macos", unix))]
    {
        let _ = cmd.spawn();
    }
    #[cfg(not(any(windows, target_os = "macos", unix)))]
    {
        let _ = dir;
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
    let selected_meta: Arc<Mutex<crate::model::TrackMeta>> = Arc::new(Mutex::new(
        candidates_for_ui
            .first()
            .map(|c| c.meta.clone())
            .unwrap_or_default(),
    ));

    slint::invoke_from_event_loop(move || {
        let app = Rc::new(ReviewWindow::new().expect("review window"));
        let labels: Vec<CandidateItem> = candidates_for_ui.iter().map(candidate_item).collect();
        app.set_candidates(slint::ModelRc::new(slint::VecModel::from(labels)));
        app.set_original_title(hints_for_ui.raw_title.clone().into());
        app.set_original_parsed(
            format!(
                "{} — {}",
                hints_for_ui.parsed_artist, hints_for_ui.parsed_title
            )
            .into(),
        );
        app.set_selected(0);
        let chosen = candidates_for_ui
            .first()
            .map(|c| c.meta.clone())
            .unwrap_or_default();
        fill_review(app.as_ref(), &chosen, candidates_for_ui.first());

        let app_select = app.clone();
        let candidates_select = candidates_for_ui.clone();
        let selected_select = selected_meta.clone();
        app.on_select(move |index| {
            let i = index.clamp(0, candidates_select.len().saturating_sub(1) as i32) as usize;
            if let Some(candidate) = candidates_select.get(i) {
                if let Ok(mut s) = selected_select.lock() {
                    *s = candidate.meta.clone();
                }
                app_select.set_selected(i as i32);
                fill_review(app_select.as_ref(), &candidate.meta, Some(candidate));
            }
        });

        let app_source = app.clone();
        let selected_source = selected_meta.clone();
        let source = crate::metadata::source_hint_candidate(&hints_for_ui);
        app.on_source_hint(move || {
            if let Ok(mut s) = selected_source.lock() {
                *s = source.clone();
            }
            fill_review(app_source.as_ref(), &source, None);
            app_source.set_selected(-1);
            app_source.set_selected_details("Source hints (not a provider match)".into());
        });

        let app_accept = app.clone();
        let tx_accept = tx.clone();
        let selected_accept = selected_meta.clone();
        app.on_accept(move || {
            let mut meta = selected_accept
                .lock()
                .map(|s| s.clone())
                .unwrap_or_default();
            apply_review_fields(app_accept.as_ref(), &mut meta);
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

        let _ = app.show();
        std::mem::forget(app);
    })
    .map_err(|e| anyhow::anyhow!(e.to_string()))?;

    let chosen = rx.await.unwrap_or(None);
    if let Some(confirmed) = chosen.clone() {
        let original = candidates
            .first()
            .map(|c| c.meta.clone())
            .unwrap_or_default();
        let _ = crate::learning::record_confirmed_correction(&original, &confirmed, &hints);
    }
    Ok(chosen)
}

#[cfg(feature = "gui")]
fn candidate_item(c: &crate::model::ScoredCandidate) -> CandidateItem {
    let m = &c.meta;
    let base = crate::matching::format_candidate_label(m);
    let pct = (c.score.match_confidence * 100.0).round().clamp(0.0, 100.0) as i32;
    let (tier_name, tier) = match c.score.evidence_tier {
        crate::model::MatchTier::NoMatch => ("no match", 0),
        crate::model::MatchTier::Weak => ("weak", 1),
        crate::model::MatchTier::Partial => ("partial", 2),
        crate::model::MatchTier::Confident => ("confident", 3),
        crate::model::MatchTier::Verified => ("verified", 4),
    };
    CandidateItem {
        label: base.into(),
        badge: format!("[{pct}% {tier_name}]").into(),
        tier,
    }
}

#[cfg(feature = "gui")]
fn apply_review_fields(app: &ReviewWindow, meta: &mut crate::model::TrackMeta) {
    meta.title = app.get_title_field().to_string();
    meta.artist = app.get_artist_field().to_string();
    meta.album_artist = app.get_album_artist_field().to_string();
    meta.album = app.get_album_field().to_string();
    meta.release_date = app.get_release_date_field().to_string();
    meta.year = app.get_year_field().to_string();
    meta.genre = app.get_genre_field().to_string();
    meta.track_number = app.get_track_number_field().to_string();
    meta.track_total = app.get_track_total_field().to_string();
    meta.disc_number = app.get_disc_number_field().to_string();
    meta.disc_total = app.get_disc_total_field().to_string();
    meta.composer = app.get_composer_field().to_string();
    meta.label = app.get_label_field().to_string();
    meta.copyright = app.get_copyright_field().to_string();
    meta.bpm = app.get_bpm_field().to_string();
    meta.key = app.get_key_field().to_string();
    meta.remixer = app.get_remixer_field().to_string();
    meta.isrc = app.get_isrc_field().to_string();
    meta.lyrics = app.get_lyrics_field().to_string();
    meta.source = app.get_source_field().to_string();
    let comment = app.get_comment_field().to_string();
    if !comment.trim().is_empty() {
        meta.extra_fields.insert("comment".into(), comment);
    } else {
        meta.extra_fields.remove("comment");
    }
    let artwork_path = app.get_artwork_path().to_string();
    let artwork_path = artwork_path.trim();
    if artwork_path == "-" {
        meta.artwork = None;
        meta.artwork_url.clear();
    } else if !artwork_path.is_empty() {
        match std::fs::read(artwork_path) {
            Ok(data) => {
                let mime_type = crate::tagging::guess_mime(&data).to_string();
                meta.artwork = Some(crate::model::Artwork {
                    data,
                    mime_type,
                    source_url: artwork_path.to_string(),
                    provider: Some(crate::model::Provider::User),
                });
            }
            Err(err) => {
                eprintln!("artwork read failed: {err}");
            }
        }
    }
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
fn fill_review(
    app: &ReviewWindow,
    meta: &crate::model::TrackMeta,
    scored: Option<&crate::model::ScoredCandidate>,
) {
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
    app.set_comment_field(
        meta.extra_fields
            .get("comment")
            .cloned()
            .unwrap_or_default()
            .into(),
    );
    app.set_artwork_path("".into());
    app.set_artwork_available(meta.artwork.is_some() || !meta.artwork_url.is_empty());
    let conflicts = scored
        .map(|c| {
            c.score
                .conflicts
                .iter()
                .chain(c.score.blocking_conflicts.iter())
                .take(16)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    app.set_conflicts(if conflicts.is_empty() {
        "No conflicts reported.".into()
    } else {
        conflicts.into()
    });
    let provenance = meta
        .provenance
        .iter()
        .map(|(k, v)| format!("{k}: {v}"))
        .take(20)
        .collect::<Vec<_>>()
        .join("\n");
    app.set_provenance(if provenance.is_empty() {
        "No provenance details.".into()
    } else {
        provenance.into()
    });
    let details = if let Some(c) = scored {
        format!(
            "{} | confidence {:.0}% | {} | provider {}",
            meta.provider().name(),
            c.score.match_confidence * 100.0,
            match c.score.evidence_tier {
                crate::model::MatchTier::NoMatch => "no match",
                crate::model::MatchTier::Weak => "weak",
                crate::model::MatchTier::Partial => "partial",
                crate::model::MatchTier::Confident => "confident",
                crate::model::MatchTier::Verified => "verified",
            },
            meta.source
        )
    } else {
        format!("{} | source hints", meta.source)
    };
    app.set_selected_details(details.into());
}

#[cfg(feature = "gui")]
pub async fn select_playlist_tracks(
    playlist: crate::youtube::Playlist,
) -> anyhow::Result<Option<crate::youtube::Playlist>> {
    use slint::Model;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};
    if playlist.entries.is_empty() {
        return Ok(Some(playlist));
    }
    let (tx, rx) = tokio::sync::oneshot::channel::<Option<crate::youtube::Playlist>>();
    let tx = Arc::new(Mutex::new(Some(tx)));
    let entries = playlist.entries.clone();
    let title = playlist.title.clone();
    let total = entries.len();

    slint::invoke_from_event_loop(move || {
        let app = Rc::new(PlaylistWindow::new().expect("playlist window"));
        app.set_playlist_title(title.clone().into());
        app.set_summary(
            format!("{total} of {total} selected. Uncheck any tracks you don't want, then download.")
                .into(),
        );
        let items: Vec<PlaylistItem> = entries
            .iter()
            .enumerate()
            .map(|(i, e)| PlaylistItem {
                index: (i as i32) + 1,
                title: if e.title.trim().is_empty() {
                    format!("Track {}", i + 1)
                } else {
                    e.title.clone()
                }
                .into(),
                subtitle: e.url.clone().into(),
                selected: true,
            })
            .collect();
        let model = Rc::new(slint::VecModel::from(items));
        app.set_items(slint::ModelRc::from(model.clone()));

        fn update_count(
            app: &PlaylistWindow,
            model: &Rc<slint::VecModel<PlaylistItem>>,
            total: usize,
        ) {
            let selected = (0..total)
                .filter(|&i| model.row_data(i).map(|r| r.selected).unwrap_or(true))
                .count();
            app.set_summary(
                format!("{selected} of {total} selected. Uncheck any tracks you don't want, then download.")
                    .into(),
            );
        }
        let model_toggle = model.clone();
        let app_toggle = app.clone();
        app.on_toggle(move |idx, checked| {
            let i = idx.max(0) as usize;
            if let Some(mut row) = model_toggle.row_data(i) {
                row.selected = checked;
                model_toggle.set_row_data(i, row);
            }
            update_count(&app_toggle, &model_toggle, total);
        });
        let model_all = model.clone();
        let app_all = app.clone();
        app.on_select_all(move || {
            for i in 0..total {
                if let Some(mut row) = model_all.row_data(i) {
                    row.selected = true;
                    model_all.set_row_data(i, row);
                }
            }
            update_count(&app_all, &model_all, total);
        });
        let model_none = model.clone();
        let app_none = app.clone();
        app.on_select_none(move || {
            for i in 0..total {
                if let Some(mut row) = model_none.row_data(i) {
                    row.selected = false;
                    model_none.set_row_data(i, row);
                }
            }
            update_count(&app_none, &model_none, total);
        });

        let app_accept = app.clone();
        let tx_accept = tx.clone();
        let entries_accept = entries.clone();
        let model_accept = model.clone();
        let title_accept = title.clone();
        app.on_accept(move || {
            let mut selected = Vec::new();
            for (i, entry) in entries_accept.iter().enumerate() {
                let checked = model_accept.row_data(i).map(|r| r.selected).unwrap_or(true);
                if checked {
                    selected.push(entry.clone());
                }
            }
            if let Some(tx) = tx_accept.lock().ok().and_then(|mut x| x.take()) {
                let _ = tx.send(Some(crate::youtube::Playlist {
                    title: title_accept.clone(),
                    entries: selected,
                }));
            }
            let _ = app_accept.hide();
        });
        let app_cancel = app.clone();
        let tx_cancel = tx.clone();
        app.on_cancel(move || {
            if let Some(tx) = tx_cancel.lock().ok().and_then(|mut x| x.take()) {
                let _ = tx.send(None);
            }
            let _ = app_cancel.hide();
        });
        let _ = app.show();
        std::mem::forget(app);
    })
    .map_err(|e| anyhow::anyhow!(e.to_string()))?;

    Ok(rx.await.unwrap_or(None))
}
