use crate::model::{Provider, TrackMeta};
use anyhow::Result;
use serde_json::Value;

pub async fn search(client: &reqwest::Client, query: &str, limit: usize) -> Result<Vec<TrackMeta>> {
    let _ = client; // ytmusic-rs owns its shared-style request client in this adapter.
    search_youtube_music(query, limit).await
}

#[cfg(feature = "youtube-music")]
async fn search_youtube_music(query: &str, limit: usize) -> Result<Vec<TrackMeta>> {
    let yt = ytmusicapi::YTMusic::new()?;
    let results = yt
        .search(
            query,
            Some(ytmusicapi::SearchFilter::Songs),
            None,
            limit,
            false,
        )
        .await?;
    let mut out = Vec::new();
    for item in results.into_iter() {
        if let Some(m) = meta_from_ytmusic_json(&item) {
            out.push(m);
        }
        if out.len() >= limit {
            break;
        }
    }
    if out.is_empty() { /* Return no match rather than scanning unrelated videos. */ }
    Ok(out)
}

#[cfg(not(feature = "youtube-music"))]
async fn search_youtube_music(_query: &str, _limit: usize) -> Result<Vec<TrackMeta>> {
    Ok(Vec::new())
}

pub fn meta_from_ytmusic_json(item: &Value) -> Option<TrackMeta> {
    let mut m = TrackMeta::new(Provider::YouTubeMusic);
    m.title = s(item, "title").if_empty_owned(s(item, "name"));
    if m.title.is_empty() {
        m.title = nested_text(item.get("title")).unwrap_or_default();
    }
    m.artist = s(item, "artist").if_empty_owned(s(item, "author"));
    if m.artist.is_empty() {
        m.artist = artists(item);
    }
    m.album = s(item, "album").if_empty_owned(s(item, "albumName"));
    if m.album.is_empty() {
        if let Some(album) = item.get("album") {
            m.album = s(album, "name").if_empty_owned(s(album, "title"));
        }
    }
    m.album_artist = m.artist.clone();
    m.release_date = s(item, "releaseDate").if_empty_owned(s(item, "release_date"));
    m.year = s(item, "year").if_empty_owned(m.release_date.chars().take(4).collect());
    m.duration_seconds_extra(item);
    let video_id = s(item, "videoId").if_empty_owned(s(item, "id"));
    if !video_id.is_empty() {
        m.provider_ids.insert("youtube".into(), video_id.clone());
        m.provider_ids
            .insert("youtube_music".into(), video_id.clone());
        m.source_url = format!("https://music.youtube.com/watch?v={video_id}");
    }
    let artwork = thumbnails(item);
    if !artwork.is_empty() {
        m.artwork_url = artwork;
    }
    if let Some(explicit) = item.get("isExplicit").and_then(Value::as_bool) {
        m.extra_fields.insert(
            "trackExplicitness".into(),
            if explicit {
                "explicit".into()
            } else {
                "cleaned".into()
            },
        );
    }
    m.source = Provider::YouTubeMusic.name().into();
    if m.title.is_empty() || m.artist.is_empty() {
        return None;
    }
    Some(m)
}

trait DurationExtra {
    fn duration_seconds_extra(&mut self, item: &Value);
}
impl DurationExtra for TrackMeta {
    fn duration_seconds_extra(&mut self, item: &Value) {
        let raw = s(item, "duration").if_empty_owned(s(item, "length"));
        if !raw.is_empty() {
            if let Ok(seconds) = raw.parse::<f32>() {
                self.extra_fields
                    .insert("duration_seconds".into(), seconds.to_string());
            } else if let Some(seconds) = parse_duration(&raw) {
                self.extra_fields
                    .insert("duration_seconds".into(), seconds.to_string());
            }
        }
    }
}

fn artists(item: &Value) -> String {
    let mut out = Vec::new();
    if let Some(list) = item.get("artists").and_then(Value::as_array) {
        for a in list {
            let name = s(a, "name").if_empty_owned(s(a, "title"));
            if !name.is_empty() {
                out.push(name);
            }
        }
    }
    if out.is_empty() {
        if let Some(list) = item.get("artist").and_then(Value::as_array) {
            for a in list {
                let name = s(a, "name");
                if !name.is_empty() {
                    out.push(name);
                }
            }
        }
    }
    out.join(", ")
}

fn thumbnails(item: &Value) -> String {
    for key in ["thumbnails", "thumbnail", "images", "artwork"] {
        if let Some(arr) = item.get(key).and_then(Value::as_array) {
            if let Some(last) = arr.iter().rev().find_map(|t| {
                s(t, "url")
                    .if_empty_owned(s(t, "src"))
                    .if_empty_owned(s(t, "image"))
                    .if_empty_owned(s(t, "thumbnailUrl"))
                    .if_empty_owned(s(t, "thumbnail_url"))
                    .into_option()
            }) {
                return last;
            }
        }
    }
    String::new()
}

fn nested_text(v: Option<&Value>) -> Option<String> {
    let v = v?;
    if let Some(s) = v.as_str() {
        return Some(s.into());
    }
    v.get("text")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            v.get("simpleText")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
}
fn s(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| v.get(key).and_then(Value::as_f64).map(|x| x.to_string()))
        .unwrap_or_default()
        .trim()
        .to_string()
}
fn parse_duration(s: &str) -> Option<f32> {
    let parts = s.split(':').collect::<Vec<_>>();
    if parts.is_empty() {
        return None;
    }
    let mut total = 0f32;
    for p in parts {
        total = total * 60.0 + p.parse::<f32>().ok()?;
    }
    Some(total)
}

trait IfEmptyOwned {
    fn if_empty_owned(self, other: String) -> String;
    fn into_option(self) -> Option<String>;
}
impl IfEmptyOwned for String {
    fn if_empty_owned(self, other: String) -> String {
        if self.is_empty() { other } else { self }
    }
    fn into_option(self) -> Option<String> {
        if self.is_empty() { None } else { Some(self) }
    }
}
