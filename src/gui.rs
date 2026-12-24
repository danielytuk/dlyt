#[cfg(feature = "gui")]
slint::include_modules!();

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

#[cfg(feature = "gui")]
const MAX_CONCURRENT: u32 = 2;

#[cfg(feature = "gui")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemState {
    Waiting,
    Downloading,
    NeedsReview,
    PlaylistPick,
    PlaylistChoice,
    Done,
    Failed,
    Cancelled,
}

#[cfg(feature = "gui")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemKind {
    Single,
    Playlist,
    PlaylistChoice,
}

#[cfg(feature = "gui")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlaylistChoice {
    Video,
    Playlist,
    Cancel,
}

#[cfg(feature = "gui")]
struct ChoiceRequest {
    tx: Arc<Mutex<Option<tokio::sync::oneshot::Sender<PlaylistChoice>>>>,
}

#[cfg(feature = "gui")]
enum ReviewDecision {
    UseSelection(crate::model::TrackMeta),
    UseRecommended(crate::model::TrackMeta),
    Skip,
}

#[cfg(feature = "gui")]
type ReviewTx = Arc<Mutex<Option<tokio::sync::oneshot::Sender<ReviewDecision>>>>;
#[cfg(feature = "gui")]
type PlaylistTx =
    Arc<Mutex<Option<tokio::sync::oneshot::Sender<Option<Vec<crate::youtube::PlaylistEntry>>>>>>;

#[cfg(feature = "gui")]
struct ReviewRequest {
    candidates: Vec<crate::model::ScoredCandidate>,
    hints: crate::model::SourceHints,
    source_meta: crate::model::TrackMeta,
    selected_meta: crate::model::TrackMeta,
    selected_idx: i32,
    recommended: crate::model::TrackMeta,
    tx: ReviewTx,
}

#[cfg(feature = "gui")]
struct PlaylistRequest {
    title: String,
    entries: Vec<crate::youtube::PlaylistEntry>,
    selected: Vec<bool>,
    tx: PlaylistTx,
}

#[cfg(feature = "gui")]
struct QueueItem {
    id: u64,
    url: String,
    title: String,
    kind: ItemKind,
    state: ItemState,
    started: bool,
    progress: i32,
    message: String,
    output_path: Option<std::path::PathBuf>,
    error: Option<String>,
    cancellation: Arc<AtomicBool>,
    format: crate::model::OutputFormat,
    skip_existing: bool,
    playlist_index: Option<u32>,
    playlist_total: Option<u32>,
    output_dir: Option<std::path::PathBuf>,
    review: Option<ReviewRequest>,
    playlist_req: Option<PlaylistRequest>,
    choice_req: Option<ChoiceRequest>,
}

#[cfg(feature = "gui")]
struct QueueState {
    items: Vec<QueueItem>,
    next_id: u64,
    active: u32,
    selected_id: Option<u64>,
    active_review_id: Option<u64>,
    overall_status: String,
}

#[cfg(feature = "gui")]
type SharedQueue = Arc<Mutex<QueueState>>;
#[cfg(feature = "gui")]
type ReviewGate = Arc<tokio::sync::Mutex<()>>;

#[cfg(feature = "gui")]
fn state_code(state: ItemState) -> i32 {
    match state {
        ItemState::Waiting => 0,
        ItemState::Downloading => 1,
        ItemState::NeedsReview => 2,
        ItemState::Done => 3,
        ItemState::Failed => 4,
        ItemState::Cancelled => 5,
        ItemState::PlaylistPick => 6,
        ItemState::PlaylistChoice => 7,
    }
}

#[cfg(feature = "gui")]
fn state_sentence(item: &QueueItem) -> String {
    match item.state {
        ItemState::Waiting => "Waiting to start".into(),
        ItemState::Downloading => {
            if item.progress > 0 {
                format!("Downloading — {}%", item.progress)
            } else {
                "Downloading…".into()
            }
        }
        ItemState::NeedsReview => "Needs your check".into(),
        ItemState::PlaylistPick => "Choose tracks".into(),
        ItemState::PlaylistChoice => "Video or playlist?".into(),
        ItemState::Done => "Done".into(),
        ItemState::Failed => "Failed".into(),
        ItemState::Cancelled => "Cancelled".into(),
    }
}

#[cfg(feature = "gui")]
fn guess_title(url: &str, kind: ItemKind) -> String {
    match kind {
        ItemKind::Playlist => "Playlist".into(),
        ItemKind::PlaylistChoice => "Video + playlist link".into(),
        ItemKind::Single => {
            let id = crate::youtube::extract_youtube_id(url);
            if id.is_empty() {
                "YouTube video".into()
            } else {
                format!("YouTube video {id}")
            }
        }
    }
}

