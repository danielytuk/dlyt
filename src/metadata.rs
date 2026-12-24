use crate::matching::*;
use crate::model::*;
use crate::providers::{self, FALLBACK_ORDER};
use crate::scoring::{self, ScoringOptions};
use anyhow::Result;
use futures::future::BoxFuture;
use reqwest::Client;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Default)]
pub struct DuplicateRegistry {
    pub keys: Arc<Mutex<BTreeSet<String>>>,
    pub results: Arc<Mutex<std::collections::BTreeMap<String, TrackMeta>>>,
}

impl DuplicateRegistry {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn already_processed(&self, key: &str) -> bool {
        !key.is_empty() && self.keys.lock().map(|x| x.contains(key)).unwrap_or(false)
    }
    pub fn mark_processed(&self, key: &str) {
        if !key.is_empty()
            && let Ok(mut k) = self.keys.lock()
        {
            k.insert(key.to_string());
        }
    }
    pub fn cached_result(&self, key: &str) -> Option<TrackMeta> {
        if key.is_empty() {
            return None;
        }
        self.results.lock().ok()?.get(key).cloned()
    }
    pub fn mark_result(&self, key: &str, meta: TrackMeta) {
        if key.is_empty() {
            return;
        }
        self.mark_processed(key);
        if let Ok(mut results) = self.results.lock() {
            results.insert(key.to_string(), meta);
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AlbumCache {
    pub tracks: Arc<Mutex<std::collections::BTreeMap<String, Vec<TrackMeta>>>>,
    pub active_album_keys: Arc<Mutex<BTreeSet<String>>>,
}
impl AlbumCache {
    pub fn new() -> Self {
        Self::default()
    }
}

pub struct MetadataEngine {
    pub client: Client,
    pub disabled_providers: BTreeSet<Provider>,
    pub learning: crate::learning::LearningStore,
}

trait RecognitionBackend: Send + Sync {
    fn recognize<'a>(&'a self, stereo_44k: &'a [f32]) -> BoxFuture<'a, Result<Vec<TrackMeta>>>;
    fn search<'a>(
        &'a self,
        provider: Provider,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<TrackMeta>>>;
}

struct DefaultBackend<'a> {
    client: &'a Client,
}

impl RecognitionBackend for DefaultBackend<'_> {
    fn recognize<'a>(&'a self, stereo_44k: &'a [f32]) -> BoxFuture<'a, Result<Vec<TrackMeta>>> {
        Box::pin(async move { providers::shazam::recognize_stereo_44k(stereo_44k).await })
    }

    fn search<'a>(
        &'a self,
        provider: Provider,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<TrackMeta>>> {
        Box::pin(
            async move { providers::search_provider(self.client, provider, query, limit).await },
        )
    }
}

impl MetadataEngine {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            disabled_providers: BTreeSet::new(),
            learning: crate::learning::load(),
        }
    }

    pub async fn identify(&self, hints: SourceHints, stereo_44k: &[f32]) -> MetadataResult {
        self.identify_with_review(hints, stereo_44k, false, None)
            .await
    }

    pub async fn identify_with_review(
        &self,
        hints: SourceHints,
        stereo_44k: &[f32],
        review: bool,
        duplicates: Option<&DuplicateRegistry>,
    ) -> MetadataResult {
        let backend = DefaultBackend {
            client: &self.client,
        };
        self.identify_with_backend(hints, stereo_44k, review, duplicates, &backend)
            .await
    }

    async fn identify_with_backend(
        &self,
        hints: SourceHints,
        stereo_44k: &[f32],
        review: bool,
        duplicates: Option<&DuplicateRegistry>,
        backend: &dyn RecognitionBackend,
    ) -> MetadataResult {
        let mut diagnostics = Vec::new();
        let mut candidates = Vec::new();
        let mut queried = Vec::new();
        let mut stop_reason = String::new();

        // Duplicate work sharing. We still render separate outputs; only metadata provider work is shared.
        let duplicate_key = duplicate_key(&hints);
        if let Some(dups) = duplicates
            && dups.already_processed(&duplicate_key)
        {
            diagnostics.push(format!(
                "duplicate track metadata reuse key={duplicate_key}"
            ));
        }

        // Requirement: Shazam is always submitted first.
        match backend.recognize(stereo_44k).await {
            Ok(mut shazam_meta) => {
                diagnostics.push(format!(
                    "Shazam returned {} candidate(s)",
                    shazam_meta.len()
                ));
                for m in shazam_meta.drain(..) {
                    let mut m = m;
                    decorate_candidate(&mut m, &hints, Provider::Shazam);
                    candidates.push(m);
                }
            }
            Err(err) => diagnostics.push(format!("Shazam error (nonfatal): {err}")),
        }
        queried.push(Provider::Shazam.into());

        let fresh_shazam: Vec<TrackMeta> = candidates
            .iter()
            .filter(|c| c.provider() == Provider::Shazam)
            .cloned()
            .collect();
        if let Some(dups) = duplicates
            && let Some(mut cached) = dups.cached_result(&duplicate_key).filter(|_| !review)
        {
            if fresh_shazam.is_empty() {
                // Cached metadata can only be reused when it agrees with a fresh Shazam
                // result. With no usable Shazam match, secondary providers must still run.
                diagnostics
                    .push("duplicate track has no fresh Shazam match; continuing lookup".into());
            } else {
                let differs = fresh_shazam.iter().any(|fresh| {
                    normalize_text(&fresh.title) != normalize_text(&cached.title)
                        || normalize_text(&fresh.artist) != normalize_text(&cached.artist)
                });
                if !differs {
                    diagnostics.push(
                        "duplicate track stops after mandatory Shazam; cached metadata reused"
                            .into(),
                    );
                    cached.source_url = hints.source_url.clone();
                    return MetadataResult {
                        chosen: Some(cached),
                        candidates: Vec::new(),
                        auto_filled: true,
                        queried_providers: queried,
                        diagnostics,
                        stop_reason: "duplicate_track".into(),
                    };
                }
                diagnostics.push(
                    "duplicate track cached metadata differs from fresh Shazam; continuing lookup"
                        .into(),
                );
            }
        }

        // Source hints are retained as incomplete candidate, clearly marked.
        let source_hint = source_hint_candidate(&hints);
        if source_hint.has_core_identity() {
            candidates.push(source_hint);
        }

        let mut providers_left: Vec<Provider> = FALLBACK_ORDER
            .iter()
            .copied()
            .filter(|p| !self.disabled_providers.contains(p))
            .collect();

        while !providers_left.is_empty() {
            let scored = score(&candidates, &hints, &self.learning);
            if query_should_stop(&scored, CONFIDENCE_THRESHOLD) {
                stop_reason = scoring::stop_reason(&scored, CONFIDENCE_THRESHOLD);
                break;
            }
            // A confident derived version candidate (original match adapted
            // to the declared remix/version) also stops the provider search.
            if derive_version_candidate(&scored, &hints, &self.learning)
                .map(|d| d.score.match_confidence >= CONFIDENCE_THRESHOLD)
                .unwrap_or(false)
            {
                diagnostics
                    .push("derived version candidate confident; stopping provider search".into());
                stop_reason = "derived_version_confident".into();
                break;
            }

            let provider = providers_left.remove(0);
            let best = scored.first().map(|c| c.meta.clone());
            let query = providers::query_from_hints(&hints, best.as_ref());
            if query.trim().is_empty() {
                diagnostics.push(format!("{} skipped: empty query", provider.name()));
                continue;
            }

            diagnostics.push(format!("{} query: {query}", provider.name()));
            queried.push(provider.into());
            match backend.search(provider, &query, 12).await {
                Ok(results) => {
                    let n = results.len();
                    diagnostics.push(format!("{} returned {n} candidate(s)", provider.name()));
                    for mut m in results {
                        decorate_candidate(&mut m, &hints, provider);
                        candidates.push(m);
                    }
                }
                Err(err) => {
                    diagnostics.push(format!("{} error (nonfatal): {err}", provider.name()))
                }
            }
        }

        let mut scored = score(&candidates, &hints, &self.learning);
        if let Some(derived) = derive_version_candidate(&scored, &hints, &self.learning) {
            diagnostics.push("derived version candidate from original match".into());
            scored.insert(0, derived);
        }
        if stop_reason.is_empty() {
            stop_reason = scoring::stop_reason(&scored, CONFIDENCE_THRESHOLD);
        }
        let auto_filled = scored
            .first()
            .map(|b| {
                b.score.match_confidence >= CONFIDENCE_THRESHOLD
                    && b.score.blocking_conflicts.is_empty()
            })
            .unwrap_or(false);
        let mut chosen = if scored.is_empty() {
            None
        } else {
            Some(scoring::merge_top_candidate(&scored, None))
        };

        if let Some(m) = chosen.as_mut() {
            m.source_url = hints.source_url.clone();
            if m.source.is_empty() {
                m.source = m.provider().name().into();
            }
            if m.album_artist.trim().is_empty() {
                m.album_artist = m.artist.clone();
            }
            let (artwork, lyrics) = tokio::join!(
                fetch_artwork_if_needed(&self.client, m),
                fetch_lyrics_if_needed(&self.client, m)
            );
            if let Some(art) = artwork {
                m.artwork = Some(art);
            }
            if let Some(text) = lyrics {
                m.lyrics = text;
            }
            // Conservative cross-provider merge only for matching independently verified sources.
            let merged_meta = scoring::merge_top_candidate(&scored, None);
            m.extra_fields
                .entry("match_explanation".into())
                .or_insert_with(|| {
                    merged_meta
                        .extra_fields
                        .get("match_explanation")
                        .cloned()
                        .unwrap_or_default()
                });
            // The merge above may have refilled fields from the original
            // recording; derived version candidates must keep them cleared.
            if m.provenance.contains_key("derived_from_original") {
                strip_recording_identity(m);
                m.album.clear();
                m.track_number.clear();
                m.track_total.clear();
                m.disc_number.clear();
                m.disc_total.clear();
            }
        }

        if let Some(dups) = duplicates {
            if let Some(confirmed) = chosen.clone() {
                dups.mark_result(&duplicate_key, confirmed);
            } else {
                dups.mark_processed(&duplicate_key);
            }
        }
        if review {
            diagnostics.push("editable review requested".into());
        }

        MetadataResult {
            chosen,
            candidates: scored,
            auto_filled,
            queried_providers: queried,
            diagnostics,
            stop_reason,
        }
    }
}

