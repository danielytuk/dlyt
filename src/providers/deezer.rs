use crate::model::{Provider, TrackMeta};
use anyhow::Result;
use serde_json::Value;

pub async fn search(client: &reqwest::Client, query: &str, limit: usize) -> Result<Vec<TrackMeta>> {
    if query.trim().is_empty() {
        return Ok(Vec::new());
    }
    let r = client
        .get("https://api.deezer.com/search/track")
        .query(&[("q", query), ("limit", &limit.to_string())])
        .send()
        .await?
        .error_for_status()?;
    let data = r.json::<Value>().await?;
    let mut out = Vec::new();
    for item in data
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .take(limit)
    {
        out.push(meta_from_deezer_track(&item));
    }
    // Enrich the top few concurrently; details are independent per track.
    let detail_ids: Vec<Option<String>> = out
        .iter()
        .take(3)
        .map(|m| {
            m.provider_ids
                .get("deezer_track_id")
                .cloned()
                .filter(|x| !x.is_empty())
        })
        .collect();
    let details = futures::future::join_all(detail_ids.into_iter().map(|id| async move {
        match id {
            Some(id) => track_details(client, &id).await.ok(),
            None => None,
        }
    }))
    .await;
    for (m, detail) in out.iter_mut().take(3).zip(details) {
        if let Some(detail) = detail {
            *m = crate::matching::merge_meta_scoped(m, &detail, true, false);
        }
    }
    Ok(out)
}

pub async fn track_details(client: &reqwest::Client, id: &str) -> Result<TrackMeta> {
    let r = client
        .get(format!("https://api.deezer.com/track/{id}"))
        .send()
        .await?
        .error_for_status()?;
    let v = r.json::<Value>().await?;
    Ok(meta_from_deezer_track(&v))
}

pub fn meta_from_deezer_track(item: &Value) -> TrackMeta {
    let mut m = TrackMeta::new(Provider::Deezer);
    m.title = s(item, "title").if_empty_owned(s(item, "title_short"));
    m.artist = item.get("artist").map(|a| s(a, "name")).unwrap_or_default();
    if m.artist.is_empty() {
        m.artist = s(item, "artist_name");
    }
    m.album_artist = m.artist.clone();
    let album = item.get("album").cloned().unwrap_or_default();
    m.album = crate::matching::clean_album_name(
        &s(&album, "title").if_empty_owned(s(item, "album_name")),
    );
    m.artwork_url = s(&album, "cover_xl")
        .if_empty_owned(s(&album, "cover_big"))
        .if_empty_owned(s(item, "cover_xl"))
        .if_empty_owned(s(item, "image"));
    m.release_date = s(item, "release_date").if_empty_owned(s(&album, "release_date"));
    m.year = m.release_date.chars().take(4).collect();
    m.isrc = s(item, "isrc");
    m.track_number = num(item, "track_position");
    m.disc_number = num(item, "disk_number");
    m.disc_total = num(item, "disk_total");
    m.bpm = num(item, "bpm");
    m.key = s(item, "key");
    m.label = s(item, "label").if_empty_owned(s(&album, "label"));
    let duration = item
        .get("duration")
        .and_then(Value::as_f64)
        .or_else(|| {
            item.get("duration")
                .and_then(Value::as_str)
                .and_then(|x| x.parse::<f64>().ok())
        })
        .unwrap_or(0.0);
    if duration > 0.0 {
        m.extra_fields
            .insert("duration_seconds".into(), duration.to_string());
    }
    let rank = num(item, "rank");
    if !rank.is_empty() {
        m.extra_fields.insert("rank".into(), rank);
    }
    let explicit = item
        .get("explicit_lyrics")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    m.extra_fields.insert(
        "trackExplicitness".into(),
        if explicit {
            "explicit".into()
        } else {
            "cleaned".into()
        },
    );

    let id = num(item, "id");
    if !id.is_empty() {
        m.provider_ids.insert("deezer_track_id".into(), id.clone());
        m.provider_ids.insert("deezer".into(), id);
    }
    let artist_id = item.get("artist").map(|a| num(a, "id")).unwrap_or_default();
    if !artist_id.is_empty() {
        m.provider_ids.insert("deezer_artist_id".into(), artist_id);
    }
    let album_id = num(&album, "id").if_empty_owned(num(item, "album_id"));
    if !album_id.is_empty() {
        m.provider_ids.insert("deezer_album_id".into(), album_id);
    }
    if let Some(contributors) = item.get("contributors").and_then(Value::as_array) {
        let names = contributors
            .iter()
            .map(|c| s(c, "name"))
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>();
        if !names.is_empty() {
            m.extra_fields.insert("ARTISTS".into(), names.join(";"));
        }
    }
    m.source = Provider::Deezer.name().into();
    m.source_url = s(item, "link");
    m
}

fn s(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Number(x)) => x.to_string(),
        _ => String::new(),
    }
    .trim()
    .to_string()
}
fn num(v: &Value, key: &str) -> String {
    let x = s(v, key);
    if x == "0" || x == "0.0" {
        String::new()
    } else {
        x
    }
}

trait IfEmptyOwned {
    fn if_empty_owned(self, other: String) -> String;
}
impl IfEmptyOwned for String {
    fn if_empty_owned(self, other: String) -> String {
        if self.is_empty() { other } else { self }
    }
}
