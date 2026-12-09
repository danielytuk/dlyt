pub mod deezer;
pub mod itunes;
pub mod jiosaavn;
pub mod musicbrainz;
pub mod shazam;
pub mod youtube_music;

use crate::model::{Provider, SourceHints, TrackMeta};
use anyhow::Result;
use reqwest::Client;

pub const PROVIDER_ORDER: &[Provider] = &[
    Provider::Shazam,
    Provider::ITunes,
    Provider::MusicBrainz,
    Provider::Deezer,
    Provider::YouTubeMusic,
    Provider::JioSaavn,
];

pub const FALLBACK_ORDER: &[Provider] = &[
    Provider::ITunes,
    Provider::MusicBrainz,
    Provider::Deezer,
    Provider::YouTubeMusic,
    Provider::JioSaavn,
];

/// Shared provider interface. Shazam uses audio recognition; other providers share query search.
pub trait MetadataProvider {
    fn provider(&self) -> Provider;
    async fn search(&self, query: &str, hints: &SourceHints) -> Result<Vec<TrackMeta>>;
}

pub fn http_client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent("DLYT/0.1 (+https://github.com/danielytuk/dlyt)")
        .timeout(std::time::Duration::from_secs(25))
        .build()?)
}

pub async fn search_provider(
    client: &Client,
    provider: Provider,
    query: &str,
    limit: usize,
) -> Result<Vec<TrackMeta>> {
    match provider {
        Provider::ITunes => itunes::search(client, query, limit).await,
        Provider::MusicBrainz => musicbrainz::search(client, query, limit).await,
        Provider::Deezer => deezer::search(client, query, limit).await,
        Provider::YouTubeMusic => youtube_music::search(client, query, limit).await,
        Provider::JioSaavn => jiosaavn::search(client, query, limit).await,
        Provider::Shazam => Ok(Vec::new()), // Shazam is audio recognition, not a query provider.
        _ => Ok(Vec::new()),
    }
}

pub fn query_from_hints(hints: &SourceHints, best: Option<&TrackMeta>) -> String {
    let mut parts = Vec::new();
    let artist = hints.parsed_artist.trim();
    let title = if hints.parsed_title.is_empty() {
        hints.raw_title.trim()
    } else {
        hints.parsed_title.trim()
    };
    if !artist.is_empty() {
        parts.push(artist.to_string());
    }
    if !title.is_empty() {
        parts.push(title.to_string());
    }
    if parts.is_empty() {
        parts.push(hints.raw_title.trim().to_string());
    }
    if let Some(m) = best {
        let b_artist = m.artist.trim();
        let b_title = m.title.trim();
        if !b_artist.is_empty() || !b_title.is_empty() {
            let mut alt = Vec::new();
            if !b_artist.is_empty() {
                alt.push(b_artist.to_string());
            }
            if !b_title.is_empty() {
                alt.push(b_title.to_string());
            }
            if alt != parts {
                parts = alt;
            }
        }
    }
    if let Some(isrc) = crate::model::nonempty_isrc(best.map(|m| m.isrc.as_str()).unwrap_or("")) {
        return format!("isrc:{isrc}");
    }
    parts.join(" ").trim().to_string()
}

pub fn query_variants(hints: &SourceHints, best: Option<&TrackMeta>) -> Vec<String> {
    let q = query_from_hints(hints, best);
    let mut out = vec![q.clone()];
    let artist = hints.parsed_artist.clone();
    let title = if hints.parsed_title.is_empty() {
        hints.raw_title.clone()
    } else {
        hints.parsed_title.clone()
    };
    out.extend(crate::matching::itunes_search_variants(&artist, &title));
    out.into_iter()
        .filter(|x| !x.trim().is_empty())
        .fold(Vec::new(), |mut acc, x| {
            if !acc.contains(&x) {
                acc.push(x);
            }
            acc
        })
        .into_iter()
        .take(4)
        .collect()
}

pub async fn fetch_artwork(client: &Client, url: &str) -> Result<crate::model::Artwork> {
    if url.trim().is_empty() {
        anyhow::bail!("no artwork URL");
    }
    let parsed = url::Url::parse(url.trim())?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        anyhow::bail!("unsupported artwork URL scheme");
    }
    let response = client.get(parsed).send().await?.error_for_status()?;
    let mime_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|x| x.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    let mut data = response.bytes().await?.to_vec();
    if data.len() > 8 * 1024 * 1024 {
        data.truncate(8 * 1024 * 1024);
    }
    if data.is_empty() {
        anyhow::bail!("empty artwork");
    }
    Ok(crate::model::Artwork {
        data,
        mime_type,
        source_url: url.to_string(),
        provider: None,
    })
}

pub fn artwork_mime_from_data(data: &[u8], fallback: &str) -> String {
    if !fallback.trim().is_empty() {
        fallback.to_string()
    } else {
        crate::tagging::guess_mime(data).to_string()
    }
}