fn score(
    candidates: &[TrackMeta],
    hints: &SourceHints,
    learning: &crate::learning::LearningStore,
) -> Vec<ScoredCandidate> {
    let learned = crate::learning::adjustment_for(
        candidates.first().unwrap_or(&TrackMeta::default()),
        hints,
        learning,
    );
    let opts = ScoringOptions {
        learned_adjustment: learned,
        ..ScoringOptions::default()
    };
    scoring::score_candidates_with_options(candidates.to_vec(), hints, opts)
}

fn query_should_stop(candidates: &[ScoredCandidate], threshold: f32) -> bool {
    let Some(best) = candidates.first() else {
        return false;
    };
    let no_blocking = best.score.blocking_conflicts.is_empty();
    no_blocking
        && (best.score.match_confidence >= threshold
            || best.score.hard_identity_match
            || scoring::has_two_independent_source_agreement(candidates))
}

/// Extra-field/provenance keys that identify one specific recording/release
/// and must never be inherited from the original recording onto a different
/// version (remix, live, ...) of the same song.
const RECORDING_IDENTITY_KEYS: &[&str] = &[
    "isrc",
    "barcode",
    "upc",
    "ean",
    "catalog",
    "catalog_number",
    "catalogno",
    "catalog_no",
    "label_code",
    "grid",
    "release_id",
];

