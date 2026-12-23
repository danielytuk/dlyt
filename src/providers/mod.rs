pub mod deezer;
pub mod itunes;
pub mod jiosaavn;
pub mod musicbrainz;
pub mod shazam;
pub mod youtube_music;

use crate::model::{Provider, SourceHints, TrackMeta};
use anyhow::Result;
use reqwest::Client;
use std::sync::OnceLock;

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
    fn search(
        &self,
        query: &str,
        hints: &SourceHints,
    ) -> impl std::future::Future<Output = Result<Vec<TrackMeta>>> + Send;
}

pub fn http_client() -> Result<Client> {
    static CLIENT: OnceLock<std::result::Result<Client, String>> = OnceLock::new();
    let built = CLIENT.get_or_init(|| {
        Client::builder()
            .user_agent("DLYT/0.1 (+https://github.com/danielytuk/dlyt)")
            .timeout(std::time::Duration::from_secs(25))
            .pool_max_idle_per_host(16)
            .tcp_nodelay(true)
            .build()
            .map_err(|e| e.to_string())
    });
    match built {
        Ok(client) => Ok(client.clone()),
        Err(err) => anyhow::bail!("build provider HTTP client: {err}"),
    }
}

pub async fn search_provider(
    client: &Client,
    provider: Provider,
    query: &str,
    limit: usize,
) -> Result<Vec<TrackMeta>> {
    let fut = async {
        match provider {
            Provider::ITunes => itunes::search(client, query, limit).await,
            Provider::MusicBrainz => musicbrainz::search(client, query, limit).await,
            Provider::Deezer => deezer::search(client, query, limit).await,
            Provider::YouTubeMusic => youtube_music::search(client, query, limit).await,
            Provider::JioSaavn => jiosaavn::search(client, query, limit).await,
            Provider::Shazam => Ok(Vec::new()), // Shazam is audio recognition, not a query provider.
            _ => Ok(Vec::new()),
        }
    };
    match tokio::time::timeout(std::time::Duration::from_secs(20), fut).await {
        Ok(result) => result,
        Err(_) => anyhow::bail!("{} timed out after 20s", provider.name()),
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
        // When the source declares an identity version (remix, live, ...)
        // that the current best candidate lacks, keep querying with the
        // source title so providers can return the actual remix/version
        // instead of reinforcing the original recording.
        let source_title = if hints.parsed_title.is_empty() {
            hints.raw_title.trim()
        } else {
            hints.parsed_title.trim()
        };
        let version_mismatch =
            crate::matching::has_blocking_version_conflict(source_title, b_title);
        if !version_mismatch && (!b_artist.is_empty() || !b_title.is_empty()) {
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
    let response = client
        .get(parsed)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await?
        .error_for_status()?;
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
    if let Some(len) = response.content_length()
        && len > 32 * 1024 * 1024
    {
        anyhow::bail!("artwork too large ({len} bytes)");
    }
    let data = response.bytes().await?.to_vec();
    if data.len() > 32 * 1024 * 1024 {
        anyhow::bail!("artwork too large ({} bytes)", data.len());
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
