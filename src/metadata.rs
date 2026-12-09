use crate::matching::*;
use crate::model::*;
use crate::providers::{self, FALLBACK_ORDER};
use crate::scoring::{self, ScoringOptions};
use anyhow::Result;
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
        if !key.is_empty() {
            if let Ok(mut k) = self.keys.lock() {
                k.insert(key.to_string());
            }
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
        let mut diagnostics = Vec::new();
        let mut candidates = Vec::new();
        let mut queried = Vec::new();
        let mut stop_reason = String::new();

        // Duplicate work sharing. We still render separate outputs; only metadata provider work is shared.
        let duplicate_key = duplicate_key(&hints);
        if let Some(dups) = duplicates {
            if dups.already_processed(&duplicate_key) {
                diagnostics.push(format!(
                    "duplicate track metadata reuse key={duplicate_key}"
                ));
            }
        }

        // Requirement: Shazam is always submitted first.
        match providers::shazam::recognize_stereo_44k(stereo_44k).await {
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

        if let Some(dups) = duplicates {
            if let Some(mut cached) = dups.cached_result(&duplicate_key).filter(|_| !review) {
                diagnostics.push(
                    "duplicate track stops after mandatory Shazam; cached metadata reused".into(),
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
            let scored = score(&candidates, &hints, &diagnostics);
            if query_should_stop(&scored, CONFIDENCE_THRESHOLD) {
                stop_reason = scoring::stop_reason(&scored, CONFIDENCE_THRESHOLD);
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
            match providers::search_provider(&self.client, provider, &query, 12).await {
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

        let scored = score(&candidates, &hints, &diagnostics);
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
            if !m.source.is_empty() {
            } else {
                m.source = m.provider().name().into();
            }
            if m.album_artist.trim().is_empty() {
                m.album_artist = m.artist.clone();
            }
            ensure_artwork(m).await;
            ensure_lyrics(m).await;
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
    _diagnostics: &[String],
) -> Vec<ScoredCandidate> {
    let learned = crate::learning::adjustment_for(
        candidates
            .first()
            .map(|x| x)
            .unwrap_or(&TrackMeta::default()),
        hints,
        &crate::learning::load(),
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

pub async fn ensure_artwork(m: &mut TrackMeta) {
    if m.artwork.is_some() || m.artwork_url.trim().is_empty() {
        return;
    }
    let client = match providers::http_client() {
        Ok(c) => c,
        Err(_) => return,
    };
    if let Ok(art) = providers::fetch_artwork(&client, &m.artwork_url).await {
        m.artwork = Some(art);
    }
}

pub async fn ensure_lyrics(m: &mut TrackMeta) {
    if !m.lyrics.trim().is_empty() {
        return;
    }
    let Some(lyrics_id) = m
        .extra_fields
        .get("lyrics_id")
        .cloned()
        .filter(|x| !x.is_empty())
    else {
        return;
    };
    let client = match providers::http_client() {
        Ok(c) => c,
        Err(_) => return,
    };
    if let Ok(lyrics) = providers::jiosaavn::lyrics(&client, &lyrics_id).await {
        if !lyrics.trim().is_empty() {
            m.lyrics = lyrics;
        }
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
