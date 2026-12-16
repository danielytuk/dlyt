use crate::model::{Provider, TrackMeta};
use anyhow::Result;
use serde_json::Value;
#[cfg(feature = "shazam")]
use std::collections::BTreeMap;

pub async fn recognize_stereo_44k(stereo_44k: &[f32]) -> Result<Vec<TrackMeta>> {
    recognize_stereo_44k_detailed(stereo_44k).await
}

#[cfg(feature = "shazam")]
pub async fn recognize_stereo_44k_detailed(stereo_44k: &[f32]) -> Result<Vec<TrackMeta>> {
    const WINDOW_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(25);
    const TOTAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);
    let windows = crate::audio::shazam_windows_16k(stereo_44k);
    let mut all = Vec::new();
    let mut votes: BTreeMap<String, u32> = BTreeMap::new();
    let deadline = std::time::Instant::now() + TOTAL_TIMEOUT;

    for window in windows {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match recognize_16k_window(window, remaining.min(WINDOW_TIMEOUT)).await {
            Ok(items) => {
                for mut m in items {
                    let key = format!(
                        "{}|{}",
                        crate::matching::normalize_text(&m.title),
                        crate::matching::normalize_text(&m.artist)
                    );
                    if key.trim_matches('|').is_empty() {
                        continue;
                    }
                    *votes.entry(key).or_insert(0) += 1;
                    m.extra_fields.insert("shazam_votes".into(), "1".into());
                    all.push(m);
                }
            }
            Err(err) => {
                let _ = err; /* One bad window does not sink other windows. */
            }
        }
    }

    // Merge repeated windows, preserve all independently returned providers/candidates, and mark voting.
    let mut merged: Vec<TrackMeta> = Vec::new();
    for m in all {
        let key = format!(
            "{}|{}",
            crate::matching::normalize_text(&m.title),
            crate::matching::normalize_text(&m.artist)
        );
        let vote_count = votes.get(&key).copied().unwrap_or(1);
        let mut m = m;
        m.extra_fields
            .insert("shazam_votes".into(), vote_count.to_string());
        // Boost provider-internal confidence only; final scoring still needs independent checks.
        m.confidence = (m.confidence + 0.08 * vote_count.saturating_sub(1) as f32).clamp(0.0, 0.99);
        crate::matching::insert_dedup(&mut merged, m);
    }
    Ok(merged)
}

#[cfg(feature = "shazam")]
async fn recognize_16k_window(
    samples_16k_mono: Vec<f32>,
    limit: std::time::Duration,
) -> Result<Vec<TrackMeta>> {
    let (tx, rx) = tokio::sync::oneshot::channel::<std::result::Result<Value, String>>();
    std::thread::Builder::new()
        .name("dlyt-shazam".into())
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            let pcm_i16 = crate::audio::f32_to_i16(&samples_16k_mono);
            let signature = songrec::SignatureGenerator::make_signature_from_buffer(&pcm_i16);
            // Retry budget 5 disables songrec's internal rate-limit sleeps; a
            // bounded caller timeout is preferable to blocking metadata for
            // minutes after a 429.
            let result =
                songrec::recognize_song_from_signature(&signature, 5).map_err(|e| e.to_string());
            let _ = tx.send(result);
        })
        .map_err(|e| anyhow::Error::msg(format!("Shazam worker spawn: {e}")))?;
    let payload = match tokio::time::timeout(limit, rx).await {
        Ok(Ok(Ok(payload))) => payload,
        Ok(Ok(Err(err))) => return Err(anyhow::Error::msg(err)),
        Ok(Err(err)) => return Err(anyhow::Error::msg(err.to_string())),
        Err(_) => {
            return Err(anyhow::Error::msg(
                "Shazam recognition timed out; continuing without it",
            ));
        }
    };
    Ok(metas_from_shazam_payload(&payload))
}

#[cfg(not(feature = "shazam"))]
pub async fn recognize_stereo_44k_detailed(_stereo_44k: &[f32]) -> Result<Vec<TrackMeta>> {
    Ok(Vec::new())
}