fn is_recording_identity_key(key: &str) -> bool {
    RECORDING_IDENTITY_KEYS
        .iter()
        .any(|k| key.eq_ignore_ascii_case(k))
}

/// Clear recording-specific identifiers (ISRC, provider IDs, barcode-style
/// extra fields) while keeping descriptive metadata.
pub fn strip_recording_identity(m: &mut TrackMeta) {
    m.isrc.clear();
    m.provider_ids.clear();
    m.extra_fields.retain(|k, _| !is_recording_identity_key(k));
    m.provenance.retain(|k, _| !is_recording_identity_key(k));
}

/// Build a candidate for a version (remix/live/...) the source title declares
/// but no provider matched directly: take the best match for the underlying
/// original song, apply the source version suffix and remixer credit, keep
/// descriptive metadata, and clear recording-specific identity (ISRC,
/// provider IDs, album/track/disc numbering). Returns `None` when the source
/// declares no identity version, a true version match already exists at
/// confidence threshold, or no plausible original match exists.
pub fn derive_version_candidate(
    scored: &[ScoredCandidate],
    hints: &SourceHints,
    learning: &crate::learning::LearningStore,
) -> Option<ScoredCandidate> {
    let source_title = if hints.parsed_title.trim().is_empty() {
        hints.raw_title.as_str()
    } else {
        hints.parsed_title.as_str()
    };
    let suffix = crate::matching::source_version_suffix(source_title)
        .or_else(|| crate::matching::source_version_suffix(&hints.raw_title))?;

    // A confident true version match needs no derivation.
    let has_true_match = scored.iter().any(|c| {
        c.score.match_confidence >= CONFIDENCE_THRESHOLD
            && c.score.blocking_conflicts.is_empty()
            && !crate::matching::has_blocking_version_conflict(source_title, &c.meta.title)
    });
    if has_true_match {
        return None;
    }

    // Base pool: originals (no identity version of their own).
    let pool: Vec<&TrackMeta> = scored
        .iter()
        .map(|c| &c.meta)
        .filter(|m| crate::matching::identity_version_tags(&m.title).is_empty())
        .collect();
    if pool.is_empty() {
        return None;
    }
    let stripped_pool: Vec<TrackMeta> = pool
        .iter()
        .map(|m| {
            let mut c = (*m).clone();
            c.title = crate::matching::strip_identity_version_suffix(&c.title);
            c
        })
        .collect();

    let mut base_hints = hints.clone();
    base_hints.parsed_title = crate::matching::strip_identity_version_suffix(source_title);
    let base_scored = score(&stripped_pool, &base_hints, learning);
    let best = base_scored
        .iter()
        .find(|c| c.score.blocking_conflicts.is_empty())?;
    if best.score.match_confidence < 0.50 {
        return None;
    }
    let original = pool.iter().find(|m| {
        normalize_text(&crate::matching::strip_identity_version_suffix(&m.title))
            == normalize_text(&best.meta.title)
            && normalize_text(&m.artist) == normalize_text(&best.meta.artist)
            && m.provider() == best.meta.provider()
    })?;

    let mut meta = (*original).clone();
    let base_title = crate::matching::strip_identity_version_suffix(&meta.title);
    meta.title = format!("{base_title} {suffix}").trim().to_string();
    if meta.remixer.trim().is_empty()
        && let Some(remixer) = crate::matching::extract_remixer(source_title)
            .or_else(|| crate::matching::extract_remixer(&hints.raw_title))
    {
        meta.remixer = remixer;
    }
    // Descriptive fields carry over; recording identity does not.
    meta.album.clear();
    meta.track_number.clear();
    meta.track_total.clear();
    meta.disc_number.clear();
    meta.disc_total.clear();
    strip_recording_identity(&mut meta);
    meta.confidence = best.score.match_confidence;
    meta.provenance.insert(
        "derived_from_original".into(),
        format!("{} (original recording match)", meta.provider().name()),
    );
    let note =
        "Derived from the original recording; ISRC/provider IDs and album/track numbers cleared";
    if !meta.conflicts.iter().any(|c| c == note) {
        meta.conflicts.push(note.to_string());
    }

    Some(ScoredCandidate {
        meta,
        score: CandidateScore {
            match_confidence: best.score.match_confidence,
            evidence_tier: MatchTier::for_score(best.score.match_confidence),
            field_confidence: best.score.field_confidence.clone(),
            match_margin: best.score.match_margin,
            independent_agreements: best.score.independent_agreements,
            hard_identity_match: false,
            blocking_conflicts: Vec::new(),
            conflicts: vec![note.to_string()],
            explanation: vec![format!(
                "Original-song match at {:.0}% adapted to the declared version in the source title",
                best.score.match_confidence * 100.0
            )],
            completeness: best.score.completeness,
            provider: best.meta.provider().into(),
        },
    })
}

