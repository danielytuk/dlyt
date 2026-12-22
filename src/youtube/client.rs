use super::diagnose::{ErrorKind, classify_message};
use super::download;
use super::formats::{AudioFormat, PlayerResponse, choose_audio_format, parse_player_response};
use super::session;
use super::solver;
use crate::youtube::{DownloadOptions, DownloadedAudio, canonical_video_url};
use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

const VISIONOS_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
const IOS_PRODUCER_UA: &str =
    "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)";

#[derive(Debug, Clone)]
pub struct PlayerProfile {
    pub name: String,
    pub client_id: u32,
    pub user_agent: String,
    pub context: Value,
    pub requires_sts: bool,
}

/// The player clients used by default when no auto-updated profile override is
/// available: they often return plain stream URLs without a PO token.
pub fn default_profiles() -> Vec<PlayerProfile> {
    vec![
        PlayerProfile {
            name: "VISIONOS".into(),
            client_id: 101,
            user_agent: VISIONOS_UA.into(),
            context: json!({
                "clientName": "VISIONOS",
                "clientVersion": "1.02",
                "deviceMake": "Apple",
                "deviceModel": "RealityDevice17,1",
                "osName": "visionOS",
                "osVersion": "26.5.23O471"
            }),
            requires_sts: false,
        },
        PlayerProfile {
            name: "IOS_PRODUCER".into(),
            client_id: 92,
            user_agent: IOS_PRODUCER_UA.into(),
            context: json!({
                "clientName": "IOS_PRODUCER",
                "clientVersion": "0.147.945",
                "deviceMake": "Apple",
                "deviceModel": "iPhone16,2",
                "osName": "iPhone",
                "osVersion": "18.3.2.22D82"
            }),
            requires_sts: false,
        },
    ]
}

