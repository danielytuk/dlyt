use crate::matching::*;
use crate::model::*;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy)]
pub struct ScoringOptions {
    pub threshold: f32,
    pub learned_adjustment: f32,
}

impl Default for ScoringOptions {
    fn default() -> Self {
        Self {
            threshold: CONFIDENCE_THRESHOLD,
            learned_adjustment: 0.0,
        }
    }
}

pub fn score_candidates(candidates: Vec<TrackMeta>, hints: &SourceHints) -> Vec<ScoredCandidate> {
    score_candidates_with_options(candidates, hints, ScoringOptions::default())
}

pub fn score_candidates_with_options(
    candidates: Vec<TrackMeta>,
    hints: &SourceHints,
    options: ScoringOptions,
) -> Vec<ScoredCandidate> {
    let mut merged = Vec::new();
    for mut c in candidates {
        c = clean_candidate(c);
        insert_candidate_preserving_provider(&mut merged, c);
    }

    // Score basic evidence first so match margin can use independent competitors.
    let mut scored: Vec<ScoredCandidate> = merged
        .into_iter()
        .map(|meta| score_one(meta, hints, 0.0, 0, options))
        .collect();

    // Detect independent agreements among candidates.
    let mut agreement_counts = vec![0u32; scored.len()];
    for i in 0..scored.len() {
        for j in i + 1..scored.len() {
            if independently_agrees(&scored[i].meta, &scored[j].meta) {
                agreement_counts[i] += 1;
                agreement_counts[j] += 1;
            }
        }
    }

    // Match margin against next independent non-duplicate candidate.
    let raw_scores: Vec<f32> = scored
        .iter()
        .map(|c| base_confidence(&c.meta, hints))
        .collect();
    for i in 0..scored.len() {
        let mut sorted_others: Vec<f32> = raw_scores
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i && !independently_agrees(&scored[i].meta, &scored[*j].meta))
            .map(|(_, s)| *s)
            .collect();
        // Conflicting near-duplicates reduce margin; unrelated weak results don't poison a strong match.
        let related_others: Vec<f32> = raw_scores
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i && related_candidate(&scored[i].meta, &scored[*j].meta))
            .map(|(_, s)| *s)
            .collect();
        let related_has_stronger = related_others.iter().any(|x| *x > raw_scores[i]);
        sorted_others.extend(related_others);
        sorted_others.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        let next = sorted_others.first().copied().unwrap_or(0.0);
        let margin = if raw_scores.len() <= 1 {
            (raw_scores[i] - 0.50).max(0.0) * 0.5 + 0.25
        } else {
            (raw_scores[i] - next).clamp(0.0, 1.0)
        };
        let margin_scaled = if related_has_stronger {
            margin * 0.35
        } else {
            margin
        };
        let learned = options.learned_adjustment.clamp(-0.05, 0.05);
        let s = score_one(
            scored[i].meta.clone(),
            hints,
            margin_scaled,
            agreement_counts[i],
            ScoringOptions {
                learned_adjustment: learned,
                ..options
            },
        );
        scored[i] = s;
    }

    scored.sort_by(|a, b| {
        b.score
            .match_confidence
            .partial_cmp(&a.score.match_confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.score
                    .independent_agreements
                    .cmp(&a.score.independent_agreements)
            })
            .then_with(|| {
                b.score
                    .completeness
                    .partial_cmp(&a.score.completeness)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.meta.core_key().cmp(&b.meta.core_key()))
    });
    scored
}

pub fn best_score(candidates: &[ScoredCandidate]) -> f32 {
    candidates
        .first()
        .map(|c| c.score.match_confidence)
        .unwrap_or(0.0)
}

pub fn should_stop_querying(
    candidates: &[ScoredCandidate],
    hints: &SourceHints,
    threshold: f32,
) -> bool {
    let _ = hints;
    if candidates.is_empty() {
        return false;
    }
    let best = &candidates[0];
    best.score.match_confidence >= threshold
        || best.score.hard_identity_match
        || best.score.independent_agreements >= 1
        || has_two_independent_source_agreement(candidates)
        || (!best.score.blocking_conflicts.is_empty()
            && best.score.match_confidence < threshold
            && candidates.len() > 1
            && has_conflict_resolution(candidates))
}