pub fn metas_from_shazam_payload(payload: &Value) -> Vec<TrackMeta> {
    let Some(track) = payload
        .get("track")
        .or_else(|| payload.get("matches").and_then(|_| payload.get("track")))
        .or_else(|| {
            if payload.get("title").is_some() {
                Some(payload)
            } else {
                None
            }
        })
    else {
        return Vec::new();
    };
    let m = meta_from_shazam_track(track);
    if m.has_core_identity() {
        vec![m]
    } else {
        Vec::new()
    }
}

pub fn meta_from_shazam_track(track: &Value) -> TrackMeta {
    let mut m = TrackMeta::new(Provider::Shazam);
    m.title = s(track, "title");
    m.artist = s(track, "subtitle")
        .if_empty_owned(s(track, "artist"))
        .if_empty_owned(s(track, "artists"));
    m.album_artist = m.artist.clone();
    m.album = find_metadata(track, "Album").if_empty_owned(s(track, "album"));
    m.genre =
        s(track.get("genres").unwrap_or(&Value::Null), "primary").if_empty_owned(s(track, "genre"));
    m.release_date = find_metadata(track, "Released")
        .if_empty_owned(find_metadata(track, "Release Date"))
        .if_empty_owned(s(track, "release_date"));
    m.year = m.release_date.chars().take(4).collect();
    m.isrc = find_metadata(track, "ISRC").if_empty_owned(s(track, "isrc"));
    m.artwork_url = track
        .get("images")
        .map(|i| {
            s(i, "coverarthq")
                .if_empty_owned(s(i, "coverart"))
                .if_empty_owned(s(i, "background"))
        })
        .unwrap_or_default()
        .if_empty_owned(s(track, "artwork_url"));
    m.source_url =
        s(track, "url").if_empty_owned(track.get("share").map(|x| s(x, "url")).unwrap_or_default());
    m.source = Provider::Shazam.name().into();
    let id = s(track, "key").if_empty_owned(s(track, "id"));
    if !id.is_empty() {
        m.provider_ids.insert("shazam".into(), id);
    }
    let adamid = s(track, "adamid")
        .if_empty_owned(track.get("hub").map(|h| s(h, "adamid")).unwrap_or_default());
    if !adamid.is_empty() {
        m.provider_ids
            .insert("itunes_track_id".into(), adamid.clone());
        m.provider_ids.insert("itunes".into(), adamid);
    }
    let album_adamid = s(track, "albumadamid");
    if !album_adamid.is_empty() {
        m.provider_ids
            .insert("itunes_collection_id".into(), album_adamid);
    }
    let artist_adamid = s(track, "artistadamid");
    if !artist_adamid.is_empty() {
        m.provider_ids
            .insert("itunes_artist_id".into(), artist_adamid);
    }
    let composer = find_metadata(track, "Composer");
    if !composer.is_empty() {
        m.composer = composer;
    }
    let label = find_metadata(track, "Label").if_empty_owned(find_metadata(track, "Record Label"));
    if !label.is_empty() {
        m.label = label;
    }
    let bpm = find_metadata(track, "BPM");
    if !bpm.is_empty() {
        m.bpm = bpm;
    }
    let key = find_metadata(track, "Key");
    if !key.is_empty() {
        m.key = key;
    }
    let lyrics = track
        .get("lyrics")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|x| x.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if !lyrics.is_empty() {
        m.lyrics = lyrics;
    }
    m
}

fn find_metadata(track: &Value, title: &str) -> String {
    let title_l = title.to_lowercase();
    for section in track
        .get("sections")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        for metadata in section
            .get("metadata")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            if s(&metadata, "title").to_lowercase() == title_l {
                return s(&metadata, "text").if_empty_owned(s(&metadata, "value"));
            }
        }
    }
    String::new()
}
fn s(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Number(x)) => x.to_string(),
        Some(Value::Bool(x)) => x.to_string(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    }
    .trim()
    .to_string()
}

trait IfEmptyOwned {
    fn if_empty_owned(self, other: String) -> String;
}
impl IfEmptyOwned for String {
    fn if_empty_owned(self, other: String) -> String {
        if self.is_empty() { other } else { self }
    }
}
