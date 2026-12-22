use serde::{Deserialize, Serialize};

/// A normalized reason an acquisition attempt failed. Keeping this separate from
/// free-form error strings lets the fallback orchestrator decide whether to
/// retry, rotate a client, back off, or move on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    BotWall,
    RateLimited,
    LoginRequired,
    AgeRestricted,
    Unavailable,
    SabrOnly,
    ExpiredUrl,
    Truncated,
    Network,
    Timeout,
    Cancelled,
    InvalidAudio,
    Other,
}

impl ErrorKind {
    pub fn remedy(self) -> &'static str {
        match self {
            Self::BotWall => "retry with a fresh visitor identity or another network/proxy",
            Self::RateLimited => "wait and retry with a lower request rate",
            Self::LoginRequired => "supply cookies for an account that can view this video",
            Self::AgeRestricted => "supply cookies for an age-verified account",
            Self::Unavailable => "the video is private, removed, or otherwise unavailable",
            Self::SabrOnly => "enable the optional yt-dlp engine or a TubeHaus/Invidious endpoint",
            Self::ExpiredUrl => "refresh the stream URL and retry",
            Self::Truncated => "retry with another player client or source",
            Self::Network => "check the connection and retry",
            Self::Timeout => "retry or increase the download budget",
            Self::Cancelled => "cancelled by the user",
            Self::InvalidAudio => "the source returned data that is not decodable audio",
            Self::Other => "see the attempt details",
        }
    }

    pub fn retryable(self) -> bool {
        matches!(
            self,
            Self::BotWall
                | Self::RateLimited
                | Self::ExpiredUrl
                | Self::Truncated
                | Self::Network
                | Self::Timeout
        )
    }
}

/// Classify a human-readable error or YouTube playability reason.
pub fn classify_message(message: &str) -> ErrorKind {
    let s = message.to_ascii_lowercase();
    if s.contains("cancel") {
        return ErrorKind::Cancelled;
    }
    if s.contains("confirm you") && s.contains("bot")
        || s.contains("not a bot")
        || s.contains("login_required")
        || s.contains("sign in to confirm")
        || s.contains("bot wall")
    {
        return ErrorKind::BotWall;
    }
    if s.contains("age") && (s.contains("restrict") || s.contains("confirm your age")) {
        return ErrorKind::AgeRestricted;
    }
    if s.contains("private")
        || s.contains("removed")
        || s.contains("terminated")
        || s.contains("does not exist")
        || s.contains("no longer available")
        || s.contains("video unavailable")
        || s.contains("members-only")
    {
        return ErrorKind::Unavailable;
    }
    if s.contains("429") || s.contains("too many requests") || s.contains("rate limit") {
        return ErrorKind::RateLimited;
    }
    if s.contains("401")
        || s.contains("unauthorized")
        || s.contains("api_key_required")
        || s.contains("invalid_api_key")
        || s.contains("revoked_api_key")
    {
        return ErrorKind::LoginRequired;
    }
    if s.contains("sabr") || s.contains("server-side ad") {
        return ErrorKind::SabrOnly;
    }
    if s.contains("403") || s.contains("forbidden") || s.contains("expired") {
        return ErrorKind::ExpiredUrl;
    }
    if s.contains("truncat") || s.contains("unexpected eof") || s.contains("short read") {
        return ErrorKind::Truncated;
    }
    if s.contains("timed out") || s.contains("timeout") {
        return ErrorKind::Timeout;
    }
    if s.contains("decode") || s.contains("invalid audio") || s.contains("unsupported codec") {
        return ErrorKind::InvalidAudio;
    }
    if s.contains("sign in") || s.contains("login") || s.contains("members") {
        return ErrorKind::LoginRequired;
    }
    if s.contains("dns") || s.contains("connect") || s.contains("network") || s.contains("http") {
        return ErrorKind::Network;
    }
    ErrorKind::Other
}

/// Classify a YouTube `playabilityStatus` pair.
pub fn classify_playability(status: &str, reason: &str) -> ErrorKind {
    let status = status.to_ascii_uppercase();
    let reason_l = reason.to_ascii_lowercase();
    if reason_l.contains("confirm you") && reason_l.contains("bot")
        || reason_l.contains("not a bot")
    {
        return ErrorKind::BotWall;
    }
    if reason_l.contains("age") && (reason_l.contains("restrict") || reason_l.contains("confirm")) {
        return ErrorKind::AgeRestricted;
    }
    if status == "LOGIN_REQUIRED" {
        if reason_l.contains("private") || reason_l.contains("members") {
            return ErrorKind::LoginRequired;
        }
        return ErrorKind::BotWall;
    }
    if status == "ERROR" || status == "UNPLAYABLE" {
        return ErrorKind::Unavailable;
    }
    if status == "AGE_CHECK_REQUIRED" || status == "AGE_VERIFICATION_REQUIRED" {
        return ErrorKind::AgeRestricted;
    }
    ErrorKind::Other
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_common_failures() {
        assert_eq!(
            classify_message("Sign in to confirm you're not a bot"),
            ErrorKind::BotWall
        );
        assert_eq!(
            classify_message("HTTP 429 Too Many Requests"),
            ErrorKind::RateLimited
        );
        assert_eq!(classify_message("Private video"), ErrorKind::Unavailable);
        assert_eq!(
            classify_message("HTTP 401 Unauthorized api_key_required"),
            ErrorKind::LoginRequired
        );
        assert_eq!(classify_message("age-restricted"), ErrorKind::AgeRestricted);
        assert_eq!(classify_message("SABR-only formats"), ErrorKind::SabrOnly);
        assert_eq!(classify_message("download cancelled"), ErrorKind::Cancelled);
    }

    #[test]
    fn classifies_playability() {
        assert_eq!(
            classify_playability("LOGIN_REQUIRED", "Sign in to confirm you're not a bot"),
            ErrorKind::BotWall
        );
        assert_eq!(
            classify_playability("LOGIN_REQUIRED", "This video is private"),
            ErrorKind::LoginRequired
        );
        assert_eq!(
            classify_playability("ERROR", "Video unavailable"),
            ErrorKind::Unavailable
        );
        assert_eq!(classify_playability("OK", ""), ErrorKind::Other);
    }
}