pub fn has_two_independent_source_agreement(candidates: &[ScoredCandidate]) -> bool {
    for i in 0..candidates.len() {
        for j in i + 1..candidates.len() {
            if independently_agrees(&candidates[i].meta, &candidates[j].meta) {
                return true;
            }
        }
    }
    false
}

fn has_conflict_resolution(_candidates: &[ScoredCandidate]) -> bool {
    false
}

fn insert_candidate_preserving_provider(acc: &mut Vec<TrackMeta>, m: TrackMeta) {
    let provider = m.provider();
    let key = candidate_key(&m);
    if let Some(existing) = acc
        .iter_mut()
        .find(|x| x.provider() == provider && candidate_key(x) == key)
    {
        *existing = merge_meta_scoped(existing, &m, true, false);
        existing.confidence = existing.confidence.max(m.confidence);
        return;
    }
    acc.push(m);
}

pub fn independently_agrees(a: &TrackMeta, b: &TrackMeta) -> bool {
    if a.provider() == b.provider() && a.source == b.source {
        return false;
    }
    if blocking_conflict_between(a, b) {
        return false;
    }

    let a_isrc = nonempty_isrc(&a.isrc);
    let b_isrc = nonempty_isrc(&b.isrc);
    if a_isrc.is_some() && a_isrc == b_isrc {
        return true;
    }
    if provider_id_match(a, b) {
        return true;
    }

    let title = title_similarity(&a.title, &b.title);
    let artist = artist_similarity(&a.artist, &b.artist);
    if title < 0.90 || artist < 0.84 {
        return false;
    }
    if has_blocking_version_conflict(&a.title, &b.title) {
        return false;
    }

    if !a.album.is_empty() && !b.album.is_empty() {
        let album = text_similarity(&clean_album_name(&a.album), &clean_album_name(&b.album));
        if album < 0.82 {
            return false;
        }
        return true;
    }

    // When album is unavailable, require duration + version compatibility or a second independent field.
    let duration_ok = duration_compatibility(a, b, true)
        .map(|x| x >= 0.75)
        .unwrap_or(false);
    let source_hint_support = shared_source_hints(a, b);
    duration_ok
        || source_hint_support
        || a_isrc.is_some()
        || b_isrc.is_some()
        || provider_id_match(a, b)
}

pub fn hard_identity_match(m: &TrackMeta, candidates: &[ScoredCandidate]) -> bool {
    if nonempty_isrc(&m.isrc).is_some() {
        return true;
    }
    if m.provider_ids.values().any(|v| !v.trim().is_empty()) {
        return true;
    }
    candidates
        .iter()
        .any(|c| provider_id_match(m, &c.meta) || crate::matching::meta_match(m, &c.meta))
}

pub fn provider_id_match(a: &TrackMeta, b: &TrackMeta) -> bool {
    for key in a.provider_ids.keys().chain(b.provider_ids.keys()) {
        if let (Some(av), Some(bv)) = (a.provider_ids.get(key), b.provider_ids.get(key))
            && !av.trim().is_empty()
            && av.trim() == bv.trim()
        {
            return true;
        }
    }
    false
}

pub fn blocking_conflict_between(a: &TrackMeta, b: &TrackMeta) -> bool {
    let a_isrc = nonempty_isrc(&a.isrc);
    let b_isrc = nonempty_isrc(&b.isrc);
    if a_isrc.is_some() && b_isrc.is_some() && a_isrc != b_isrc {
        return true;
    }
    if !a.title.is_empty()
        && !b.title.is_empty()
        && title_similarity(&a.title, &b.title) < 0.48
        && artist_similarity(&a.artist, &b.artist) > 0.75
    {
        return true;
    }
    if !a.artist.is_empty()
        && !b.artist.is_empty()
        && artist_similarity(&a.artist, &b.artist) < 0.42
        && title_similarity(&a.title, &b.title) > 0.75
    {
        return true;
    }
    if has_blocking_version_conflict(&a.title, &b.title)
        && title_similarity(&a.title, &b.title) > 0.45
    {
        return true;
    }
    if !a.album.is_empty()
        && !b.album.is_empty()
        && title_similarity(&a.title, &b.title) > 0.80
        && artist_similarity(&a.artist, &b.artist) > 0.75
    {
        let album = text_similarity(&clean_album_name(&a.album), &clean_album_name(&b.album));
        if album < 0.50 {
            return true;
        }
    }
    false
}