#[cfg(feature = "gui")]
fn fill_review_pane(
    app: &AppWindow,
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
        "No issues reported.".into()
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
        "No source details.".into()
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
fn apply_review_fields(app: &AppWindow, meta: &mut crate::model::TrackMeta) {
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

/// Push the current queue state into the Slint window. Review fields are
/// only refilled when a different review becomes active, so typing in the
/// review form is never overwritten by background progress updates.
#[cfg(feature = "gui")]
fn sync_ui(shared: &SharedQueue, weak: &slint::Weak<AppWindow>) {
    let shared = shared.clone();
    let weak = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        let Some(app) = weak.upgrade() else { return };
        let st = match shared.lock() {
            Ok(s) => s,
            Err(_) => return,
        };
        app.set_status(st.overall_status.clone().into());

        let rows: Vec<QueueRow> = st
            .items
            .iter()
            .map(|it| QueueRow {
                id: it.id as i32,
                title: if it.title.trim().is_empty() {
                    it.url.clone()
                } else {
                    it.title.clone()
                }
                .into(),
                subtitle: state_sentence(it).into(),
                state: state_code(it.state),
                progress: it.progress.clamp(0, 100),
                selected: st.selected_id == Some(it.id),
            })
            .collect();
        app.set_queue_rows(slint::ModelRc::new(slint::VecModel::from(rows)));

        let count = |pred: fn(ItemState) -> bool| st.items.iter().filter(|i| pred(i.state)).count();
        let mut parts: Vec<String> = Vec::new();
        let downloading = count(|s| s == ItemState::Downloading);
        let waiting = count(|s| s == ItemState::Waiting);
        let checking = count(|s| {
            matches!(
                s,
                ItemState::NeedsReview | ItemState::PlaylistPick | ItemState::PlaylistChoice
            )
        });
        let done = count(|s| s == ItemState::Done);
        let failed = count(|s| s == ItemState::Failed);
        if downloading > 0 {
            parts.push(format!("{downloading} downloading"));
        }
        if waiting > 0 {
            parts.push(format!("{waiting} waiting"));
        }
        if checking > 0 {
            parts.push(format!("{checking} needs your check"));
        }
        if done > 0 {
            parts.push(format!("{done} done"));
        }
        if failed > 0 {
            parts.push(format!("{failed} failed"));
        }
        app.set_queue_summary(
            if parts.is_empty() {
                "No downloads yet.".to_string()
            } else {
                parts.join(" · ")
            }
            .into(),
        );
        app.set_running(st.active > 0);

        let selected = st.items.iter().find(|i| Some(i.id) == st.selected_id);
        match selected {
            Some(it) => {
                app.set_selected_row_id(it.id as i32);
                app.set_detail_state(state_code(it.state));
                app.set_detail_title(it.title.clone().into());
                app.set_detail_subtitle(state_sentence(it).into());
                app.set_detail_progress(it.progress.clamp(0, 100));
                let message = match it.state {
                    ItemState::Waiting => {
                        "Waiting for a free slot — up to two downloads run at once. You can paste more links meanwhile.".to_string()
                    }
                    ItemState::Failed => it
                        .error
                        .clone()
                        .unwrap_or_else(|| "Something went wrong.".into()),
                    ItemState::Done => "Done — the file is saved and ready to play.".into(),
                    ItemState::Cancelled => "Cancelled — nothing was saved.".into(),
                    _ => it.message.clone(),
                };
                app.set_detail_message(
                    if message.trim().is_empty() {
                        it.url.clone()
                    } else {
                        message
                    }
                    .into(),
                );
                app.set_detail_output(
                    it.output_path
                        .as_ref()
                        .map(|p| format!("Saved to: {}", p.display()))
                        .unwrap_or_default()
                        .into(),
                );

                let has_review = it.review.is_some();
                let has_pick = it.playlist_req.is_some();
                let has_choice = it.choice_req.is_some();
                app.set_has_review(has_review);
                app.set_has_playlist_pick(has_pick);
                app.set_has_playlist_choice(has_choice);

                if has_review {
                    let rev = it.review.as_ref().expect("review present");
                    let prev = app.get_review_item_id();
                    if prev != it.id as i32 {
                        let labels: Vec<CandidateItem> =
                            rev.candidates.iter().map(candidate_item).collect();
                        app.set_candidates(slint::ModelRc::new(slint::VecModel::from(labels)));
                        app.set_original_title(rev.hints.raw_title.clone().into());
                        app.set_original_parsed(
                            format!("{} — {}", rev.hints.parsed_artist, rev.hints.parsed_title)
                                .into(),
                        );
                        app.set_selected(rev.selected_idx.max(0));
                        let scored = if rev.selected_idx >= 0 {
                            rev.candidates.get(rev.selected_idx as usize)
                        } else {
                            None
                        };
                        fill_review_pane(&app, &rev.selected_meta, scored);
                        app.set_show_details(false);
                        app.set_review_item_id(it.id as i32);
                    }
                } else {
                    app.set_review_item_id(-1);
                }

                if has_pick {
                    let req = it.playlist_req.as_ref().expect("playlist request");
                    let sig = format!(
                        "{}:{}",
                        it.id,
                        req.selected
                            .iter()
                            .map(|b| if *b { '1' } else { '0' })
                            .collect::<String>()
                    );
                    thread_local! {
                        static LAST_PLAYLIST_SIG: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
                    }
                    let changed = LAST_PLAYLIST_SIG.with(|s| {
                        let mut s = s.borrow_mut();
                        let same = *s == sig;
                        *s = sig;
                        !same
                    });
                    if changed {
                        app.set_playlist_title(req.title.clone().into());
                        let total = req.entries.len();
                        let chosen = req.selected.iter().filter(|b| **b).count();
                        app.set_playlist_summary(format!("{chosen} of {total} selected").into());
                        let items: Vec<PlaylistItem> = req
                            .entries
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
                                selected: req.selected.get(i).copied().unwrap_or(true),
                            })
                            .collect();
                        app.set_playlist_items(slint::ModelRc::new(slint::VecModel::from(items)));
                    }
                }
            }
            None => {
                app.set_selected_row_id(-1);
                app.set_detail_state(-1);
                app.set_detail_title("".into());
                app.set_detail_subtitle("".into());
                app.set_detail_message("".into());
                app.set_detail_output("".into());
                app.set_detail_progress(0);
                app.set_has_review(false);
                app.set_has_playlist_pick(false);
                app.set_has_playlist_choice(false);
                app.set_review_item_id(-1);
            }
        }
    });
}