pub fn source_hint_candidate(hints: &SourceHints) -> TrackMeta {
    let raw = hints.raw_title.trim();
    let title = if hints.parsed_title.trim().is_empty() {
        raw
    } else {
        hints.parsed_title.trim()
    };
    let artist = if hints.parsed_artist.trim().is_empty() {
        hints.channel.trim().trim_end_matches(" - Topic")
    } else {
        hints.parsed_artist.trim()
    };
    let mut m = TrackMeta::new(Provider::YouTubeTitle);
    m.title = title.to_string();
    m.artist = artist.to_string();
    m.album_artist = artist.to_string();
    if let Some(remixer) =
        crate::matching::extract_remixer(title).or_else(|| crate::matching::extract_remixer(raw))
    {
        m.remixer = remixer;
    }
    m.source = Provider::YouTubeTitle.name().into();
    m.source_url = hints.source_url.clone();
    m.provenance.insert("title".into(), "source_hint".into());
    m.provenance.insert("artist".into(), "source_hint".into());
    if let Some(album) = hints
        .existing_tags
        .get("album")
        .filter(|x| !x.trim().is_empty())
    {
        m.album = clean_album_name(album);
        m.album_artist = artist.to_string();
        m.provenance.insert("album".into(), "source_hint".into());
    }
    if let Some(isrc) = hints
        .existing_tags
        .get("isrc")
        .filter(|x| !x.trim().is_empty())
    {
        m.isrc = isrc.clone();
    }
    if !hints.source_id.is_empty() {
        m.provider_ids
            .insert("youtube".into(), hints.source_id.clone());
    }
    m
}

