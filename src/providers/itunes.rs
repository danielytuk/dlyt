use crate::matching::{
    clean_album_name, itunes_search_variants, normalize_text, title_similarity, token_jaccard,
};
use crate::model::{Provider, TrackMeta};
use anyhow::Result;
use serde_json::Value;

pub async fn search(client: &reqwest::Client, query: &str, limit: usize) -> Result<Vec<TrackMeta>> {
    search_artist_title(client, "", query, limit).await
}

pub async fn search_artist_title(
    client: &reqwest::Client,
    artist: &str,
    title: &str,
    limit: usize,
) -> Result<Vec<TrackMeta>> {
    let mut out = Vec::new();
    let terms = if artist.trim().is_empty() && title.trim().is_empty() {
        vec![query_placeholder()]
    } else if artist.trim().is_empty() || title.trim().is_empty() {
        vec![
            format!("{} {}", artist.trim(), title.trim())
                .trim()
                .to_string(),
        ]
    } else {
        itunes_search_variants(artist, title)
    };
    for term in terms.into_iter().take(2) {
        let data = itunes_search(client, &term, limit).await?;
        let res = data
            .get("results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for item in res {
            if !item
                .get("trackName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .is_empty()
                && !item
                    .get("artistName")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .is_empty()
            {
                let m = meta_from_itunes_item(&item);
                if !title.is_empty() && token_jaccard(title, &m.title) < 0.18 {
                    continue;
                }
                out.push(m);
            }
        }
        if out.len() >= limit {
            break;
        }
    }
    Ok(dedup(out).into_iter().take(limit).collect())
}

pub async fn itunes_search(client: &reqwest::Client, term: &str, limit: usize) -> Result<Value> {
    let r = client
        .get("https://itunes.apple.com/search")
        .query(&[
            ("term", term),
            ("media", "music"),
            ("entity", "song"),
            ("limit", &limit.to_string()),
        ])
        .send()
        .await?
        .error_for_status()?;
    Ok(r.json::<Value>().await?)
}

pub async fn itunes_lookup(client: &reqwest::Client, track_id: &str) -> Result<Value> {
    itunes_lookup_params(client, track_id, None, 1).await
}

pub async fn itunes_lookup_params(
    client: &reqwest::Client,
    id: &str,
    entity: Option<&str>,
    limit: usize,
) -> Result<Value> {
    let mut params = vec![
        ("id".to_string(), id.to_string()),
        ("limit".to_string(), limit.to_string()),
    ];
    if let Some(entity) = entity {
        params.push(("entity".to_string(), entity.to_string()));
    }
    let r = client
        .get("https://itunes.apple.com/lookup")
        .query(&params)
        .send()
        .await?
        .error_for_status()?;
    Ok(r.json::<Value>().await?)
}

pub async fn itunes_lookup_album_tracks(
    client: &reqwest::Client,
    collection_id: &str,
    limit: usize,
) -> Result<Vec<TrackMeta>> {
    if !collection_id.chars().all(|c| c.is_ascii_digit()) || collection_id.is_empty() {
        return Ok(Vec::new());
    }
    let data = itunes_lookup_params(client, collection_id, Some("song"), limit).await?;
    let mut out = Vec::new();
    for item in data
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        if item.get("kind").and_then(Value::as_str) == Some("song")
            && !item
                .get("trackName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .is_empty()
        {
            let mut m = meta_from_itunes_item(&item);
            m.source = Provider::ITunes.name().into();
            m.album = clean_album_name(&m.album);
            out.push(m);
        }
    }
    Ok(out)
}

pub async fn quick_itunes_enrich(client: &reqwest::Client, base: &TrackMeta) -> Result<TrackMeta> {
    enrich_after_user_choice_itunes(client, base).await
}

pub async fn enrich_after_user_choice_itunes(
    client: &reqwest::Client,
    anchor: &TrackMeta,
) -> Result<TrackMeta> {
    let mut meta = anchor.clone();
    let mut chosen: Option<Value> = None;

    if let Some(isrc) = crate::model::nonempty_isrc(&meta.isrc) {
        if let Ok(data) = itunes_search(client, &format!("isrc:{isrc}"), 8).await {
            chosen = data
                .get("results")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .cloned();
        }
    }
    if chosen.is_none() && !meta.artist.is_empty() && !meta.title.is_empty() {
        let terms = itunes_search_variants(&meta.artist, &meta.title);
        if let Some(term) = terms.first() {
            if let Ok(data) = itunes_search(client, term, 10).await {
                let res = data
                    .get("results")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                chosen = pick_best_itunes_result(&res, &meta.artist, &meta.title)
                    .or_else(|| res.first().cloned());
            }
        }
    }

    if let Some(item) = chosen {
        let filled = meta_from_itunes_item(&item);
        meta = crate::matching::merge_meta_scoped(&meta, &filled, true, false);
        let track_id = meta
            .provider_ids
            .get("itunes_track_id")
            .cloned()
            .unwrap_or_default();
        if !track_id.is_empty() {
            if let Ok(data) = itunes_lookup(client, &track_id).await {
                if let Some(item) = data
                    .get("results")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                {
                    let incoming = meta_from_itunes_item(item);
                    meta = crate::matching::merge_meta_scoped(&meta, &incoming, true, false);
                }
            }
        }
    }
    meta.album = clean_album_name(&meta.album);
    if meta.album_artist.trim().is_empty() {
        meta.album_artist = meta.artist.clone();
    }
    meta.source = Provider::ITunes.name().into();
    Ok(meta)
}

pub fn pick_best_itunes_result(
    results: &[Value],
    want_artist: &str,
    want_title: &str,
) -> Option<Value> {
    let wa = normalize_text(want_artist);
    let wt = normalize_text(want_title);
    let mut best = None;
    let mut best_score = -999.0f32;
    for item in results {
        let a = normalize_text(item.get("artistName").and_then(Value::as_str).unwrap_or(""));
        let t = normalize_text(item.get("trackName").and_then(Value::as_str).unwrap_or(""));
        let title_sim = token_jaccard(
            want_title,
            item.get("trackName").and_then(Value::as_str).unwrap_or(""),
        );
        let mut score = 0.0;
        if !wt.is_empty() && t.contains(&wt) {
            score += 6.0;
        }
        if !wa.is_empty() && a.contains(&wa) {
            score += 6.0;
        }
        if !wt.is_empty() && t == wt {
            score += 3.0;
        }
        if !wa.is_empty() && a == wa {
            score += 3.0;
        }
        if item.get("kind").and_then(Value::as_str) == Some("song") {
            score += 1.0;
        }
        if t.contains("karaoke") {
            score -= 2.0;
        }
        if !wt.is_empty() && title_sim < 0.20 {
            score -= 8.0;
        } else if !wt.is_empty() && title_sim < 0.35 {
            score -= 3.0;
        }
        if score > best_score {
            best_score = score;
            best = Some(item.clone());
        }
    }
    best
}

pub fn meta_from_itunes_item(item: &Value) -> TrackMeta {
    let mut m = TrackMeta::new(Provider::ITunes);
    m.title = s(item, "trackName");
    m.artist = s(item, "artistName");
    m.album_artist = m.artist.clone();
    m.album = clean_album_name(&s(item, "collectionName"));
    m.genre = s(item, "primaryGenreName");
    m.release_date = s(item, "releaseDate");
    m.year = m
        .release_date
        .chars()
        .take(4)
        .collect::<String>()
        .chars()
        .filter(|c| c.is_ascii_digit())
        .take(4)
        .collect();
    m.track_number = num(item, "trackNumber");
    m.track_total = num(item, "trackTotal").if_empty_owned(num(item, "trackCount"));
    m.disc_number = num(item, "discNumber");
    m.disc_total = num(item, "discTotal").if_empty_owned(num(item, "discCount"));
    m.copyright = s(item, "copyright");
    m.source = Provider::ITunes.name().into();
    m.source_url = s(item, "trackViewUrl").if_empty_owned(s(item, "collectionViewUrl"));

    let track_id = num(item, "trackId");
    let collection_id = num(item, "collectionId");
    let artist_id = num(item, "artistId");
    if !track_id.is_empty() {
        m.provider_ids
            .insert("itunes_track_id".into(), track_id.clone());
        m.provider_ids.insert("itunes".into(), track_id);
    }
    if !collection_id.is_empty() {
        m.provider_ids
            .insert("itunes_collection_id".into(), collection_id);
    }
    if !artist_id.is_empty() {
        m.provider_ids.insert("itunes_artist_id".into(), artist_id);
    }
    let art = s(item, "artworkUrl100")
        .if_empty_owned(s(item, "artworkUrl60"))
        .if_empty_owned(s(item, "artworkUrl30"));
    m.artwork_url = if art.is_empty() {
        String::new()
    } else {
        upgrade_artwork_url(&art)
    };
    m.extra_fields.insert("artwork_url_original".into(), art);
    for key in [
        "trackExplicitness",
        "trackViewUrl",
        "collectionViewUrl",
        "artistViewUrl",
        "trackTimeMillis",
        "kind",
        "wrapperType",
        "country",
        "currency",
        "price",
        "trackPrice",
        "collectionPrice",
        "primaryGenreName",
    ] {
        let v = s(item, key);
        if !v.is_empty() {
            m.extra_fields.insert(key.into(), v);
        }
    }
    m
}

pub fn upgrade_artwork_url(artwork_url: &str) -> String {
    // Conservative NxNbb upgrade; preserve extension and non-Apple URLs.
    if artwork_url.is_empty() {
        return String::new();
    }
    let re = regex::Regex::new(r"(?i)/\d+x\d+bb\.(jpg|png)$").unwrap();
    let upgraded = re.replace(artwork_url, "/1200x1200bb.${1}").to_string();
    if upgraded != artwork_url {
        return upgraded;
    }
    artwork_url.to_string()
}

fn s(item: &Value, key: &str) -> String {
    item.get(key)
        .map(value_to_string)
        .unwrap_or_default()
        .trim()
        .to_string()
}
fn num(item: &Value, key: &str) -> String {
    let v = s(item, key);
    if v == "0" { String::new() } else { v }
}
fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(x) => x.clone(),
        Value::Number(x) => x.to_string(),
        Value::Bool(x) => x.to_string(),
        _ => String::new(),
    }
}
fn query_placeholder() -> String {
    String::new()
}
fn dedup(items: Vec<TrackMeta>) -> Vec<TrackMeta> {
    items.into_iter().fold(Vec::new(), |mut acc, m| {
        if !acc.iter().any(|x: &TrackMeta| {
            normalize_text(&x.artist) == normalize_text(&m.artist)
                && normalize_text(&x.title) == normalize_text(&m.title)
                && normalize_text(&x.album) == normalize_text(&m.album)
        }) {
            acc.push(m);
        }
        acc
    })
}

trait IfEmptyOwned {
    fn if_empty_owned(self, other: String) -> String;
}
impl IfEmptyOwned for String {
    fn if_empty_owned(self, other: String) -> String {
        if self.is_empty() { other } else { self }
    }
}

// Keep title_similarity referenced for API compatibility.
#[allow(dead_code)]
fn _sim(a: &str, b: &str) -> f32 {
    title_similarity(a, b)
}