#[cfg(feature = "gui")]
fn enqueue_text(
    shared: &SharedQueue,
    weak: &slint::Weak<AppWindow>,
    rt: &tokio::runtime::Handle,
    gate: &ReviewGate,
    text: &str,
    format: crate::model::OutputFormat,
    skip_existing: bool,
) -> usize {
    let mut valid: Vec<String> = Vec::new();
    for token in text.split_whitespace() {
        let token = token.trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '>'));
        if crate::youtube::valid_youtube_url(token) && !valid.iter().any(|u| u == token) {
            valid.push(token.to_string());
        }
    }
    if valid.is_empty() {
        return 0;
    }
    let mut added = 0usize;
    {
        let mut st = shared.lock().expect("queue lock");
        for url in valid {
            let duplicate = st.items.iter().any(|i| {
                i.url == url
                    && matches!(
                        i.state,
                        ItemState::Waiting
                            | ItemState::Downloading
                            | ItemState::NeedsReview
                            | ItemState::PlaylistPick
                            | ItemState::PlaylistChoice
                    )
            });
            if duplicate {
                continue;
            }
            let classified = crate::youtube::classify_youtube_url(&url);
            let kind = if crate::youtube::playlist_choice_needed(&url) {
                // Link identifies both a video and a playlist: ask first.
                ItemKind::PlaylistChoice
            } else if classified.is_playlist && crate::youtube::extract_youtube_id(&url).is_empty()
            {
                ItemKind::Playlist
            } else {
                ItemKind::Single
            };
            let id = st.next_id;
            st.next_id += 1;
            let title = guess_title(&url, kind);
            st.items.push(QueueItem {
                id,
                url,
                title,
                kind,
                state: ItemState::Waiting,
                started: false,
                progress: 0,
                message: "Queued".into(),
                output_path: None,
                error: None,
                cancellation: Arc::new(AtomicBool::new(false)),
                format,
                skip_existing,
                playlist_index: None,
                playlist_total: None,
                output_dir: None,
                review: None,
                playlist_req: None,
                choice_req: None,
            });
            st.selected_id = Some(id);
            added += 1;
        }
        if added > 0 {
            st.overall_status = format!("Added {added} download(s) to the queue.");
        }
    }
    if added > 0 {
        sync_ui(shared, weak);
        try_dispatch(shared, weak, rt, gate);
    }
    added
}

#[cfg(feature = "gui")]
async fn review_gate(
    shared: SharedQueue,
    weak: slint::Weak<AppWindow>,
    gate: ReviewGate,
    id: u64,
    mut candidates: Vec<crate::model::ScoredCandidate>,
    hints: crate::model::SourceHints,
) -> anyhow::Result<Option<crate::model::TrackMeta>> {
    // Serialise reviews: only one item is waiting on the user at a time.
    let _guard = gate.lock().await;

    if candidates.is_empty() {
        candidates.push(crate::model::ScoredCandidate {
            meta: crate::metadata::source_hint_candidate(&hints),
            score: Default::default(),
        });
    }
    let source_meta = crate::metadata::source_hint_candidate(&hints);
    let recommended = candidates
        .first()
        .map(|c| c.meta.clone())
        .unwrap_or_default();
    let (tx, rx) = tokio::sync::oneshot::channel::<ReviewDecision>();
    {
        let mut st = shared.lock().expect("queue lock");
        st.overall_status = "A download needs your check — see the right panel.".into();
        if let Some(item) = st.items.iter_mut().find(|i| i.id == id) {
            item.state = ItemState::NeedsReview;
            item.message = "Needs your check before saving".into();
            item.review = Some(ReviewRequest {
                selected_meta: recommended.clone(),
                selected_idx: 0,
                candidates: candidates.clone(),
                hints: hints.clone(),
                source_meta,
                recommended: recommended.clone(),
                tx: Arc::new(Mutex::new(Some(tx))),
            });
        }
        st.active_review_id = Some(id);
        st.selected_id = Some(id);
    }
    sync_ui(&shared, &weak);

    let decision = rx.await.unwrap_or(ReviewDecision::Skip);

    {
        let mut st = shared.lock().expect("queue lock");
        if st.active_review_id == Some(id) {
            st.active_review_id = None;
        }
        if let Some(item) = st.items.iter_mut().find(|i| i.id == id) {
            item.review = None;
            item.state = ItemState::Downloading;
            item.message = "Continuing…".into();
        }
    }
    sync_ui(&shared, &weak);
    drop(_guard);

    match decision {
        ReviewDecision::UseSelection(meta) => {
            let _ = crate::learning::record_confirmed_correction(&recommended, &meta, &hints);
            Ok(Some(meta))
        }
        ReviewDecision::UseRecommended(meta) => Ok(Some(meta)),
        ReviewDecision::Skip => Ok(None),
    }
}

#[cfg(feature = "gui")]
fn finish_review(shared: &SharedQueue, weak: &slint::Weak<AppWindow>, decision: ReviewDecision) {
    let tx = {
        let mut st = shared.lock().expect("queue lock");
        let review_id = st.active_review_id;
        let Some(rid) = review_id else { return };
        let item = st.items.iter_mut().find(|i| i.id == rid);
        item.and_then(|i| i.review.as_ref())
            .and_then(|r| r.tx.lock().ok())
            .and_then(|mut slot| slot.take())
    };
    if let Some(tx) = tx {
        let _ = tx.send(decision);
    }
    sync_ui(shared, weak);
}