fn shared_source_hints(a: &TrackMeta, b: &TrackMeta) -> bool {
    for key in ["source_url", "artwork_url"] {
        let av = field_value(a, key);
        let bv = field_value(b, key);
        if !av.is_empty() && av == bv {
            return true;
        }
    }
    false
}

fn related_candidate(a: &TrackMeta, b: &TrackMeta) -> bool {
    let title = title_similarity(&a.title, &b.title);
    let artist = artist_similarity(&a.artist, &b.artist);
    title > 0.65 && artist > 0.55
        || provider_id_match(a, b)
        || nonempty_isrc(&a.isrc).is_some() && nonempty_isrc(&a.isrc) == nonempty_isrc(&b.isrc)
}

fn score_one(
    meta: TrackMeta,
    hints: &SourceHints,
    margin: f32,
    agreements: u32,
    options: ScoringOptions,
) -> ScoredCandidate {
    let title_source = if hints.parsed_title.is_empty() {
        hints.raw_title.as_str()
    } else {
        hints.parsed_title.as_str()
    };
    let artist_source = if hints.parsed_artist.is_empty() {
        hints.channel.as_str()
    } else {
        hints.parsed_artist.as_str()
    };

    let title_sim = if meta.title.is_empty() {
        0.0
    } else {
        title_similarity(title_source, &meta.title)
            .max(title_similarity(&hints.raw_title, &meta.title) * 0.92)
    };
    let artist_sim = if meta.artist.is_empty() {
        0.0
    } else {
        artist_similarity(artist_source, &meta.artist).max(if hints.channel.is_empty() {
            0.0
        } else {
            artist_similarity(&hints.channel, &meta.artist) * 0.88
        })
    };
    let album_sim = if meta.album.is_empty() {
        None
    } else if let Some(album_hint) = hints.existing_tags.get("album").filter(|x| !x.is_empty()) {
        Some(text_similarity(album_hint, &meta.album))
    } else if !hints.playlist_title.is_empty() {
        Some(
            text_similarity(
                &clean_album_name(&hints.playlist_title),
                &clean_album_name(&meta.album),
            ) * 0.55,
        )
    } else {
        None
    };
    let duration_score =
        duration_compatibility_hints(hints.duration_seconds, duration_from_extra(&meta));
    let version_score = if has_blocking_version_conflict(title_source, &meta.title) {
        0.0
    } else {
        1.0
    };
    let source_hint_score = source_hint_support(&meta, hints);
    let provider_reliability = meta.provider().reliability_prior();
    let provider = meta.provider();

    let mut confidence = 0.24 * title_sim
        + 0.22 * artist_sim
        + 0.12 * album_sim.unwrap_or(0.0)
        + 0.12 * duration_score.unwrap_or(0.0)
        + 0.08 * version_score
        + 0.10 * source_hint_score
        + 0.06 * provider_reliability
        + 0.04 * margin.clamp(0.0, 1.0);

    // A reliable exact title + artist match with no blocking contradiction is already strong.
    let strong_single_source = title_sim >= 0.90
        && artist_sim >= 0.80
        && version_score > 0.0
        && provider_reliability >= 0.70
        && !has_blocking_version_conflict(title_source, &meta.title);
    if strong_single_source {
        confidence = confidence.max(0.78);
    }

    let hard_isrc = if let Some(isrc) = nonempty_isrc(&meta.isrc) {
        let source_isrc_match = hints
            .existing_tags
            .get("isrc")
            .and_then(|x| nonempty_isrc(x))
            .is_some_and(|x| x == isrc);
        (source_isrc_match || title_sim >= 0.72 && artist_sim >= 0.60)
            && !has_blocking_version_conflict(title_source, &meta.title)
    } else {
        false
    };
    let hard_provider = provider != Provider::YouTubeTitle
        && meta.provider_ids.values().any(|v| !v.trim().is_empty())
        && title_sim >= 0.72
        && artist_sim >= 0.60
        && !has_blocking_version_conflict(title_source, &meta.title);
    let hard_identity_match = hard_isrc
        || hard_provider
        || provider_id_match(
            &meta,
            &TrackMeta {
                provider_ids: hints
                    .existing_tags
                    .iter()
                    .filter(|(k, _)| k.starts_with("provider_id"))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                ..TrackMeta::default()
            },
        );

    if hard_isrc {
        confidence = confidence.max(0.95);
    }
    if hard_provider {
        confidence = confidence.max(0.90);
    }
    if agreements >= 1 {
        confidence = (confidence + 0.12).max(0.80);
    }

    let mut conflicts = Vec::new();
    let mut blocking_conflicts = Vec::new();

    if !meta.title.is_empty()
        && title_sim < 0.45
        && (hints.parsed_title.is_empty()
            || text_similarity(&hints.parsed_title, &meta.title) < 0.45)
    {
        conflicts.push(format!(
            "title differs from source hint: {title_source} vs {}",
            meta.title
        ));
    }
    if !meta.artist.is_empty()
        && artist_sim < 0.42
        && (hints.parsed_artist.is_empty()
            || artist_similarity(&hints.parsed_artist, &meta.artist) < 0.42)
    {
        conflicts.push(format!(
            "artist differs from source hint: {artist_source} vs {}",
            meta.artist
        ));
    }
    if has_blocking_version_conflict(title_source, &meta.title) {
        match crate::matching::extract_remixer(title_source) {
            Some(remixer) => blocking_conflicts.push(format!(
                "source is a remix by {remixer} but candidate is not: {title_source} vs {}",
                meta.title
            )),
            None => blocking_conflicts.push(format!(
                "version contradiction: {title_source} vs {}",
                meta.title
            )),
        }
    }
    if let Some(isrc) = hints
        .existing_tags
        .get("isrc")
        .and_then(|x| nonempty_isrc(x))
        && let Some(other) = nonempty_isrc(&meta.isrc)
        && isrc != other
    {
        blocking_conflicts.push(format!("ISRC conflict: {isrc} vs {other}"));
    }

    // Existing incomplete conflicts are retained.
    for c in &meta.conflicts {
        conflicts.push(c.clone());
    }

    // Blocking conflicts cap confidence unless hard identity proves the match.
    if !blocking_conflicts.is_empty() && !hard_identity_match {
        confidence = confidence.min(0.59);
    }
    if title_sim == 0.0 && artist_sim == 0.0 && !hard_isrc && !hard_provider {
        confidence = confidence.min(0.49);
    }
    if meta.title.is_empty() && meta.artist.is_empty() && !hard_isrc && !hard_provider {
        confidence = 0.0;
    }

    // User source hints can improve a weak candidate but cannot rescue explicit blocking conflicts.
    let learned_adjustment = options.learned_adjustment.clamp(-0.05, 0.05);
    if confidence > 0.0 && confidence < options.threshold && learned_adjustment != 0.0 {
        confidence += learned_adjustment;
    }
    confidence = confidence.clamp(0.0, 1.0);

    let mut field_confidence = std::collections::BTreeMap::new();
    field_confidence.insert("title".into(), title_sim);
    field_confidence.insert("artist".into(), artist_sim);
    field_confidence.insert(
        "album".into(),
        album_sim.unwrap_or(0.0).max(if meta.album.is_empty() {
            0.0
        } else {
            provider_reliability * 0.55
        }),
    );
    field_confidence.insert(
        "release_date".into(),
        if meta.release_date.is_empty() && meta.year.is_empty() {
            0.0
        } else {
            provider_reliability * 0.75
        }
        .max(if meta.release_date.len() >= 4 || meta.year.len() >= 4 {
            provider_reliability * 0.75
        } else {
            0.0
        }),
    );
    field_confidence.insert(
        "genre".into(),
        if meta.genre.is_empty() {
            0.0
        } else {
            provider_reliability * 0.65
        },
    );
    field_confidence.insert(
        "isrc".into(),
        if meta.isrc.is_empty() {
            0.0
        } else {
            provider_reliability * 0.85
        }
        .max(if hard_isrc { 1.0 } else { 0.0 }),
    );
    field_confidence.insert(
        "artwork".into(),
        if meta.artwork.is_some() || !meta.artwork_url.is_empty() {
            provider_reliability * confidence.max(0.5)
        } else {
            0.0
        },
    );
    field_confidence.insert(
        "lyrics".into(),
        if meta.lyrics.is_empty() {
            0.0
        } else {
            provider_reliability * confidence
        },
    );

    let completeness = completeness_score(&meta);
    let mut explanation = vec![
        format!(
            "title={title_sim:.3} artist={artist_sim:.3} album={} duration={} version={version_score:.2}",
            album_sim
                .map(|x| format!("{x:.3}"))
                .unwrap_or_else(|| "n/a".into()),
            duration_score
                .map(|x| format!("{x:.3}"))
                .unwrap_or_else(|| "n/a".into())
        ),
        format!(
            "source_hints={source_hint_score:.3} provider={provider_reliability:.3} margin={margin:.3} agreements={agreements}"
        ),
        format!("provider={} score={confidence:.3}", provider.name()),
    ];
    if hard_identity_match {
        explanation.push("hard identity match".into());
    }
    if agreements >= 1 {
        explanation.push("independent source agreement".into());
    }
    if learned_adjustment != 0.0 {
        explanation.push(format!(
            "bounded learned adjustment={learned_adjustment:+.3}"
        ));
    }

    ScoredCandidate {
        meta,
        score: CandidateScore {
            match_confidence: confidence,
            evidence_tier: MatchTier::for_score(confidence),
            field_confidence,
            match_margin: margin,
            independent_agreements: agreements,
            hard_identity_match,
            blocking_conflicts,
            conflicts,
            explanation,
            completeness,
            provider: provider.into(),
        },
    }
}

