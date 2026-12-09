use crate::model::{ScoredCandidate, SourceHints, TrackMeta};
use anyhow::Result;
use std::io::{BufRead, Write};

pub fn print_candidates(candidates: &[ScoredCandidate], hints: &SourceHints) {
    println!("\nReview Metadata");
    println!("Original source title: {}", hints.raw_title);
    println!(
        "Parsed source hints: {} — {}",
        hints.parsed_artist, hints.parsed_title
    );
    if candidates.is_empty() {
        println!("No provider candidates; an incomplete source-hint candidate can be edited.");
    }
    for (i, c) in candidates.iter().enumerate() {
        print_candidate(i, c);
    }
}

pub fn print_candidate(i: usize, c: &ScoredCandidate) {
    let m = &c.meta;
    println!(
        "\n[{i}] {} — {:.1}% {}",
        crate::matching::format_candidate_label(m),
        c.score.match_confidence * 100.0,
        c.score.evidence_tier.for_label()
    );
    println!(
        "  title={} artist={} album={} album_artist={}",
        m.title, m.artist, m.album, m.album_artist
    );
    println!(
        "  release={} genre={} track={}/{} disc={}/{} isrc={}",
        if m.release_date.is_empty() {
            &m.year
        } else {
            &m.release_date
        },
        m.genre,
        m.track_number,
        m.track_total,
        m.disc_number,
        m.disc_total,
        m.isrc
    );
    println!(
        "  source={} provider={} artwork={}",
        m.source,
        m.provider().name(),
        if m.artwork.is_some() || !m.artwork_url.is_empty() {
            "yes"
        } else {
            "no"
        }
    );
    if !(c.score.conflicts.is_empty() && c.score.blocking_conflicts.is_empty()) {
        println!("  conflicts:");
        for x in c
            .score
            .conflicts
            .iter()
            .chain(c.score.blocking_conflicts.iter())
            .take(8)
        {
            println!("   - {x}");
        }
    }
    for line in c.score.explanation.iter().take(4) {
        println!("  score: {line}");
    }
}

trait TierLabel {
    fn for_label(self) -> &'static str;
}
impl TierLabel for crate::model::MatchTier {
    fn for_label(self) -> &'static str {
        match self {
            crate::model::MatchTier::NoMatch => "no match",
            crate::model::MatchTier::Weak => "weak",
            crate::model::MatchTier::Partial => "partial",
            crate::model::MatchTier::Confident => "confident",
            crate::model::MatchTier::Verified => "verified",
        }
    }
}

pub async fn interactive_review_async(
    candidates: Vec<ScoredCandidate>,
    hints: &SourceHints,
    original_current: Option<TrackMeta>,
) -> Result<Option<TrackMeta>> {
    let mut candidates = candidates;
    if candidates.is_empty() {
        let source = crate::metadata::source_hint_candidate(hints);
        candidates.push(ScoredCandidate {
            meta: source,
            score: Default::default(),
        });
    }
    let _ = original_current;
    print_candidates(&candidates, hints);
    let recommended = candidates
        .iter()
        .position(|c| c.score.match_confidence >= crate::model::CONFIDENCE_THRESHOLD)
        .unwrap_or(0);
    println!(
        "\nPress Enter to use recommended [{recommended}], type a number, 's' to skip track, 'q' to quit, or 'n' for incomplete source-hint candidate."
    );
    let Some(answer) = read_line("Selection")? else {
        return Ok(None);
    };
    let trimmed = answer.trim();
    if trimmed.eq_ignore_ascii_case("q") {
        anyhow::bail!("review cancelled");
    }
    if trimmed.eq_ignore_ascii_case("s") {
        return Ok(None);
    }
    let mut chosen = if trimmed.eq_ignore_ascii_case("n") {
        crate::metadata::source_hint_candidate(hints)
    } else if trimmed.is_empty() {
        candidates[recommended].meta.clone()
    } else if let Ok(idx) = trimmed.parse::<usize>() {
        candidates
            .get(idx)
            .map(|c| c.meta.clone())
            .ok_or_else(|| anyhow::anyhow!("invalid selection"))?
    } else {
        anyhow::bail!("invalid selection");
    };
    let original_for_learning = chosen.clone();
    let provider_before = chosen.provider();
    let _ = provider_before;
    edit_fields(&mut chosen)?;
    if let Some(answer) = read_line("Artwork image path (blank keep; '-' clear)")? {
        let value = answer.trim();
        if value == "-" {
            chosen.artwork = None;
            chosen.artwork_url.clear();
        } else if !value.is_empty() {
            let data = std::fs::read(value)?;
            let mime_type = crate::tagging::guess_mime(&data).to_string();
            chosen.artwork = Some(crate::model::Artwork {
                data,
                mime_type,
                source_url: value.into(),
                provider: Some(crate::model::Provider::User),
            });
        }
    }
    let other_sources: Vec<TrackMeta> = candidates.iter().map(|c| c.meta.clone()).collect();
    let enriched =
        crate::metadata::enrich_after_user_choice(&chosen, &other_sources, hints).await?;
    let confirmed = enriched;
    if let Err(err) =
        crate::learning::record_confirmed_correction(&original_for_learning, &confirmed, hints)
    {
        eprintln!("learning warning: {err}");
    }
    Ok(Some(confirmed))
}