/// Resolve the active review with the unchanged recommended candidate
/// (this is also what closing the old review window used to mean).
#[cfg(feature = "gui")]
fn finish_review_recommended(shared: &SharedQueue, weak: &slint::Weak<AppWindow>) {
    let meta = {
        let st = shared.lock().expect("queue lock");
        st.active_review_id
            .and_then(|rid| st.items.iter().find(|i| i.id == rid))
            .and_then(|i| i.review.as_ref())
            .map(|r| r.recommended.clone())
    };
    if let Some(meta) = meta {
        finish_review(shared, weak, ReviewDecision::UseRecommended(meta));
    }
}

#[cfg(feature = "gui")]
fn cancel_item(shared: &SharedQueue, weak: &slint::Weak<AppWindow>, id: u64) {
    let mut review_tx = None;
    let mut playlist_tx = None;
    let mut choice_tx = None;
    {
        let mut st = shared.lock().expect("queue lock");
        if let Some(item) = st.items.iter_mut().find(|i| i.id == id) {
            item.cancellation.store(true, Ordering::Relaxed);
            if let Some(rev) = &item.review {
                review_tx = rev.tx.lock().ok().and_then(|mut s| s.take());
            }
            if let Some(req) = &item.playlist_req {
                playlist_tx = req.tx.lock().ok().and_then(|mut s| s.take());
            }
            if let Some(req) = &item.choice_req {
                choice_tx = req.tx.lock().ok().and_then(|mut s| s.take());
            }
            if item.state == ItemState::Waiting && !item.started {
                item.state = ItemState::Cancelled;
                item.message = "Cancelled before starting".into();
            }
        }
    }
    if let Some(tx) = review_tx {
        let _ = tx.send(ReviewDecision::Skip);
    }
    if let Some(tx) = playlist_tx {
        let _ = tx.send(None);
    }
    if let Some(tx) = choice_tx {
        let _ = tx.send(PlaylistChoice::Cancel);
    }
    sync_ui(shared, weak);
}

#[cfg(feature = "gui")]
fn retry_item(
    shared: &SharedQueue,
    weak: &slint::Weak<AppWindow>,
    rt: &tokio::runtime::Handle,
    gate: &ReviewGate,
    id: u64,
) {
    {
        let mut st = shared.lock().expect("queue lock");
        if let Some(item) = st.items.iter_mut().find(|i| i.id == id)
            && matches!(item.state, ItemState::Failed | ItemState::Cancelled)
        {
            item.state = ItemState::Waiting;
            item.started = false;
            item.progress = 0;
            item.error = None;
            item.output_path = None;
            item.message = "Queued again".into();
            item.cancellation = Arc::new(AtomicBool::new(false));
            item.review = None;
            item.playlist_req = None;
            item.choice_req = None;
        }
    }
    sync_ui(shared, weak);
    try_dispatch(shared, weak, rt, gate);
}

#[cfg(feature = "gui")]
fn remove_item(shared: &SharedQueue, weak: &slint::Weak<AppWindow>, id: u64) {
    {
        let mut st = shared.lock().expect("queue lock");
        st.items.retain(|i| i.id != id);
        if st.selected_id == Some(id) {
            st.selected_id = st.items.last().map(|i| i.id);
        }
        if st.active_review_id == Some(id) {
            st.active_review_id = None;
        }
    }
    sync_ui(shared, weak);
}

#[cfg(feature = "gui")]
fn resolve_choice(shared: &SharedQueue, weak: &slint::Weak<AppWindow>, choice: PlaylistChoice) {
    let tx = {
        let mut st = shared.lock().expect("queue lock");
        st.items
            .iter_mut()
            .find(|i| i.choice_req.is_some())
            .and_then(|i| i.choice_req.as_ref())
            .and_then(|r| r.tx.lock().ok())
            .and_then(|mut s| s.take())
    };
    if let Some(tx) = tx {
        let _ = tx.send(choice);
    }
    sync_ui(shared, weak);
}