fn base_confidence(m: &TrackMeta, hints: &SourceHints) -> f32 {
    score_one(m.clone(), hints, 0.0, 0, ScoringOptions::default())
        .score
        .match_confidence
}

fn clean_candidate(mut m: TrackMeta) -> TrackMeta {
    m.title = m.title.trim().to_string();
    m.artist = m.artist.trim().to_string();
    m.album = clean_album_name(m.album.trim());
    if m.album_artist.trim().is_empty() {
        m.album_artist = m.artist.clone();
    }
    if m.source.trim().is_empty() {
        m.source = m.provider().name().to_string();
    }
    if m.isrc.trim().is_empty() {
        m.isrc.clear();
    }
    if !m.release_date.is_empty() && m.year.is_empty() && m.release_date.len() >= 4 {
        m.year = m.release_date.chars().take(4).collect();
    }
    if m.release_date.is_empty() && !m.year.is_empty() {
        m.release_date = m.year.clone();
    }
    m.confidence = m.confidence.clamp(0.0, 1.0);
    m
}

pub fn source_hint_support(meta: &TrackMeta, hints: &SourceHints) -> f32 {
    let mut score = 0.0;
    let mut n = 0.0;
    let title_source = if hints.parsed_title.is_empty() {
        hints.raw_title.as_str()
    } else {
        hints.parsed_title.as_str()
    };
    let artist_source = if hints.parsed_artist.is_empty() {
        hints.channel.as_str()
    } else {
        hints.parsed_artist.as_str()
    };
    if !title_source.is_empty() {
        score += title_similarity(title_source, &meta.title);
        n += 1.0;
    }
    if !artist_source.is_empty() && !meta.artist.is_empty() {
        score += artist_similarity(artist_source, &meta.artist);
        n += 1.0;
    }
    if !hints.channel.is_empty() && !meta.artist.is_empty() {
        score += artist_similarity(&hints.channel, &meta.artist).min(1.0);
        n += 1.0;
    }
    if let Some(album) = hints.existing_tags.get("album").filter(|x| !x.is_empty())
        && !meta.album.is_empty()
    {
        score += text_similarity(album, &meta.album);
        n += 1.0;
    }
    if hints.duration_seconds.is_some() && duration_from_extra(meta).is_some() {
        score += duration_compatibility_hints(hints.duration_seconds, duration_from_extra(meta))
            .unwrap_or(0.0);
        n += 1.0;
    }
    if hints.source_url == meta.source_url && !hints.source_url.is_empty() {
        score += 1.0;
        n += 1.0;
    }
    if !hints.source_id.is_empty() && meta.provider_ids.values().any(|v| v == &hints.source_id) {
        score += 1.0;
        n += 1.0;
    }
    if n == 0.0 {
        0.0
    } else {
        (score / n).clamp(0.0, 1.0)
    }
}