/// Active profiles: the validated auto-updated cache when present, otherwise
/// the embedded defaults.
pub fn active_profiles() -> Vec<PlayerProfile> {
    let Some(configs) = super::components::profile_override() else {
        return default_profiles();
    };
    let converted: Vec<PlayerProfile> = configs
        .into_iter()
        .map(|cfg| {
            let mut context = serde_json::Map::new();
            context.insert("clientName".into(), Value::String(cfg.client_name));
            context.insert("clientVersion".into(), Value::String(cfg.client_version));
            if let Some(v) = cfg.device_make {
                context.insert("deviceMake".into(), Value::String(v));
            }
            if let Some(v) = cfg.device_model {
                context.insert("deviceModel".into(), Value::String(v));
            }
            if let Some(v) = cfg.os_name {
                context.insert("osName".into(), Value::String(v));
            }
            if let Some(v) = cfg.os_version {
                context.insert("osVersion".into(), Value::String(v));
            }
            PlayerProfile {
                name: cfg.name,
                client_id: cfg.client_id,
                user_agent: cfg.user_agent,
                context: Value::Object(context),
                requires_sts: cfg.requires_sts,
            }
        })
        .collect();
    if converted.is_empty() {
        default_profiles()
    } else {
        converted
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedNative {
    pub title: String,
    pub channel: String,
    pub duration_seconds: Option<f32>,
    pub description: String,
    pub format: AudioFormat,
    pub profile_name: String,
    pub user_agent: String,
}

pub struct NativeClient {
    pub client: reqwest::Client,
    pub profiles: Vec<PlayerProfile>,
    pub cookie_header: Option<String>,
}

impl NativeClient {
    pub fn new(proxy: Option<&str>, cookie_header: Option<String>) -> Result<Self> {
        let mut builder = reqwest::Client::builder()
            .user_agent(VISIONOS_UA)
            .timeout(Duration::from_secs(25))
            .connect_timeout(Duration::from_secs(10))
            .gzip(true);
        if let Some(proxy) = proxy.map(str::trim).filter(|p| !p.is_empty()) {
            builder = builder.proxy(
                reqwest::Proxy::all(proxy).with_context(|| format!("invalid proxy {proxy}"))?,
            );
        }
        Ok(Self {
            client: builder.build()?,
            profiles: active_profiles(),
            cookie_header,
        })
    }

    pub async fn fetch_player(
        &self,
        video_id: &str,
        profile: &PlayerProfile,
        sts: Option<u32>,
    ) -> Result<PlayerResponse> {
        let visitor = session::visitor(&self.client).await;
        let mut context = profile.context.clone();
        if let Some(obj) = context.as_object_mut() {
            obj.insert("hl".into(), Value::String("en".into()));
            obj.insert("gl".into(), Value::String("US".into()));
            obj.insert("utcOffsetMinutes".into(), Value::Number(0.into()));
        }
        let mut body = json!({
            "context": {"client": context},
            "videoId": video_id,
            "contentCheckOk": true,
            "racyCheckOk": true
        });
        if let Some(sts) = sts {
            body["playbackContext"] = json!({
                "contentPlaybackContext": {
                    "signatureTimestamp": sts,
                    "html5Preference": "HTML5_PREF_WANTS"
                }
            });
        }
        let mut req = self
            .client
            .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
            .header("Content-Type", "application/json")
            .header("User-Agent", &profile.user_agent)
            .header("X-YouTube-Client-Name", profile.client_id.to_string())
            .header(
                "X-YouTube-Client-Version",
                profile
                    .context
                    .get("clientVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            )
            .header("Origin", "https://www.youtube.com")
            .header("Referer", "https://www.youtube.com/")
            .header("Accept-Language", "en-US,en;q=0.9")
            .json(&body);
        if let Some(v) = visitor {
            req = req.header("X-Goog-Visitor-Id", v);
        }
        if let Some(cookie) = &self.cookie_header {
            req = req.header("Cookie", cookie);
        }
        let response = req.send().await.context("youtubei player request")?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if status.as_u16() == 429 {
            session::note_bot_wall().await;
            return Err(anyhow!("HTTP 429 Too Many Requests"));
        }
        if !status.is_success() {
            return Err(anyhow!(
                "youtubei player HTTP {status}: {}",
                text.chars().take(200).collect::<String>()
            ));
        }
        let value: Value = serde_json::from_str(&text).context("parse youtubei player response")?;
        let parsed = parse_player_response(&value, video_id)?;
        match parsed.kind {
            ErrorKind::BotWall => session::note_bot_wall().await,
            ErrorKind::Other if parsed.is_ok() => session::note_success().await,
            _ => {}
        }
        Ok(parsed)
    }

    /// Apply the in-process solver to the chosen format when it carries an `n`
    /// challenge or a `signatureCipher`.
    async fn finalize_format(&self, mut format: AudioFormat) -> Result<AudioFormat> {
        let sig_challenge = format.signature_cipher.as_ref().map(|c| c.s.clone());
        let raw_url = format
            .signature_cipher
            .as_ref()
            .map(|c| c.url.clone())
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| format.url.clone());
        let n_challenge = solver::query_param(&raw_url, "n");
        if sig_challenge.is_none() && n_challenge.is_none() {
            return Ok(format);
        }
        let player = solver::global()
            .player(&self.client)
            .await
            .context("prepare YouTube challenge solver")?;
        let (n_solved, sig_solved) = solver::global()
            .solve(&player, n_challenge.as_deref(), sig_challenge.as_deref())
            .await
            .context("solve YouTube stream challenge")?;
        let sp = format.signature_cipher.as_ref().map(|c| c.sp.clone());
        let url = solver::finalize_stream_url(
            &raw_url,
            sp.as_deref(),
            sig_solved.as_deref(),
            n_solved.as_deref(),
        )?;
        format.url = url;
        Ok(format)
    }

    /// Resolve a playable audio format, trying each player profile and one
    /// visitor reroll when every profile is walled. `skip_profile` lets a retry
    /// start with an alternate profile after the previous one failed.
    pub async fn resolve_from(
        &self,
        video_id: &str,
        skip_profile: Option<&str>,
    ) -> Result<ResolvedNative> {
        let mut profiles: Vec<&PlayerProfile> = self.profiles.iter().collect();
        if let Some(skip) = skip_profile
            && let Some(pos) = profiles.iter().position(|p| p.name == skip)
        {
            let len = profiles.len();
            profiles.rotate_left((pos + 1) % len);
        }
        let mut errors: Vec<String> = Vec::new();
        let mut saw_sabr = false;
        let mut saw_bot_wall = false;
        for pass in 0..2 {
            for profile in &profiles {
                let sts = if profile.requires_sts {
                    match solver::global().player(&self.client).await {
                        Ok(player) => Some(player.sts),
                        Err(err) => {
                            errors.push(format!("{}: solver sts unavailable: {err}", profile.name));
                            continue;
                        }
                    }
                } else {
                    None
                };
                match self.fetch_player(video_id, profile, sts).await {
                    Ok(resp) if resp.is_ok() => {
                        let format = choose_audio_format(&resp.formats)
                            .cloned()
                            .ok_or_else(|| anyhow!("no audio format in player response"))?;
                        let format = self.finalize_format(format).await?;
                        return Ok(ResolvedNative {
                            title: resp.title,
                            channel: resp.channel,
                            duration_seconds: resp.duration_seconds,
                            description: resp.description,
                            format,
                            profile_name: profile.name.clone(),
                            user_agent: profile.user_agent.clone(),
                        });
                    }
                    Ok(resp) => {
                        if resp.kind == ErrorKind::SabrOnly {
                            saw_sabr = true;
                        }
                        if resp.kind == ErrorKind::BotWall {
                            saw_bot_wall = true;
                        }
                        errors.push(format!(
                            "{}: {:?}{}",
                            profile.name,
                            resp.kind,
                            if resp.reason.is_empty() {
                                String::new()
                            } else {
                                format!(" ({})", resp.reason)
                            }
                        ));
                        if resp.kind == ErrorKind::Unavailable {
                            break;
                        }
                    }
                    Err(err) => {
                        let kind = classify_message(&err.to_string());
                        if kind == ErrorKind::BotWall {
                            saw_bot_wall = true;
                        }
                        errors.push(format!("{}: {err}", profile.name));
                    }
                }
            }
            if pass == 0 && saw_bot_wall && session::reroll(&self.client).await {
                continue;
            }
            break;
        }
        if saw_sabr
            && errors
                .iter()
                .all(|e| e.contains("SabrOnly") || e.contains("BotWall"))
        {
            return Err(anyhow!(
                "SABR-only player response (no direct audio URL); {}",
                errors.join("; ")
            ));
        }
        Err(anyhow!("native YouTube failed: {}", errors.join("; ")))
    }

    pub async fn resolve(&self, video_id: &str) -> Result<ResolvedNative> {
        self.resolve_from(video_id, None).await
    }

    /// Resolve and download audio, refreshing the URL/visitor and rotating the
    /// player profile when the stream is expired, forbidden or truncated.
    pub async fn download_audio(
        &self,
        video_id: &str,
        work_dir: &Path,
        options: &DownloadOptions,
    ) -> Result<DownloadedAudio> {
        let mut last_err: Option<anyhow::Error> = None;
        let mut resolved = self.resolve(video_id).await?;
        let max_attempts = 3;
        for attempt in 0..max_attempts {
            if options.is_cancelled() {
                anyhow::bail!("download cancelled");
            }
            let ext = super::extension_from_mime(&resolved.format.mime, "");
            let output = work_dir.join(format!("native-{}.{}", uuid::Uuid::new_v4(), ext));
            let headers = vec![
                ("User-Agent".to_string(), resolved.user_agent.clone()),
                (
                    "Referer".to_string(),
                    "https://www.youtube.com/".to_string(),
                ),
            ];
            let result = async {
                download::download_stream_with_expected(
                    &self.client,
                    &resolved.format.url,
                    &output,
                    &headers,
                    options.cancellation.clone(),
                    options.progress.clone(),
                    resolved.format.content_length,
                )
                .await?;
                let duration = download::validate_audio(&output, resolved.duration_seconds).await?;
                Ok::<f32, anyhow::Error>(duration)
            }
            .await;
            match result {
                Ok(actual_duration) => {
                    return Ok(DownloadedAudio {
                        path: output,
                        title: resolved.title.clone(),
                        channel: resolved.channel.clone(),
                        source_url: canonical_video_url(video_id),
                        source_id: video_id.to_string(),
                        duration_seconds: resolved.duration_seconds.or(Some(actual_duration)),
                        description: resolved.description.clone(),
                        source: format!("native-youtubei:{}", resolved.profile_name),
                        substituted: false,
                        attempts: Vec::new(),
                    });
                }
                Err(err) => {
                    if options.is_cancelled() {
                        return Err(anyhow!("download cancelled"));
                    }
                    let kind = classify_message(&err.to_string());
                    let _ = std::fs::remove_file(&output);
                    last_err = Some(err);
                    if attempt + 1 >= max_attempts {
                        break;
                    }
                    if matches!(
                        kind,
                        ErrorKind::ExpiredUrl | ErrorKind::Truncated | ErrorKind::InvalidAudio
                    ) {
                        options.report("native stream failed; refreshing identity and URL");
                        session::refresh_visitor(&self.client).await;
                    } else {
                        options.report("native stream failed; refreshing URL and retrying");
                    }
                    let skip = resolved.profile_name.clone();
                    resolved = self.resolve_from(video_id, Some(&skip)).await?;
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("native download failed")))
    }
}