#[cfg(feature = "gui")]
async fn process_playlist_item(
    shared_spawn: SharedQueue,
    weak_spawn: slint::Weak<AppWindow>,
    id: u64,
    url: String,
    format: crate::model::OutputFormat,
    skip_existing: bool,
) {
    let _ = update_item(&shared_spawn, id, |item| {
        item.message = "Reading playlist…".into();
    });
    sync_ui(&shared_spawn, &weak_spawn);
    match crate::youtube::list_playlist(&url).await {
        Ok(playlist) if playlist.entries.is_empty() => {
            fail_item(&shared_spawn, id, "That playlist has no tracks.");
        }
        Ok(playlist) => {
            let (tx, rx) = tokio::sync::oneshot::channel();
            {
                let mut st = shared_spawn.lock().expect("queue lock");
                st.overall_status = "Choose which playlist tracks to download.".into();
                if let Some(item) = st.items.iter_mut().find(|i| i.id == id) {
                    item.title = playlist.title.clone();
                    item.state = ItemState::PlaylistPick;
                    item.message = "Choose tracks to download".into();
                    let total = playlist.entries.len();
                    item.playlist_req = Some(PlaylistRequest {
                        title: playlist.title.clone(),
                        selected: vec![true; total],
                        entries: playlist.entries.clone(),
                        tx: Arc::new(Mutex::new(Some(tx))),
                    });
                }
                st.selected_id = Some(id);
            }
            sync_ui(&shared_spawn, &weak_spawn);
            let chosen = rx.await.unwrap_or(None);
            match chosen {
                Some(entries) if !entries.is_empty() => {
                    let out_dir = crate::pipeline::playlist_output_dir(
                        &crate::pipeline::downloads_dir(),
                        &playlist.title,
                    );
                    let total = entries.len() as u32;
                    let mut st = shared_spawn.lock().expect("queue lock");
                    if let Some(item) = st.items.iter_mut().find(|i| i.id == id) {
                        item.state = ItemState::Done;
                        item.progress = 100;
                        item.message = format!("Added {total} track(s) to the queue.");
                        item.playlist_req = None;
                    }
                    for (idx, entry) in entries.into_iter().enumerate() {
                        let cid = st.next_id;
                        st.next_id += 1;
                        st.items.push(QueueItem {
                            id: cid,
                            url: entry.url.clone(),
                            title: if entry.title.trim().is_empty() {
                                format!("Track {}", idx + 1)
                            } else {
                                entry.title.clone()
                            },
                            kind: ItemKind::Single,
                            state: ItemState::Waiting,
                            started: false,
                            progress: 0,
                            message: "Queued".into(),
                            output_path: None,
                            error: None,
                            cancellation: Arc::new(AtomicBool::new(false)),
                            format,
                            skip_existing,
                            playlist_index: Some(idx as u32 + 1),
                            playlist_total: Some(total),
                            output_dir: Some(out_dir.clone()),
                            review: None,
                            playlist_req: None,
                            choice_req: None,
                        });
                    }
                }
                _ => {
                    let _ = update_item(&shared_spawn, id, |item| {
                        item.state = ItemState::Cancelled;
                        item.message = "Playlist cancelled".into();
                        item.playlist_req = None;
                    });
                }
            }
        }
        Err(err) => fail_item(&shared_spawn, id, &format!("{err:#}")),
    }
}

#[cfg(feature = "gui")]
#[allow(clippy::too_many_arguments)]
async fn process_single_item(
    shared_spawn: SharedQueue,
    weak_spawn: slint::Weak<AppWindow>,
    gate_spawn: ReviewGate,
    id: u64,
    url: String,
    format: crate::model::OutputFormat,
    skip_existing: bool,
    cancellation: Arc<AtomicBool>,
    output_dir: Option<std::path::PathBuf>,
    pl_index: Option<u32>,
    pl_total: Option<u32>,
) {
    let shared_progress = shared_spawn.clone();
    let weak_progress = weak_spawn.clone();
    let progress: crate::pipeline::ProgressFn =
        Arc::new(move |e: crate::pipeline::ProgressEvent| {
            let _ = update_item(&shared_progress, id, |item| {
                item.progress = e.overall_percent.min(100) as i32;
                if !e.message.trim().is_empty() {
                    item.message = e.message.clone();
                }
            });
            sync_ui(&shared_progress, &weak_progress);
        });
    let shared_h = shared_spawn.clone();
    let weak_h = weak_spawn.clone();
    let gate_h = gate_spawn.clone();
    let review_handler: crate::pipeline::ReviewHandler = Arc::new(move |candidates, hints| {
        let shared_c = shared_h.clone();
        let weak_c = weak_h.clone();
        let gate_c = gate_h.clone();
        Box::pin(async move { review_gate(shared_c, weak_c, gate_c, id, candidates, hints).await })
    });
    let options = crate::pipeline::ProcessOptions {
        output_dir: output_dir
            .clone()
            .unwrap_or_else(crate::pipeline::downloads_dir),
        format,
        id3_version: crate::model::Id3Version::V23,
        playlist_index: pl_index,
        playlist_total: pl_total,
        review: false,
        review_handler: Some(review_handler),
        skip_existing,
        cancellation: Some(cancellation.clone()),
        progress: Some(progress),
        ..Default::default()
    };
    match crate::pipeline::process_single_video(&url, options).await {
        Ok(track) => {
            let artist = track.meta.artist.trim().to_string();
            let title = track.meta.title.trim().to_string();
            let display = if !artist.is_empty() && !title.is_empty() {
                format!("{artist} - {title}")
            } else if !title.is_empty() {
                title
            } else {
                guess_title(&url, ItemKind::Single)
            };
            let filename = track
                .output_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| display.clone());
            {
                let mut st = shared_spawn.lock().expect("queue lock");
                st.overall_status = format!("Saved: {filename}");
            }
            let output_path = track.output_path.clone();
            let _ = update_item(&shared_spawn, id, |item| {
                item.state = ItemState::Done;
                item.progress = 100;
                item.message = "Done".into();
                item.output_path = Some(output_path.clone());
                item.title = display.clone();
            });
        }
        Err(err) => {
            let msg = format!("{err:#}");
            if cancellation.load(Ordering::Relaxed) || msg.contains("skipped: review skipped") {
                let _ = update_item(&shared_spawn, id, |item| {
                    item.state = ItemState::Cancelled;
                    item.message = "Cancelled".into();
                });
            } else {
                fail_item(&shared_spawn, id, &msg);
            }
        }
    }
}

