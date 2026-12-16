use super::diagnose::{ErrorKind, classify_playability};
use anyhow::{Result, anyhow};
use serde_json::Value;

#[derive(Debug, Clone)]
pub struct CipherInfo {
    pub url: String,
    pub s: String,
    pub sp: String,
}

#[derive(Debug, Clone)]
pub struct AudioFormat {
    pub url: String,
    pub mime: String,
    pub bitrate: u64,
    pub itag: u64,
    pub content_length: Option<u64>,
    pub audio_only: bool,
    pub signature_cipher: Option<CipherInfo>,
}

impl AudioFormat {
    pub fn needs_cipher(&self) -> bool {
        self.signature_cipher.is_some()
    }

    pub fn has_source_url(&self) -> bool {
        !self.url.is_empty() || self.signature_cipher.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct PlayerResponse {
    pub video_id: String,
    pub title: String,
    pub channel: String,
    pub duration_seconds: Option<f32>,
    pub description: String,
    pub formats: Vec<AudioFormat>,
    pub kind: ErrorKind,
    pub reason: String,
}

impl PlayerResponse {
    pub fn is_ok(&self) -> bool {
        self.kind == ErrorKind::Other && !self.formats.is_empty()
    }
}

/// Parse a `youtubei/v1/player` response. A response can be playable but contain
/// no direct URLs (SABR-only); that is reported as `ErrorKind::SabrOnly`.
pub fn parse_player_response(value: &Value, expected_id: &str) -> Result<PlayerResponse> {
    let details = value.get("videoDetails").cloned().unwrap_or(Value::Null);
    let video_id = str_at(&details, "videoId");
    if !video_id.is_empty() && !expected_id.is_empty() && video_id != expected_id {
        return Err(anyhow!(
            "player answered for {video_id} instead of {expected_id}"
        ));
    }

    let status = value
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)
        .unwrap_or("");
    let reason = value
        .pointer("/playabilityStatus/reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut kind = if status.is_empty() || status.eq_ignore_ascii_case("OK") {
        ErrorKind::Other
    } else {
        classify_playability(status, &reason)
    };

    let mut formats = Vec::new();
    for key in ["adaptiveFormats", "formats"] {
        if let Some(arr) = value
            .pointer(&format!("/streamingData/{key}"))
            .and_then(Value::as_array)
        {
            for f in arr {
                let mime = f
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let mut url = f
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let cipher_raw = f
                    .get("signatureCipher")
                    .or_else(|| f.get("cipher"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mut signature_cipher = None;
                if !cipher_raw.is_empty() {
                    let mut cipher_url = String::new();
                    let mut s = String::new();
                    let mut sp = String::new();
                    for (k, v) in url::form_urlencoded::parse(cipher_raw.as_bytes()) {
                        match k.as_ref() {
                            "url" => cipher_url = v.into_owned(),
                            "s" => s = v.into_owned(),
                            "sp" if !v.is_empty() => sp = v.into_owned(),
                            _ => {}
                        }
                    }
                    if !cipher_url.is_empty() && !s.is_empty() {
                        if url.is_empty() {
                            url = cipher_url.clone();
                        }
                        signature_cipher = Some(CipherInfo {
                            url: cipher_url,
                            s,
                            sp: if sp.is_empty() {
                                "signature".into()
                            } else {
                                sp
                            },
                        });
                    }
                }
                if url.is_empty() && signature_cipher.is_none() {
                    continue;
                }
                let audio_only = mime.to_ascii_lowercase().starts_with("audio/");
                let has_audio = audio_only || mime.to_ascii_lowercase().contains("audio");
                if !has_audio {
                    continue;
                }
                formats.push(AudioFormat {
                    url,
                    mime,
                    bitrate: f.get("bitrate").and_then(Value::as_u64).unwrap_or(0),
                    itag: f.get("itag").and_then(Value::as_u64).unwrap_or(0),
                    content_length: f
                        .get("contentLength")
                        .and_then(Value::as_str)
                        .and_then(|x| x.parse::<u64>().ok())
                        .or_else(|| f.get("contentLength").and_then(Value::as_u64)),
                    audio_only,
                    signature_cipher,
                });
            }
        }
    }

    if kind == ErrorKind::Other && formats.is_empty() && status.eq_ignore_ascii_case("OK") {
        // Playable, but YouTube only offered SABR / streaming manifests.
        kind = ErrorKind::SabrOnly;
    }

    Ok(PlayerResponse {
        video_id,
        title: str_at(&details, "title"),
        channel: str_at(&details, "author"),
        duration_seconds: details
            .get("lengthSeconds")
            .and_then(|x| {
                x.as_str()
                    .and_then(|s| s.parse::<f32>().ok())
                    .or_else(|| x.as_f64().map(|n| n as f32))
            })
            .filter(|x| *x > 0.0),
        description: str_at(&details, "shortDescription"),
        formats,
        kind,
        reason,
    })
}

pub fn choose_audio_format(formats: &[AudioFormat]) -> Option<&AudioFormat> {
    formats
        .iter()
        .filter(|f| f.audio_only && f.has_source_url())
        .max_by_key(|f| {
            let mime = f.mime.to_ascii_lowercase();
            // The native decoder supports AAC/M4A but not Opus, so prefer
            // M4A/AAC first, then direct URLs over ciphered ones, then the
            // highest bitrate.
            let container_rank =
                if mime.contains("mp4") || mime.contains("m4a") || mime.contains("aac") {
                    2u64
                } else if mime.contains("mp3") {
                    1u64
                } else {
                    0u64
                };
            (
                container_rank,
                (!f.needs_cipher()) as u64,
                f.bitrate,
                f.content_length.unwrap_or(0),
            )
        })
        .or_else(|| formats.iter().find(|f| f.has_source_url()))
}

fn str_at(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_ok_response_and_picks_best_audio() {
        let v = json!({
            "playabilityStatus": {"status": "OK"},
            "videoDetails": {
                "videoId": "dQw4w9WgXcQ",
                "title": "Example",
                "author": "Uploader",
                "lengthSeconds": "213",
                "shortDescription": "desc"
            },
            "streamingData": {
                "adaptiveFormats": [
                    {"itag": 140, "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "bitrate": 128000, "url": "https://example/140", "contentLength": "1000"},
                    {"itag": 251, "mimeType": "audio/webm; codecs=\"opus\"", "bitrate": 160000, "url": "https://example/251", "contentLength": "1200"},
                    {"itag": 137, "mimeType": "video/mp4; codecs=\"avc1\"", "bitrate": 4000000, "url": "https://example/137"}
                ]
            }
        });
        let p = parse_player_response(&v, "dQw4w9WgXcQ").unwrap();
        assert!(p.is_ok());
        assert_eq!(p.title, "Example");
        assert_eq!(p.channel, "Uploader");
        assert_eq!(p.duration_seconds, Some(213.0));
        let best = choose_audio_format(&p.formats).unwrap();
        assert_eq!(best.itag, 140);
    }

    #[test]
    fn detects_bot_wall_and_sabr_only() {
        let wall = json!({
            "playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you're not a bot"},
            "videoDetails": {"videoId": "dQw4w9WgXcQ"}
        });
        let p = parse_player_response(&wall, "dQw4w9WgXcQ").unwrap();
        assert_eq!(p.kind, ErrorKind::BotWall);
        assert!(!p.is_ok());

        let sabr = json!({
            "playabilityStatus": {"status": "OK"},
            "videoDetails": {"videoId": "dQw4w9WgXcQ"},
            "streamingData": {"adaptiveFormats": [{"itag": 140, "mimeType": "audio/mp4"}]}
        });
        let p = parse_player_response(&sabr, "dQw4w9WgXcQ").unwrap();
        assert_eq!(p.kind, ErrorKind::SabrOnly);
    }

    #[test]
    fn rejects_wrong_video() {
        let v =
            json!({"playabilityStatus": {"status": "OK"}, "videoDetails": {"videoId": "other"}});
        assert!(parse_player_response(&v, "dQw4w9WgXcQ").is_err());
    }
}
