use crate::model::{Provider, TrackMeta};
use anyhow::Result;
use serde_json::Value;

pub async fn search(client: &reqwest::Client, query: &str, limit: usize) -> Result<Vec<TrackMeta>> {
    search_recording(client, query, limit).await
}

pub async fn search_recording(
    client: &reqwest::Client,
    query: &str,
    limit: usize,
) -> Result<Vec<TrackMeta>> {
    search_recording_source(client, query, None, None, limit).await
}

pub async fn search_recording_source(
    client: &reqwest::Client,
    title: &str,
    artist: Option<&str>,
    album: Option<&str>,
    limit: usize,
) -> Result<Vec<TrackMeta>> {
    let mut query = if !title.trim().is_empty() {
        format!("recording:\"{}\"", escape_lucene(title.trim()))
    } else {
        String::new()
    };
    if let Some(artist) = artist.filter(|x| !x.trim().is_empty()) {
        if !query.is_empty() {
            query.push_str(" AND ");
        }
        query.push_str(&format!("artist:\"{}\"", escape_lucene(artist.trim())));
    }
    if let Some(album) = album.filter(|x| !x.trim().is_empty()) {
        if !query.is_empty() {
            query.push_str(" AND ");
        }
        query.push_str(&format!("release:\"{}\"", escape_lucene(album.trim())));
    }
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let data = search_json(client, &query, limit).await?;
    Ok(data
        .get("recordings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(meta_from_musicbrainz_recording)
        .filter(|m| m.has_core_identity())
        .take(limit)
        .collect())
}

pub async fn search_json(client: &reqwest::Client, query: &str, limit: usize) -> Result<Value> {
    let r = client
        .get("https://musicbrainz.org/ws/2/recording")
        .query(&[
            ("query", query),
            ("fmt", "json"),
            ("limit", &limit.to_string()),
        ])
        .send()
        .await?
        .error_for_status()?;
    Ok(r.json::<Value>().await?)
}

pub fn meta_from_musicbrainz_recording(item: &Value) -> TrackMeta {
    let mut m = TrackMeta::new(Provider::MusicBrainz);
    m.title = s(item, "title");
    m.artist = artist_credit(item);
    m.album_artist = m.artist.clone();
    m.isrc = item
        .get("isrcs")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    m.extra_fields.insert(
        "duration_seconds".into(),
        item.get("length")
            .and_then(Value::as_f64)
            .map(|x| (x / 1000.0).to_string())
            .unwrap_or_default(),
    );
    let mbid = s(item, "id");
    if !mbid.is_empty() {
        m.provider_ids.insert("musicbrainz".into(), mbid.clone());
        m.provider_ids.insert("musicbrainz_trackid".into(), mbid);
    }
    let disambiguation = s(item, "disambiguation");
    if !disambiguation.is_empty() {
        m.extra_fields
            .insert("disambiguation".into(), disambiguation);
    }
    if let Some(tags) = item.get("tags").and_then(Value::as_array) {
        let mut tags = tags
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect::<Vec<_>>();
        tags.sort();
        if let Some(first) = tags.first() {
            m.genre = first.to_string();
        }
    }
    let score = item.get("score").and_then(Value::as_f64).unwrap_or(0.0);
    m.confidence = ((score / 100.0).clamp(0.0, 1.0) * 0.5) as f32;

    let releases = item
        .get("releases")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let release = choose_release(&releases);
    if let Some(rel) = release {
        m.album = crate::matching::clean_album_name(&s(rel, "title"));
        m.release_date = s(rel, "date");
        m.year = m.release_date.chars().take(4).collect();
        let release_id = s(rel, "id");
        if !release_id.is_empty() {
            m.provider_ids
                .insert("musicbrainz_albumid".into(), release_id.clone());
            m.artwork_url = format!("https://coverartarchive.org/release/{release_id}/front-250");
        }
        if let Some(group) = rel.get("release-group") {
            let group_id = s(group, "id");
            if !group_id.is_empty() {
                m.provider_ids
                    .insert("musicbrainz_releasegroupid".into(), group_id);
            }
        }
        if let Some(country) = rel.get("country").and_then(Value::as_str) {
            m.extra_fields
                .insert("release_country".into(), country.into());
        }
        if let Some(status) = rel.get("status").and_then(Value::as_str) {
            m.extra_fields
                .insert("release_status".into(), status.into());
        }
    }
    m.source = Provider::MusicBrainz.name().into();
    m.source_url = if let Some(mbid) = m.provider_ids.get("musicbrainz").filter(|x| !x.is_empty()) {
        format!("https://musicbrainz.org/recording/{mbid}")
    } else {
        String::new()
    };
    m
}

fn choose_release(releases: &[Value]) -> Option<&Value> {
    releases.iter().min_by_key(|r| {
        let date = s(r, "date");
        let incomplete = if date.is_empty() { 1 } else { 0 };
        let title_missing = if s(r, "title").is_empty() { 1 } else { 0 };
        (incomplete, title_missing, date.clone())
    })
}

fn artist_credit(item: &Value) -> String {
    let credits = item
        .get("artist-credit")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if credits.is_empty() {
        return s(item, "artist");
    }
    let mut out = String::new();
    for c in credits {
        if let Some(artist) = c.get("artist") {
            let name = s(artist, "name").if_empty_owned(s(&c, "name"));
            if !name.is_empty() {
                if !out.is_empty() {
                    out.push_str(c.get("joinphrase").and_then(Value::as_str).unwrap_or(""));
                }
                out.push_str(&name);
            }
        } else if let Some(name) = c.get("name").and_then(Value::as_str) {
            out.push_str(name);
        }
    }
    out
}

fn s(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}
fn escape_lucene(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

trait IfEmptyOwned {
    fn if_empty_owned(self, other: String) -> String;
}
impl IfEmptyOwned for String {
    fn if_empty_owned(self, other: String) -> String {
        if self.is_empty() { other } else { self }
    }
}
