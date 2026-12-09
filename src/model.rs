use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const CONFIDENCE_THRESHOLD: f32 = 0.80;
pub const MAX_PLAYLIST_JOBS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum OutputFormat {
    #[default]
    Mp3,
    Flac,
}

impl OutputFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Id3Version {
    #[default]
    V23,
    V24,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
pub enum Provider {
    Shazam,
    ITunes,
    MusicBrainz,
    Deezer,
    YouTubeMusic,
    JioSaavn,
    YouTubeTitle,
    User,
    Unknown,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Self::Shazam => "Shazam",
            Self::ITunes => "iTunes/Apple",
            Self::MusicBrainz => "MusicBrainz",
            Self::Deezer => "Deezer",
            Self::YouTubeMusic => "YouTube Music",
            Self::JioSaavn => "JioSaavn",
            Self::YouTubeTitle => "YouTubeTitle",
            Self::User => "User",
            Self::Unknown => "Unknown",
        }
    }

    pub fn reliability_prior(self) -> f32 {
        match self {
            Self::Shazam => 0.86,
            Self::ITunes => 0.88,
            Self::MusicBrainz => 0.90,
            Self::Deezer => 0.82,
            Self::YouTubeMusic => 0.78,
            Self::JioSaavn => 0.74,
            Self::YouTubeTitle => 0.35,
            Self::User => 1.00,
            Self::Unknown => 0.45,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Artwork {
    pub data: Vec<u8>,
    pub mime_type: String,
    pub source_url: String,
    pub provider: Option<Provider>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TrackMeta {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub release_date: String,
    pub year: String,
    pub genre: String,
    pub track_number: String,
    pub track_total: String,
    pub disc_number: String,
    pub disc_total: String,
    pub isrc: String,
    pub composer: String,
    pub label: String,
    pub copyright: String,
    pub bpm: String,
    pub key: String,
    pub remixer: String,
    pub lyrics: String,
    pub source: String,
    pub source_url: String,
    pub provider: ProviderSerde,
    pub provider_ids: BTreeMap<String, String>,
    pub extra_fields: BTreeMap<String, String>,
    pub artwork_url: String,
    #[serde(skip)]
    pub artwork: Option<Artwork>,
    pub confidence: f32,
    pub provenance: BTreeMap<String, String>,
    pub conflicts: Vec<String>,
}

// Serde cannot directly derive externally tagged enums in all contexts; keep a simple wrapper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderSerde {
    Shazam,
    ITunes,
    MusicBrainz,
    Deezer,
    YouTubeMusic,
    JioSaavn,
    YouTubeTitle,
    User,
    Unknown,
}

impl Default for ProviderSerde {
    fn default() -> Self {
        Self::Unknown
    }
}

impl From<ProviderSerde> for Provider {
    fn from(value: ProviderSerde) -> Self {
        match value {
            ProviderSerde::Shazam => Provider::Shazam,
            ProviderSerde::ITunes => Provider::ITunes,
            ProviderSerde::MusicBrainz => Provider::MusicBrainz,
            ProviderSerde::Deezer => Provider::Deezer,
            ProviderSerde::YouTubeMusic => Provider::YouTubeMusic,
            ProviderSerde::JioSaavn => Provider::JioSaavn,
            ProviderSerde::YouTubeTitle => Provider::YouTubeTitle,
            ProviderSerde::User => Provider::User,
            ProviderSerde::Unknown => Provider::Unknown,
        }
    }
}

impl From<Provider> for ProviderSerde {
    fn from(value: Provider) -> Self {
        match value {
            Provider::Shazam => Self::Shazam,
            Provider::ITunes => Self::ITunes,
            Provider::MusicBrainz => Self::MusicBrainz,
            Provider::Deezer => Self::Deezer,
            Provider::YouTubeMusic => Self::YouTubeMusic,
            Provider::JioSaavn => Self::JioSaavn,
            Provider::YouTubeTitle => Self::YouTubeTitle,
            Provider::User => Self::User,
            Provider::Unknown => Self::Unknown,
        }
    }
}

impl TrackMeta {
    pub fn new(provider: Provider) -> Self {
        Self {
            provider: provider.into(),
            source: provider.name().to_string(),
            ..Self::default()
        }
    }

    pub fn provider(&self) -> Provider {
        self.provider.into()
    }

    pub fn set_provider(&mut self, provider: Provider) {
        self.provider = provider.into();
        if self.source.is_empty() {
            self.source = provider.name().to_string();
        }
    }

    pub fn has_core_identity(&self) -> bool {
        !self.title.trim().is_empty()
            || !self.artist.trim().is_empty()
            || !self.isrc.trim().is_empty()
            || self.provider_ids.values().any(|v| !v.trim().is_empty())
    }

    pub fn core_key(&self) -> String {
        let title = crate::matching::normalize_text(&self.title);
        let artist = crate::matching::normalize_text(&self.artist);
        let album = crate::matching::normalize_text(&self.album);
        let version = crate::matching::version_tags(&self.title).join("+");
        if let Some(isrc) = nonempty_isrc(&self.isrc) {
            return format!("isrc:{isrc}");
        }
        for key in [
            "musicbrainz",
            "itunes",
            "deezer",
            "youtube",
            "jiosaavn",
            "shazam",
        ] {
            if let Some(v) = self.provider_ids.get(key).filter(|v| !v.trim().is_empty()) {
                return format!("{key}:{v}");
            }
        }
        format!("{artist}|{title}|{album}|{version}")
    }

    pub fn output_stem(&self, track_prefix: Option<u32>, total: Option<u32>) -> String {
        let artist = self.artist.trim();
        let title = self.title.trim();
        let core = match (artist.is_empty(), title.is_empty()) {
            (false, false) => format!("{artist} - {title}"),
            (true, false) => title.to_string(),
            (false, true) => artist.to_string(),
            (true, true) => "audio".to_string(),
        };
        if let Some(index) = track_prefix.filter(|i| *i > 0) {
            let width = total.unwrap_or(index).to_string().len().max(2);
            format!("{:0width$} {core}", index, width = width)
        } else {
            core
        }
    }
}

pub fn nonempty_isrc(value: &str) -> Option<String> {
    let compact: String = value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if compact.len() == 12 {
        Some(compact.to_uppercase())
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FieldConfidence(pub BTreeMap<String, f32>);

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SourceHints {
    pub source_url: String,
    pub source_type: String,
    pub raw_title: String,
    pub parsed_artist: String,
    pub parsed_title: String,
    pub channel: String,
    pub description: String,
    pub playlist_title: String,
    pub playlist_index: Option<u32>,
    pub playlist_total: Option<u32>,
    pub duration_seconds: Option<f32>,
    pub filename: String,
    pub existing_tags: BTreeMap<String, String>,
    pub source_id: String,
    pub language: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CandidateScore {
    pub match_confidence: f32,
    pub evidence_tier: MatchTier,
    pub field_confidence: BTreeMap<String, f32>,
    pub match_margin: f32,
    pub independent_agreements: u32,
    pub hard_identity_match: bool,
    pub blocking_conflicts: Vec<String>,
    pub conflicts: Vec<String>,
    pub explanation: Vec<String>,
    pub completeness: f32,
    pub provider: ProviderSerde,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, PartialOrd, Ord)]
pub enum MatchTier {
    #[default]
    NoMatch,
    Weak,
    Partial,
    Confident,
    Verified,
}

impl MatchTier {
    pub fn for_score(score: f32) -> Self {
        if score >= 0.95 {
            Self::Verified
        } else if score >= CONFIDENCE_THRESHOLD {
            Self::Confident
        } else if score >= 0.50 {
            Self::Partial
        } else if score > 0.0 {
            Self::Weak
        } else {
            Self::NoMatch
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoredCandidate {
    pub meta: TrackMeta,
    pub score: CandidateScore,
}

impl ScoredCandidate {
    pub fn confidence(&self) -> f32 {
        self.score.match_confidence
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MetadataResult {
    pub chosen: Option<TrackMeta>,
    pub candidates: Vec<ScoredCandidate>,
    pub auto_filled: bool,
    pub queried_providers: Vec<ProviderSerde>,
    pub diagnostics: Vec<String>,
    pub stop_reason: String,
}