#[cfg(feature = "gui")]
fn try_dispatch(
    shared: &SharedQueue,
    weak: &slint::Weak<AppWindow>,
    rt: &tokio::runtime::Handle,
    gate: &ReviewGate,
) {
    loop {
        let job = {
            let mut st = shared.lock().expect("queue lock");
            if st.active >= MAX_CONCURRENT {
                return;
            }
            let Some(item) = st
                .items
                .iter_mut()
                .find(|i| i.state == ItemState::Waiting && !i.started)
            else {
                return;
            };
            item.started = true;
            item.state = ItemState::Downloading;
            item.message = "Starting…".into();
            let job = (
                item.id,
                item.url.clone(),
                item.kind,
                item.format,
                item.skip_existing,
                item.cancellation.clone(),
                item.output_dir.clone(),
                item.playlist_index,
                item.playlist_total,
            );
            st.active += 1;
            job
        };
        let (id, url, kind, format, skip_existing, cancellation, output_dir, pl_index, pl_total) =
            job;
        sync_ui(shared, weak);

        let shared_spawn = shared.clone();
        let weak_spawn = weak.clone();
        let gate_spawn = gate.clone();
        let rt_spawn = rt.clone();
        rt.spawn(async move {
            match kind {
                ItemKind::Playlist => {
                    process_playlist_item(
                        shared_spawn.clone(),
                        weak_spawn.clone(),
                        id,
                        url,
                        format,
                        skip_existing,
                    )
                    .await;
                }
                ItemKind::PlaylistChoice => {
                    let (tx, rx) = tokio::sync::oneshot::channel::<PlaylistChoice>();
                    {
                        let mut st = shared_spawn.lock().expect("queue lock");
                        st.overall_status =
                            "This link has a video and a playlist — choose in the right panel."
                                .into();
                        if let Some(item) = st.items.iter_mut().find(|i| i.id == id) {
                            item.state = ItemState::PlaylistChoice;
                            item.message = "Video or whole playlist?".into();
                            item.choice_req = Some(ChoiceRequest {
                                tx: Arc::new(Mutex::new(Some(tx))),
                            });
                        }
                        st.selected_id = Some(id);
                    }
                    sync_ui(&shared_spawn, &weak_spawn);
                    match rx.await.unwrap_or(PlaylistChoice::Cancel) {
                        PlaylistChoice::Video => {
                            let stripped = crate::youtube::strip_playlist_from_watch_url(&url);
                            let _ = update_item(&shared_spawn, id, |item| {
                                item.url = stripped.clone();
                                item.kind = ItemKind::Single;
                                item.choice_req = None;
                                item.state = ItemState::Downloading;
                                item.message = "Starting…".into();
                            });
                            process_single_item(
                                shared_spawn.clone(),
                                weak_spawn.clone(),
                                gate_spawn.clone(),
                                id,
                                stripped,
                                format,
                                skip_existing,
                                cancellation.clone(),
                                output_dir.clone(),
                                pl_index,
                                pl_total,
                            )
                            .await;
                        }
                        PlaylistChoice::Playlist => {
                            let _ = update_item(&shared_spawn, id, |item| {
                                item.choice_req = None;
                                item.kind = ItemKind::Playlist;
                                item.state = ItemState::Downloading;
                            });
                            process_playlist_item(
                                shared_spawn.clone(),
                                weak_spawn.clone(),
                                id,
                                url.clone(),
                                format,
                                skip_existing,
                            )
                            .await;
                        }
                        PlaylistChoice::Cancel => {
                            let _ = update_item(&shared_spawn, id, |item| {
                                item.choice_req = None;
                                item.state = ItemState::Cancelled;
                                item.message = "Cancelled".into();
                            });
                        }
                    }
                }
                ItemKind::Single => {
                    process_single_item(
                        shared_spawn.clone(),
                        weak_spawn.clone(),
                        gate_spawn.clone(),
                        id,
                        url,
                        format,
                        skip_existing,
                        cancellation.clone(),
                        output_dir.clone(),
                        pl_index,
                        pl_total,
                    )
                    .await;
                }
            }
            {
                let mut st = shared_spawn.lock().expect("queue lock");
                st.active = st.active.saturating_sub(1);
            }
            sync_ui(&shared_spawn, &weak_spawn);
            try_dispatch(&shared_spawn, &weak_spawn, &rt_spawn, &gate_spawn);
        });
    }
}

#[cfg(feature = "gui")]
fn update_item<F: FnOnce(&mut QueueItem)>(shared: &SharedQueue, id: u64, f: F) -> bool {
    let mut st = shared.lock().expect("queue lock");
    match st.items.iter_mut().find(|i| i.id == id) {
        Some(item) => {
            f(item);
            true
        }
        None => false,
    }
}