#[allow(clippy::too_many_arguments)]
pub fn hints_from_title(
    raw_title: &str,
    channel: &str,
    source_url: &str,
    source_id: &str,
    duration_seconds: Option<f32>,
    playlist_title: &str,
    playlist_index: Option<u32>,
    playlist_total: Option<u32>,
) -> SourceHints {
    let (parsed_artist, parsed_title) = parse_youtube_title(raw_title);
    SourceHints {
        source_url: source_url.into(),
        source_type: "youtube".into(),
        raw_title: raw_title.into(),
        parsed_artist,
        parsed_title,
        channel: channel.trim().trim_end_matches(" - Topic").into(),
        description: String::new(),
        playlist_title: playlist_title.into(),
        playlist_index,
        playlist_total,
        duration_seconds,
        filename: String::new(),
        existing_tags: Default::default(),
        source_id: source_id.into(),
        language: String::new(),
    }
}

pub fn decorate_candidate(m: &mut TrackMeta, hints: &SourceHints, provider: Provider) {
    m.set_provider(provider);
    if m.source.trim().is_empty() {
        m.source = provider.name().into();
    }
    if m.source_url.trim().is_empty() {
        m.source_url = hints.source_url.clone();
    }
    m.provenance
        .entry("provider".into())
        .or_insert_with(|| provider.name().into());
    if !m.artist.is_empty() && m.album_artist.trim().is_empty() {
        m.album_artist = m.artist.clone();
    }
    m.album = clean_album_name(&m.album);
    m.extra_fields
        .entry("duration_seconds".into())
        .or_insert_with(|| hints.duration_seconds.unwrap_or(0.0).to_string());
}

async fn fetch_artwork_if_needed(client: &Client, m: &TrackMeta) -> Option<Artwork> {
    if m.artwork.is_some() || m.artwork_url.trim().is_empty() {
        return None;
    }
    providers::fetch_artwork(client, &m.artwork_url).await.ok()
}

async fn fetch_lyrics_if_needed(client: &Client, m: &TrackMeta) -> Option<String> {
    if !m.lyrics.trim().is_empty() {
        return None;
    }
    let lyrics_id = m
        .extra_fields
        .get("lyrics_id")
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())?;
    providers::jiosaavn::lyrics(client, lyrics_id)
        .await
        .ok()
        .filter(|lyrics| !lyrics.trim().is_empty())
}

