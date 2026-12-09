use crate::model::{Provider, TrackMeta};
use anyhow::Result;
use serde_json::Value;

pub async fn search(client: &reqwest::Client, query: &str, limit: usize) -> Result<Vec<TrackMeta>> {
    search_songs(client, query, limit).await
}

pub async fn search_songs(
    client: &reqwest::Client,
    query: &str,
    limit: usize,
) -> Result<Vec<TrackMeta>> {
    if query.trim().is_empty() {
        return Ok(Vec::new());
    }
    let data = api_call(
        client,
        "search.getResults",
        &[
            ("q".to_string(), query.to_string()),
            ("p".to_string(), "1".into()),
            ("n".to_string(), limit.to_string()),
        ],
    )
    .await?;
    let results = data
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for item in results.into_iter().take(limit) {
        let mut m = meta_from_jiosaavn_song(&item);
        if let Some(id) = m
            .provider_ids
            .get("jiosaavn_id")
            .cloned()
            .filter(|x| !x.is_empty())
        {
            if let Ok(detail) = song_details(client, &id).await {
                m = crate::matching::merge_meta_scoped(&m, &detail, true, false);
            }
        }
        out.push(m);
    }
    Ok(out)
}

pub async fn song_details(client: &reqwest::Client, pids: &str) -> Result<TrackMeta> {
    let data = api_call(
        client,
        "song.getDetails",
        &[("pids".to_string(), pids.to_string())],
    )
    .await?;
    let song = if let Some(obj) = data.as_object().and_then(|o| o.get(pids)).cloned() {
        obj
    } else if let Some(arr) = data
        .get("songs")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned()
    {
        arr
    } else if let Some(obj) = data
        .as_object()
        .and_then(|o| o.values().find(|v| v.is_object()).cloned())
    {
        obj
    } else {
        data
    };
    Ok(meta_from_jiosaavn_song(&song))
}

pub async fn album_details(client: &reqwest::Client, album_id: &str) -> Result<Vec<TrackMeta>> {
    let data = api_call(
        client,
        "content.getAlbumDetails",
        &[("albumid".to_string(), album_id.to_string())],
    )
    .await?;
    let songs = data
        .get("songs")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| data.get("list").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    Ok(songs.iter().map(meta_from_jiosaavn_song).collect())
}

pub async fn playlist_details(client: &reqwest::Client, list_id: &str) -> Result<Vec<TrackMeta>> {
    let data = api_call(
        client,
        "playlist.getDetails",
        &[("listid".to_string(), list_id.to_string())],
    )
    .await?;
    let songs = data
        .get("songs")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| data.get("list").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    Ok(songs.iter().map(meta_from_jiosaavn_song).collect())
}

pub async fn lyrics(client: &reqwest::Client, lyrics_id: &str) -> Result<String> {
    let data = api_call(
        client,
        "lyrics.getLyrics",
        &[("lyrics_id".to_string(), lyrics_id.to_string())],
    )
    .await?;
    Ok(html_unescape(&s(&data, "lyrics")))
}

pub async fn api_call(
    client: &reqwest::Client,
    call: &str,
    params: &[(String, String)],
) -> Result<Value> {
    let mut query = vec![
        ("__call".into(), call.into()),
        ("_format".into(), "json".into()),
        ("_marker".into(), "0".into()),
        ("ctx".into(), "web6dot0".into()),
        ("api_version".into(), "4".into()),
    ];
    query.extend(params.iter().cloned());
    let r = client
        .get("https://www.jiosaavn.com/api.php")
        .query(&query)
        .send()
        .await?
        .error_for_status()?;
    let v = r.json::<Value>().await?;
    Ok(v)
}