fn duration_from_extra(meta: &TrackMeta) -> Option<f32> {
    meta.extra_fields
        .get("duration_seconds")
        .and_then(|x| x.parse::<f32>().ok())
        .filter(|x| *x > 0.0)
}

fn duration_compatibility_hints(a: Option<f32>, b: Option<f32>) -> Option<f32> {
    let (a, b) = (a?, b?);
    if a <= 0.0 || b <= 0.0 {
        return None;
    }
    let diff = (a - b).abs();
    Some(if diff <= 3.0 {
        1.0
    } else if diff <= 8.0 {
        0.82
    } else if diff <= 15.0 {
        0.55
    } else if diff <= 30.0 {
        0.25
    } else {
        0.0
    })
}

fn duration_compatibility(a: &TrackMeta, b: &TrackMeta, _unknown_ok: bool) -> Option<f32> {
    duration_compatibility_hints(duration_from_extra(a), duration_from_extra(b))
}

pub fn completeness_score(m: &TrackMeta) -> f32 {
    let fields = [
        !m.title.is_empty(),
        !m.artist.is_empty(),
        !m.album.is_empty(),
        !m.album_artist.is_empty(),
        !m.release_date.is_empty() || !m.year.is_empty(),
        !m.genre.is_empty(),
        !m.track_number.is_empty(),
        !m.track_total.is_empty(),
        !m.disc_number.is_empty(),
        !m.disc_total.is_empty(),
        !m.isrc.is_empty(),
        !m.composer.is_empty(),
        !m.label.is_empty(),
        !m.copyright.is_empty(),
        !m.bpm.is_empty(),
        !m.key.is_empty(),
        !m.remixer.is_empty(),
        !m.lyrics.is_empty(),
        !m.artwork_url.is_empty() || m.artwork.is_some(),
        !m.source_url.is_empty(),
        !m.provider_ids.is_empty(),
        !m.extra_fields.is_empty(),
    ];
    let filled = fields.iter().filter(|x| **x).count() as f32;
    filled / fields.len() as f32
}

