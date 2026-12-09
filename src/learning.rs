use crate::matching::normalize_text;
use crate::model::{SourceHints, TrackMeta};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LearningStore {
    pub corrections: Vec<ConfirmedCorrection>,
    pub provider_events: Vec<ProviderEvent>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfirmedCorrection {
    pub scope_artist: String,
    pub scope_album: String,
    pub source_type: String,
    pub provider: String,
    pub field: String,
    pub original: String,
    pub corrected: String,
    pub confirmations: u32,
    pub last_confirmed: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderEvent {
    pub provider: String,
    pub field: String,
    pub artist: String,
    pub album: String,
    pub accepted_without_correction: bool,
    pub corrected: bool,
    pub timestamp: String,
}

pub fn data_dir() -> PathBuf {
    if let Ok(x) = std::env::var("DLYT_DATA_DIR") {
        return PathBuf::from(x);
    }
    if let Ok(x) = std::env::var("USERPROFILE") {
        return PathBuf::from(x).join(".dlyt");
    }
    if let Ok(x) = std::env::var("HOME") {
        return PathBuf::from(x).join(".dlyt");
    }
    std::env::temp_dir().join("dlyt")
}
pub fn learning_path() -> PathBuf {
    data_dir().join("learning.json")
}

pub fn load() -> LearningStore {
    let p = learning_path();
    let Ok(text) = std::fs::read_to_string(p) else {
        return LearningStore {
            created_at: chrono::Utc::now().to_rfc3339(),
            ..Default::default()
        };
    };
    serde_json::from_str(&text).unwrap_or_default()
}
pub fn save(store: &LearningStore) -> Result<()> {
    let p = learning_path();
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(store)?)?;
    std::fs::rename(tmp, p)?;
    Ok(())
}
pub fn reset() -> Result<()> {
    let p = learning_path();
    if p.exists() {
        std::fs::remove_file(p)?;
    }
    Ok(())
}

pub fn record_confirmed_correction(
    original: &TrackMeta,
    confirmed: &TrackMeta,
    hints: &SourceHints,
) -> Result<()> {
    let mut store = load();
    let provider = confirmed.provider().name().to_string();
    let source_type = hints.source_type.clone();
    let scope_artist = confirmed
        .artist
        .clone()
        .if_empty_owned(original.artist.clone());
    let scope_album = confirmed
        .album
        .clone()
        .if_empty_owned(original.album.clone());
    let timestamp = chrono::Utc::now().to_rfc3339();

    let fields = [
        "title",
        "artist",
        "album",
        "album_artist",
        "release_date",
        "year",
        "genre",
        "track_number",
        "track_total",
        "disc_number",
        "disc_total",
        "isrc",
        "composer",
        "label",
        "copyright",
        "bpm",
        "key",
        "remixer",
        "lyrics",
    ];
    for field in fields {
        let a = crate::matching::field_value(original, field);
        let b = crate::matching::field_value(confirmed, field);
        if a != b && !b.trim().is_empty() {
            upsert_correction(
                &mut store,
                ConfirmedCorrection {
                    scope_artist: scope_artist.clone(),
                    scope_album: scope_album.clone(),
                    source_type: source_type.clone(),
                    provider: provider.clone(),
                    field: field.into(),
                    original: a,
                    corrected: b,
                    confirmations: 1,
                    last_confirmed: timestamp.clone(),
                },
            );
        }
    }
    let corrected_any = fields.iter().any(|f| {
        crate::matching::field_value(original, f) != crate::matching::field_value(confirmed, f)
    });
    store.provider_events.push(ProviderEvent {
        provider: provider.clone(),
        field: "*".into(),
        artist: scope_artist.clone(),
        album: scope_album.clone(),
        accepted_without_correction: !corrected_any,
        corrected: corrected_any,
        timestamp,
    });
    if store.provider_events.len() > 5000 {
        let drop = store.provider_events.len() - 5000;
        store.provider_events.drain(0..drop);
    }
    save(&store)
}

fn upsert_correction(store: &mut LearningStore, c: ConfirmedCorrection) {
    if let Some(existing) = store.corrections.iter_mut().find(|x| {
        normalize_text(&x.scope_artist) == normalize_text(&c.scope_artist)
            && normalize_text(&x.scope_album) == normalize_text(&c.scope_album)
            && x.source_type == c.source_type
            && x.provider == c.provider
            && x.field == c.field
            && x.original == c.original
            && x.corrected == c.corrected
    }) {
        existing.confirmations += 1;
        existing.last_confirmed = c.last_confirmed;
    } else {
        store.corrections.push(c);
    }
}

pub fn adjustment_for(meta: &TrackMeta, hints: &SourceHints, store: &LearningStore) -> f32 {
    let mut adjustment = 0.0f32;
    let provider = meta.provider().name();
    let artist_key = normalize_text(&meta.artist);
    let album_key = normalize_text(&meta.album);
    let source_type = hints.source_type.as_str();

    // Bounded provider reliability learning.
    let provider_events: Vec<_> = store
        .provider_events
        .iter()
        .filter(|e| e.provider == provider && scope_matches(e, &artist_key, &album_key))
        .collect();
    let sample_count = provider_events.len();
    if sample_count >= 2 {
        let accepted = provider_events
            .iter()
            .filter(|e| e.accepted_without_correction)
            .count() as f32;
        let corrected = provider_events.iter().filter(|e| e.corrected).count() as f32;
        let shrunk = (accepted - corrected * 0.5) / (sample_count as f32 + 4.0);
        adjustment += (shrunk * 0.05).clamp(-0.03, 0.03);
    }

    // Exact confirmed corrections matching original/current source hints or current scope.
    let source_text = normalize_text(if hints.raw_title.is_empty() {
        &hints.parsed_title
    } else {
        &hints.raw_title
    });
    for c in &store.corrections {
        if !scope_matches_correction(c, &artist_key, &album_key, source_type) {
            continue;
        }
        let corrected_norm = normalize_text(&c.corrected);
        let field_value_norm = normalize_text(&crate::matching::field_value(meta, &c.field));
        let original_norm = normalize_text(&c.original);
        if corrected_norm == field_value_norm || original_norm == source_text {
            adjustment += (0.015 * c.confirmations.min(3) as f32).min(0.05);
        }
    }

    // Provider/album preferences learned from confirmed corrections.
    let provider_confirmations = store
        .provider_events
        .iter()
        .filter(|e| {
            e.provider == provider
                && e.accepted_without_correction
                && scope_matches(e, &artist_key, &album_key)
        })
        .count();
    let total = store
        .provider_events
        .iter()
        .filter(|e| scope_matches(e, &artist_key, &album_key))
        .count();
    if total >= 3 && provider_confirmations * 2 > total {
        adjustment += 0.02;
    }
    adjustment.clamp(-0.05, 0.05)
}

fn scope_matches(e: &ProviderEvent, artist_key: &str, album_key: &str) -> bool {
    let ea = normalize_text(&e.artist);
    let ealb = normalize_text(&e.album);
    (ea.is_empty() || artist_key.is_empty() || ea == artist_key)
        && (ealb.is_empty() || album_key.is_empty() || ealb == album_key)
}
fn scope_matches_correction(
    c: &ConfirmedCorrection,
    artist_key: &str,
    album_key: &str,
    source_type: &str,
) -> bool {
    let ca = normalize_text(&c.scope_artist);
    let calb = normalize_text(&c.scope_album);
    let artist_ok = ca.is_empty() || artist_key.is_empty() || ca == artist_key;
    let album_ok = calb.is_empty() || album_key.is_empty() || calb == album_key;
    let source_ok =
        c.source_type.is_empty() || source_type.is_empty() || c.source_type == source_type;
    artist_ok && album_ok && source_ok
}

pub fn summary() -> String {
    let s = load();
    let mut by_provider: BTreeMap<String, usize> = BTreeMap::new();
    for e in &s.provider_events {
        *by_provider.entry(e.provider.clone()).or_insert(0) += 1;
    }
    format!(
        "corrections={} provider_events={} by_provider={by_provider:?}\npath={}",
        s.corrections.len(),
        s.provider_events.len(),
        learning_path().display()
    )
}

trait IfEmptyOwned {
    fn if_empty_owned(self, other: String) -> String;
}
impl IfEmptyOwned for String {
    fn if_empty_owned(self, other: String) -> String {
        if self.is_empty() { other } else { self }
    }
}