pub async fn ensure_artwork(m: &mut TrackMeta) {
    if m.artwork.is_some() || m.artwork_url.trim().is_empty() {
        return;
    }
    let client = match providers::http_client() {
        Ok(c) => c,
        Err(_) => return,
    };
    if let Some(art) = fetch_artwork_if_needed(&client, m).await {
        m.artwork = Some(art);
    }
}

pub async fn ensure_lyrics(m: &mut TrackMeta) {
    if !m.lyrics.trim().is_empty() {
        return;
    }
    let client = match providers::http_client() {
        Ok(c) => c,
        Err(_) => return,
    };
    if let Some(text) = fetch_lyrics_if_needed(&client, m).await {
        m.lyrics = text;
    }
}

pub fn duplicate_key(hints: &SourceHints) -> String {
    if !hints.source_id.is_empty() {
        return format!("source:{}", hints.source_id);
    }
    if !hints.source_url.is_empty() {
        return format!("url:{}", hints.source_url);
    }
    format!(
        "{}|{}|{}",
        normalize_text(&hints.parsed_artist),
        normalize_text(&hints.parsed_title),
        hints
            .duration_seconds
            .map(|x| (x / 3.0).round() as i32)
            .unwrap_or(0)
    )
}

pub async fn enrich_after_user_choice(
    chosen: &TrackMeta,
    other_sources: &[TrackMeta],
    hints: &SourceHints,
) -> Result<TrackMeta> {
    // Explicit current user choice has precedence. Other providers may only fill empty,
    // non-conflicting fields; they cannot overwrite user edits.
    let mut merged = chosen.clone();
    for other in other_sources {
        if !other.has_core_identity()
            || other.provider() == chosen.provider() && other.source == chosen.source
        {
            continue;
        }
        let matching = meta_match(&merged, other)
            || title_similarity(&merged.title, &other.title) >= 0.80
                && artist_similarity(&merged.artist, &other.artist) >= 0.70;
        if matching {
            merged = merge_meta_scoped(&merged, other, false, false);
        }
    }
    merged.source_url = if chosen.source_url.is_empty() {
        hints.source_url.clone()
    } else {
        chosen.source_url.clone()
    };
    merged.album = clean_album_name(&merged.album);
    if merged.album_artist.trim().is_empty() {
        merged.album_artist = merged.artist.clone();
    }
    ensure_artwork(&mut merged).await;
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Provider, SourceHints, TrackMeta};
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    struct MockBackend {
        calls: Mutex<Vec<String>>,
        shazam: Vec<TrackMeta>,
        shazam_fails: bool,
        search_results: BTreeMap<Provider, Vec<TrackMeta>>,
    }

    impl MockBackend {
        fn new(shazam: Vec<TrackMeta>, shazam_fails: bool) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                shazam,
                shazam_fails,
                search_results: BTreeMap::new(),
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl RecognitionBackend for MockBackend {
        fn recognize<'a>(
            &'a self,
            _stereo_44k: &'a [f32],
        ) -> BoxFuture<'a, Result<Vec<TrackMeta>>> {
            self.calls.lock().unwrap().push("recognize".into());
            let result = if self.shazam_fails {
                Err(anyhow::anyhow!("recognition unavailable"))
            } else {
                Ok(self.shazam.clone())
            };
            Box::pin(async move { result })
        }

        fn search<'a>(
            &'a self,
            provider: Provider,
            query: &'a str,
            _limit: usize,
        ) -> BoxFuture<'a, Result<Vec<TrackMeta>>> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("search:{}:{query}", provider.name()));
            let results = self
                .search_results
                .get(&provider)
                .cloned()
                .unwrap_or_default();
            Box::pin(async move { Ok(results) })
        }
    }

    fn engine() -> MetadataEngine {
        MetadataEngine {
            client: Client::new(),
            disabled_providers: BTreeSet::new(),
            learning: crate::learning::LearningStore::default(),
        }
    }

    fn sample_hints() -> SourceHints {
        hints_from_title(
            "Tally Hall - Greener (Official Video)",
            "Tally Hall",
            "https://www.youtube.com/watch?v=abcdef",
            "abcdef",
            Some(180.0),
            "",
            None,
            None,
        )
    }

    fn confident_shazam_match() -> TrackMeta {
        let mut m = TrackMeta::new(Provider::Shazam);
        m.title = "Greener".into();
        m.artist = "Tally Hall".into();
        m.album = "Marvin's Marvelous Mechanical Museum".into();
        m.album_artist = m.artist.clone();
        m.extra_fields
            .insert("duration_seconds".into(), "180".into());
        m
    }

    #[tokio::test]
    async fn shazam_runs_first_then_title_fallback_queries_secondary_providers() {
        let backend = MockBackend::new(Vec::new(), false);
        let result = engine()
            .identify_with_backend(sample_hints(), &[0.0; 8820], false, None, &backend)
            .await;
        let calls = backend.calls();
        assert_eq!(calls.first().map(String::as_str), Some("recognize"));
        assert_eq!(calls.len(), 1 + FALLBACK_ORDER.len());
        for (idx, provider) in FALLBACK_ORDER.iter().enumerate() {
            assert_eq!(
                calls[idx + 1],
                format!("search:{}:Tally Hall Greener", provider.name())
            );
        }
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.contains("Shazam returned 0"))
        );
    }

    #[tokio::test]
    async fn shazam_error_still_runs_title_fallback_queries() {
        let backend = MockBackend::new(Vec::new(), true);
        let result = engine()
            .identify_with_backend(sample_hints(), &[0.0; 8820], false, None, &backend)
            .await;
        let calls = backend.calls();
        assert_eq!(calls.first().map(String::as_str), Some("recognize"));
        assert_eq!(calls.len(), 1 + FALLBACK_ORDER.len());
        assert!(
            calls[1..]
                .iter()
                .all(|c| c.ends_with(":Tally Hall Greener"))
        );
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.contains("Shazam error (nonfatal)"))
        );
    }

    #[tokio::test]
    async fn confident_shazam_match_stops_before_secondary_providers() {
        let backend = MockBackend::new(vec![confident_shazam_match()], false);
        let result = engine()
            .identify_with_backend(sample_hints(), &[0.0; 8820], false, None, &backend)
            .await;
        assert_eq!(backend.calls(), vec!["recognize".to_string()]);
        assert!(result.auto_filled);
        let chosen = result
            .chosen
            .expect("confident Shazam match should be chosen");
        assert_eq!(chosen.provider(), Provider::Shazam);
        assert_eq!(result.queried_providers, vec![Provider::Shazam.into()]);
    }

    #[tokio::test]
    async fn cached_duplicate_still_submits_shazam_first() {
        let hints = sample_hints();
        let duplicates = DuplicateRegistry::new();
        duplicates.mark_result(&duplicate_key(&hints), confident_shazam_match());
        let backend = MockBackend::new(vec![confident_shazam_match()], false);
        let result = engine()
            .identify_with_backend(hints, &[0.0; 8820], false, Some(&duplicates), &backend)
            .await;
        assert_eq!(backend.calls(), vec!["recognize".to_string()]);
        assert_eq!(result.stop_reason, "duplicate_track");
        assert_eq!(result.queried_providers, vec![Provider::Shazam.into()]);
        assert_eq!(result.chosen.unwrap().title, "Greener");
    }

    #[tokio::test]
    async fn cached_duplicate_without_fresh_shazam_still_runs_fallback() {
        let hints = sample_hints();
        let duplicates = DuplicateRegistry::new();
        duplicates.mark_result(&duplicate_key(&hints), confident_shazam_match());
        let backend = MockBackend::new(Vec::new(), false);
        let result = engine()
            .identify_with_backend(hints, &[0.0; 8820], false, Some(&duplicates), &backend)
            .await;
        let calls = backend.calls();
        assert_eq!(calls.first().map(String::as_str), Some("recognize"));
        assert_eq!(calls.len(), 1 + FALLBACK_ORDER.len());
        for (idx, provider) in FALLBACK_ORDER.iter().enumerate() {
            assert_eq!(
                calls[idx + 1],
                format!("search:{}:Tally Hall Greener", provider.name())
            );
        }
        assert_ne!(result.stop_reason, "duplicate_track");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.contains("no fresh Shazam match; continuing lookup"))
        );
    }
}