pub fn merge_agreeing_fields(candidates: &[ScoredCandidate]) -> TrackMeta {
    merge_top_candidate(candidates, None)
}

pub fn merge_top_candidate(
    candidates: &[ScoredCandidate],
    user_edits: Option<&TrackMeta>,
) -> TrackMeta {
    let mut out = candidates
        .first()
        .map(|c| c.meta.clone())
        .unwrap_or_default();
    if out.album_artist.trim().is_empty() {
        out.album_artist = out.artist.clone();
    }
    if out.release_date.trim().is_empty() {
        out.release_date = out.year.clone();
    }
    if out.year.trim().is_empty() && out.release_date.len() >= 4 {
        out.year = out.release_date.chars().take(4).collect();
    }
    out.album = clean_album_name(&out.album);
    out.confidence = best_score(candidates);

    // Fill empty fields from corroborating matching sources; don't overwrite non-empty confident fields with conflicts.
    for sc in candidates.iter().skip(1) {
        if !independently_agrees(&out, &sc.meta) && !crate::matching::meta_match(&out, &sc.meta) {
            continue;
        }
        let incoming = sc.meta.clone();
        let merged = merge_meta_scoped(&out, &incoming, false, false);
        out = merged;
    }

    // Required source/provider info.
    if out.source.trim().is_empty() {
        out.source = out.provider().name().to_string();
    }

    if let Some(user) = user_edits {
        apply_user_edits(&mut out, user);
    }
    out
}