#[cfg(feature = "gui")]
fn fail_item(shared: &SharedQueue, id: u64, error: &str) {
    let mut st = shared.lock().expect("queue lock");
    st.overall_status = "Something failed — pick the track on the left to see why.".into();
    if let Some(item) = st.items.iter_mut().find(|i| i.id == id) {
        item.state = ItemState::Failed;
        item.error = Some(error.to_string());
        item.message = error.to_string();
        item.review = None;
        item.playlist_req = None;
        item.choice_req = None;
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
fn open_file(path: &std::path::Path) {
    #[cfg(target_os = "windows")]
    {
        let mut c = std::process::Command::new("explorer");
        c.arg("/select,");
        c.arg(path);
        let _ = c.spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let mut c = std::process::Command::new("open");
        c.arg("-R");
        c.arg(path);
        let _ = c.spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(parent) = path.parent() {
            open_folder(parent);
        }
        return;
    }
    #[cfg(not(any(windows, target_os = "macos", unix)))]
    {
        let _ = path;
    }
}

#[cfg(feature = "gui")]
pub fn run() -> anyhow::Result<()> {
    use crate::model::OutputFormat;
    use std::rc::Rc;

    let mut instance = single_instance::SingleInstance::new("DLYT_SINGLE_INSTANCE")
        .map_err(|e| anyhow::anyhow!("single instance: {e}"))?;
    if !instance.is_single() {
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

    let shared: SharedQueue = Arc::new(Mutex::new(QueueState {
        items: Vec::new(),
        next_id: 1,
        active: 0,
        selected_id: None,
        active_review_id: None,
        overall_status: "Paste a YouTube link to begin.".into(),
    }));
    let gate: ReviewGate = Arc::new(tokio::sync::Mutex::new(()));

    // Check GitHub releases in the background; failures are silent.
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

    // --- Enqueue -----------------------------------------------------------
    let add_from = {
        let shared = shared.clone();
        let gate = gate.clone();
        let weak = app.as_weak();
        let rt_c = rt.clone();
        Rc::new(move |text: String| -> usize {
            let Some(app) = weak.upgrade() else { return 0 };
            let format = if app.get_format_flac() {
                OutputFormat::Flac
            } else {
                OutputFormat::Mp3
            };
            let skip = app.get_skip_existing();
            let added = enqueue_text(&shared, &weak, &rt_c, &gate, &text, format, skip);
            if added == 0 {
                let duplicate = {
                    let st = shared.lock().expect("queue lock");
                    text.split_whitespace().any(|t| {
                        let t = t.trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '>'));
                        st.items.iter().any(|i| i.url == t)
                    })
                };
                if duplicate {
                    app.set_status("That link is already in the queue.".into());
                } else if text.contains("youtube.com/") || text.contains("youtu.be/") {
                    app.set_status("That doesn't look like a complete YouTube link yet.".into());
                }
            }
            added
        })
    };

    {
        let add = add_from.clone();
        let weak = app.as_weak();
        app.on_add_url(move || {
            let Some(app) = weak.upgrade() else { return };
            let text = app.get_url().to_string();
            if text.trim().is_empty() {
                return;
            }
            if add(text) > 0 {
                app.set_url("".into());
            }
        });
    }
    {
        let add = add_from.clone();
        let weak = app.as_weak();
        app.on_url_edited(move |text| {
            let text = text.to_string();
            // Auto-start when a full YouTube URL is pasted/entered.
            if crate::youtube::valid_youtube_url(&text)
                && add(text) > 0
                && let Some(app) = weak.upgrade()
            {
                app.set_url("".into());
            }
        });
    }

    // --- Queue rows ---------------------------------------------------------
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_row_clicked(move |id| {
            {
                let mut st = shared.lock().expect("queue lock");
                st.selected_id = Some(id.max(0) as u64);
            }
            sync_ui(&shared, &weak);
        });
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_row_cancel(move |id| cancel_item(&shared, &weak, id.max(0) as u64));
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        let rt_c = rt.clone();
        let gate_c = gate.clone();
        app.on_row_retry(move |id| retry_item(&shared, &weak, &rt_c, &gate_c, id.max(0) as u64));
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_row_remove(move |id| remove_item(&shared, &weak, id.max(0) as u64));
    }
    {
        let shared = shared.clone();
        app.on_row_open(move |id| {
            let path = {
                let st = shared.lock().expect("queue lock");
                st.items
                    .iter()
                    .find(|i| i.id == id.max(0) as u64)
                    .and_then(|i| i.output_path.clone())
            };
            match path {
                Some(p) => open_file(&p),
                None => open_folder(&crate::pipeline::downloads_dir()),
            }
        });
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_clear_completed(move || {
            {
                let mut st = shared.lock().expect("queue lock");
                st.items.retain(|i| {
                    !matches!(
                        i.state,
                        ItemState::Done | ItemState::Failed | ItemState::Cancelled
                    )
                });
                if !st
                    .selected_id
                    .map(|sid| st.items.iter().any(|i| i.id == sid))
                    .unwrap_or(false)
                {
                    st.selected_id = st.items.last().map(|i| i.id);
                }
            }
            sync_ui(&shared, &weak);
        });
    }
    app.on_open_downloads(|| {
        let dir = crate::pipeline::downloads_dir();
        let _ = std::fs::create_dir_all(&dir);
        open_folder(&dir);
    });

    // Selected-item detail actions.
    {
        let shared = shared.clone();
        app.on_open_selected(move || {
            let path = {
                let st = shared.lock().expect("queue lock");
                st.selected_id
                    .and_then(|sid| st.items.iter().find(|i| i.id == sid))
                    .and_then(|i| i.output_path.clone())
            };
            match path {
                Some(p) => open_file(&p),
                None => open_folder(&crate::pipeline::downloads_dir()),
            }
        });
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        let rt_c = rt.clone();
        let gate_c = gate.clone();
        app.on_retry_selected(move || {
            let sid = {
                let st = shared.lock().expect("queue lock");
                st.selected_id
            };
            if let Some(id) = sid {
                retry_item(&shared, &weak, &rt_c, &gate_c, id);
            }
        });
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_cancel_selected(move || {
            let sid = {
                let st = shared.lock().expect("queue lock");
                st.selected_id
            };
            if let Some(id) = sid {
                cancel_item(&shared, &weak, id);
            }
        });
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_remove_selected(move || {
            let sid = {
                let st = shared.lock().expect("queue lock");
                st.selected_id
            };
            if let Some(id) = sid {
                remove_item(&shared, &weak, id);
            }
        });
    }

    // --- Review pane ---------------------------------------------------------
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_select(move |index| {
            let picked = {
                let mut st = shared.lock().expect("queue lock");
                let rid = st.active_review_id;
                let item = rid.and_then(|rid| st.items.iter_mut().find(|i| i.id == rid));
                match item.and_then(|i| i.review.as_mut()) {
                    Some(rev) => {
                        let i =
                            index.clamp(0, rev.candidates.len().saturating_sub(1) as i32) as usize;
                        rev.selected_idx = i as i32;
                        rev.selected_meta = rev.candidates[i].meta.clone();
                        Some((rev.selected_meta.clone(), rev.candidates.get(i).cloned()))
                    }
                    None => None,
                }
            };
            if let (Some((meta, scored)), Some(app)) = (picked, weak.upgrade()) {
                app.set_selected(index.max(0));
                fill_review_pane(&app, &meta, scored.as_ref());
            }
        });
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_source_hint(move || {
            let picked = {
                let mut st = shared.lock().expect("queue lock");
                let rid = st.active_review_id;
                let item = rid.and_then(|rid| st.items.iter_mut().find(|i| i.id == rid));
                match item.and_then(|i| i.review.as_mut()) {
                    Some(rev) => {
                        rev.selected_idx = -1;
                        rev.selected_meta = rev.source_meta.clone();
                        Some(rev.selected_meta.clone())
                    }
                    None => None,
                }
            };
            if let (Some(meta), Some(app)) = (picked, weak.upgrade()) {
                app.set_selected(-1);
                fill_review_pane(&app, &meta, None);
                app.set_selected_details(format!("{} | source hints", meta.source).into());
            }
        });
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_review_accept(move || {
            let base = {
                let st = shared.lock().expect("queue lock");
                st.active_review_id
                    .and_then(|rid| st.items.iter().find(|i| i.id == rid))
                    .and_then(|i| i.review.as_ref())
                    .map(|r| r.selected_meta.clone())
            };
            if let (Some(mut meta), Some(app)) = (base, weak.upgrade()) {
                apply_review_fields(&app, &mut meta);
                finish_review(&shared, &weak, ReviewDecision::UseSelection(meta));
            }
        });
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_review_recommended(move || {
            finish_review_recommended(&shared, &weak);
        });
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_review_skip(move || {
            finish_review(&shared, &weak, ReviewDecision::Skip);
        });
    }

    // --- Playlist pick pane ---------------------------------------------------
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_pl_toggle(move |idx, checked| {
            {
                let mut st = shared.lock().expect("queue lock");
                let item = st.items.iter_mut().find(|i| i.playlist_req.is_some());
                if let Some(item) = item
                    && let Some(req) = item.playlist_req.as_mut()
                    && let Some(slot) = req.selected.get_mut(idx.max(0) as usize)
                {
                    *slot = checked;
                }
            }
            sync_ui(&shared, &weak);
        });
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_pl_select_all(move || {
            {
                let mut st = shared.lock().expect("queue lock");
                if let Some(item) = st.items.iter_mut().find(|i| i.playlist_req.is_some())
                    && let Some(req) = item.playlist_req.as_mut()
                {
                    req.selected.iter_mut().for_each(|s| *s = true);
                }
            }
            sync_ui(&shared, &weak);
        });
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_pl_select_none(move || {
            {
                let mut st = shared.lock().expect("queue lock");
                if let Some(item) = st.items.iter_mut().find(|i| i.playlist_req.is_some())
                    && let Some(req) = item.playlist_req.as_mut()
                {
                    req.selected.iter_mut().for_each(|s| *s = false);
                }
            }
            sync_ui(&shared, &weak);
        });
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_pl_accept(move || {
            let payload = {
                let mut st = shared.lock().expect("queue lock");
                let item = st.items.iter_mut().find(|i| i.playlist_req.is_some());
                match item.and_then(|i| i.playlist_req.as_ref()) {
                    Some(req) => {
                        let chosen: Vec<crate::youtube::PlaylistEntry> = req
                            .entries
                            .iter()
                            .zip(req.selected.iter())
                            .filter(|(_, sel)| **sel)
                            .map(|(e, _)| e.clone())
                            .collect();
                        let tx = req.tx.lock().ok().and_then(|mut s| s.take());
                        Some((tx, chosen))
                    }
                    None => None,
                }
            };
            if let Some((Some(tx), chosen)) = payload {
                let _ = tx.send(Some(chosen));
            }
            sync_ui(&shared, &weak);
        });
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_pl_cancel(move || {
            let tx = {
                let mut st = shared.lock().expect("queue lock");
                st.items
                    .iter_mut()
                    .find(|i| i.playlist_req.is_some())
                    .and_then(|i| i.playlist_req.as_ref())
                    .and_then(|r| r.tx.lock().ok())
                    .and_then(|mut s| s.take())
            };
            if let Some(tx) = tx {
                let _ = tx.send(None);
            }
            sync_ui(&shared, &weak);
        });
    }

    // --- Playlist choice pane -----------------------------------------------
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_pl_choice_video(move || resolve_choice(&shared, &weak, PlaylistChoice::Video));
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_pl_choice_playlist(move || resolve_choice(&shared, &weak, PlaylistChoice::Playlist));
    }
    {
        let shared = shared.clone();
        let weak = app.as_weak();
        app.on_pl_choice_cancel(move || resolve_choice(&shared, &weak, PlaylistChoice::Cancel));
    }

    // --- Update banner ---------------------------------------------------------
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
        app.set_status("Downloading update…".into());
        let weak_done = weak_update_now.clone();
        rt.spawn(async move {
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

    sync_ui(&shared, &app.as_weak());
    tokio::task::block_in_place(|| app.run())?;
    Ok(())
}