pub fn meta_from_jiosaavn_song(item: &Value) -> TrackMeta {
    let more = item.get("more_info").cloned().unwrap_or_default();
    let mut m = TrackMeta::new(Provider::JioSaavn);
    m.title = html_unescape(
        &s(item, "title")
            .if_empty_owned(s(item, "song"))
            .if_empty_owned(s(item, "name")),
    );
    m.artist = html_unescape(
        &s(item, "primary_artists")
            .if_empty_owned(s(item, "singers"))
            .if_empty_owned(s(item, "artist"))
            .if_empty_owned(artist_map(item, "primary_artists")),
    );
    let featured = s(item, "featured_artists").if_empty_owned(artist_map(item, "featured_artists"));
    if !featured.is_empty() && !m.artist.is_empty() {
        m.extra_fields.insert(
            "ARTISTS".into(),
            format!("{};{}", m.artist, html_unescape(&featured)),
        );
    } else if !featured.is_empty() {
        m.artist = html_unescape(&featured);
    }
    let album_obj = item.get("album").cloned().unwrap_or_default();
    let album_name = if album_obj.is_object() {
        s(&album_obj, "name").if_empty_owned(s(&album_obj, "title"))
    } else {
        album_obj.as_str().unwrap_or("").to_string()
    };
    m.album = crate::matching::clean_album_name(&html_unescape(
        &album_name.if_empty_owned(s(item, "album_name")),
    ));
    m.album_artist = m.artist.clone();
    m.release_date = s(item, "release_date")
        .if_empty_owned(s(&more, "release_date"))
        .if_empty_owned(s(item, "year"));
    m.year = s(item, "year").if_empty_owned(m.release_date.chars().take(4).collect());
    m.label = html_unescape(
        &s(item, "label")
            .if_empty_owned(s(&more, "label"))
            .if_empty_owned(s(item, "copyright_text")),
    );
    m.copyright =
        html_unescape(&s(item, "copyright_text").if_empty_owned(s(&more, "copyright_text")));
    m.artwork_url = upgrade_jiosaavn_artwork(
        &s(item, "image")
            .if_empty_owned(s(item, "image_url"))
            .if_empty_owned(s(item, "imageUrl")),
    );
    let id = s(item, "id")
        .if_empty_owned(s(item, "song_id"))
        .if_empty_owned(s(item, "pids"));
    if !id.is_empty() {
        m.provider_ids.insert("jiosaavn_id".into(), id.clone());
        m.provider_ids.insert("jiosaavn".into(), id);
    }
    let perma = s(item, "perma_url").if_empty_owned(s(item, "url"));
    m.source_url = perma;
    let duration = s(item, "duration").if_empty_owned(s(&more, "duration"));
    if let Ok(seconds) = duration.parse::<f32>() {
        m.extra_fields
            .insert("duration_seconds".into(), seconds.to_string());
    }
    if s(item, "has_lyrics").if_empty_owned(s(&more, "has_lyrics")) == "true" {
        let lyrics_id = s(item, "lyrics_id")
            .if_empty_owned(s(&more, "lyrics_id"))
            .if_empty_owned(id_for_lyrics(item));
        if !lyrics_id.is_empty() {
            m.extra_fields.insert("lyrics_id".into(), lyrics_id);
        }
    }
    if let Some(language) = s(item, "language")
        .if_empty_owned(s(&more, "language"))
        .into_option()
    {
        m.extra_fields.insert("language".into(), language);
    }
    m.source = Provider::JioSaavn.name().into();
    m
}

fn id_for_lyrics(item: &Value) -> String {
    s(item, "id").if_empty_owned(s(item, "song_id"))
}
fn artist_map(item: &Value, key: &str) -> String {
    let mut names = Vec::new();
    let map = item
        .get("artistMap")
        .or_else(|| item.get("artist_map"))
        .cloned()
        .unwrap_or_default();
    let list = map
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for a in list {
        let name = s(&a, "name").if_empty_owned(s(&a, "title"));
        if !name.is_empty() {
            names.push(name);
        }
    }
    names.join(", ")
}

pub fn upgrade_jiosaavn_artwork(url: &str) -> String {
    let u = url.trim();
    if u.is_empty() {
        return String::new();
    }
    let u = u.replace("50x50", "500x500").replace("150x150", "500x500");
    if let Some(rest) = u.strip_prefix("http://") {
        format!("https://{rest}")
    } else {
        u.replace("http://", "https://")
    }
}
pub fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
}
fn s(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Number(x)) => x.to_string(),
        Some(Value::Bool(x)) => x.to_string(),
        _ => String::new(),
    }
    .trim()
    .to_string()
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