pub fn apply_user_edits(out: &mut TrackMeta, user: &TrackMeta) {
    if !user.title.trim().is_empty() {
        out.title = user.title.clone();
    }
    if !user.artist.trim().is_empty() {
        out.artist = user.artist.clone();
    }
    if !user.album.trim().is_empty() {
        out.album = user.album.clone();
    }
    if !user.album_artist.trim().is_empty() {
        out.album_artist = user.album_artist.clone();
    }
    if !user.release_date.trim().is_empty() {
        out.release_date = user.release_date.clone();
        out.year = user
            .year
            .clone()
            .if_empty(user.release_date.chars().take(4).collect());
    }
    if !user.year.trim().is_empty() {
        out.year = user.year.clone();
    }
    if !user.genre.trim().is_empty() {
        out.genre = user.genre.clone();
    }
    if !user.track_number.trim().is_empty() {
        out.track_number = user.track_number.clone();
    }
    if !user.track_total.trim().is_empty() {
        out.track_total = user.track_total.clone();
    }
    if !user.disc_number.trim().is_empty() {
        out.disc_number = user.disc_number.clone();
    }
    if !user.disc_total.trim().is_empty() {
        out.disc_total = user.disc_total.clone();
    }
    if !user.isrc.trim().is_empty() {
        out.isrc = user.isrc.clone();
    }
    if !user.composer.trim().is_empty() {
        out.composer = user.composer.clone();
    }
    if !user.label.trim().is_empty() {
        out.label = user.label.clone();
    }
    if !user.copyright.trim().is_empty() {
        out.copyright = user.copyright.clone();
    }
    if !user.bpm.trim().is_empty() {
        out.bpm = user.bpm.clone();
    }
    if !user.key.trim().is_empty() {
        out.key = user.key.clone();
    }
    if !user.remixer.trim().is_empty() {
        out.remixer = user.remixer.clone();
    }
    if !user.lyrics.trim().is_empty() {
        out.lyrics = user.lyrics.clone();
    }
    if !user.source.trim().is_empty() {
        out.source = user.source.clone();
    }
    if !user.artwork_url.trim().is_empty() {
        out.artwork_url = user.artwork_url.clone();
    }
    if user.artwork.is_some() {
        out.artwork = user.artwork.clone();
    }
}

trait IfEmpty {
    fn if_empty(self, other: String) -> String;
}
impl IfEmpty for String {
    fn if_empty(self, other: String) -> String {
        if self.is_empty() { other } else { self }
    }
}

pub fn independently_agreeing_pairs(candidates: &[ScoredCandidate]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for i in 0..candidates.len() {
        for j in i + 1..candidates.len() {
            if independently_agrees(&candidates[i].meta, &candidates[j].meta) {
                out.push((i, j));
            }
        }
    }
    out
}

pub fn providers_independent(a: Provider, b: Provider) -> bool {
    a != b
}

pub fn stop_reason(candidates: &[ScoredCandidate], threshold: f32) -> String {
    if candidates.is_empty() {
        return "no_candidates".into();
    }
    if candidates[0].score.match_confidence >= threshold {
        return format!("score_ge_{threshold:.2}");
    }
    if candidates[0].score.hard_identity_match {
        return "hard_identity".into();
    }
    if has_two_independent_source_agreement(candidates) {
        return "two_independent_sources_agree".into();
    }
    "providers_exhausted_or_below_threshold".into()
}

pub fn candidate_display(c: &ScoredCandidate) -> String {
    format!(
        "{:.0}% {} {}",
        c.score.match_confidence * 100.0,
        format_candidate_label(&c.meta),
        if c.score.conflicts.is_empty() {
            "".into()
        } else {
            format!("conflicts={}", c.score.conflicts.len())
        }
    )
}

pub fn ensure_no_blocking_conflict(c: &ScoredCandidate) -> bool {
    c.score.blocking_conflicts.is_empty()
}

pub fn field_confidence_for(c: &ScoredCandidate, field: &str) -> f32 {
    c.score.field_confidence.get(field).copied().unwrap_or(0.0)
}

pub fn provider_set() -> BTreeSet<Provider> {
    BTreeSet::new()
}