pub fn edit_fields(meta: &mut TrackMeta) -> Result<()> {
    println!(
        "\nField editing: press Enter to keep each value; type a new value; type '-' to clear."
    );
    for (label, field) in FIELDS {
        let current = crate::matching::field_value(meta, field);
        if let Some(v) = read_line(&format!("{label} [{current}]"))? {
            let v = v.trim();
            if !v.is_empty() {
                if v == "-" {
                    clear_field(meta, field);
                } else {
                    set_field_public(meta, field, v.to_string());
                }
            }
        }
    }
    if let Some(v) = read_line("Extra comment []")? {
        if !v.trim().is_empty() {
            meta.extra_fields
                .insert("comment".into(), v.trim().to_string());
        }
    }
    Ok(())
}

pub const FIELDS: &[(&str, &str)] = &[
    ("Title", "title"),
    ("Artist", "artist"),
    ("Album artist", "album_artist"),
    ("Album", "album"),
    ("Release date", "release_date"),
    ("Year", "year"),
    ("Genre", "genre"),
    ("Track number", "track_number"),
    ("Track total", "track_total"),
    ("Disc number", "disc_number"),
    ("Disc total", "disc_total"),
    ("Composer", "composer"),
    ("Label", "label"),
    ("Copyright", "copyright"),
    ("BPM", "bpm"),
    ("Key", "key"),
    ("Remixer", "remixer"),
    ("ISRC", "isrc"),
    ("Lyrics", "lyrics"),
    ("Source", "source"),
];

pub fn set_field_public(m: &mut TrackMeta, field: &str, value: String) {
    match field {
        "title" => m.title = value,
        "artist" => m.artist = value,
        "album" => m.album = value,
        "album_artist" => m.album_artist = value,
        "release_date" => m.release_date = value,
        "year" => m.year = value,
        "genre" => m.genre = value,
        "track_number" => m.track_number = value,
        "track_total" => m.track_total = value,
        "disc_number" => m.disc_number = value,
        "disc_total" => m.disc_total = value,
        "isrc" => m.isrc = value,
        "composer" => m.composer = value,
        "label" => m.label = value,
        "copyright" => m.copyright = value,
        "bpm" => m.bpm = value,
        "key" => m.key = value,
        "remixer" => m.remixer = value,
        "lyrics" => m.lyrics = value,
        "source" => m.source = value,
        _ => {}
    }
}
pub fn clear_field(m: &mut TrackMeta, field: &str) {
    set_field_public(m, field, String::new());
}

pub fn read_line(prompt: &str) -> Result<Option<String>> {
    print!("{prompt}: ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    let n = std::io::stdin().lock().read_line(&mut line)?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim_end_matches(['\r', '\n']).to_string()))
}
