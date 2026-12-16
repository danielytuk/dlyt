//! Automatically refreshed key components: the yt-dlp EJS challenge-solver
//! scripts, player-client profiles, and discovered front-end instance lists.
//! Every component has a built-in/cached fallback so network failures never
//! break a download and no external runtime is required.

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

pub const EMBEDDED_EJS_LIB: &str = include_str!("../../assets/ejs/yt.solver.lib.min.js");
pub const EMBEDDED_EJS_CORE: &str = include_str!("../../assets/ejs/yt.solver.core.min.js");

const EJS_RELEASE_BASE: &str = "https://github.com/yt-dlp/ejs/releases/latest/download";
const EJS_LIB_FILE: &str = "yt.solver.lib.min.js";
const EJS_CORE_FILE: &str = "yt.solver.core.min.js";
const EJS_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
const PLAYERS_TTL: Duration = Duration::from_secs(3 * 24 * 3600);
const FAILURE_TTL: Duration = Duration::from_secs(6 * 3600);
const REFRESH_TTL: Duration = Duration::from_secs(24 * 3600);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileConfig {
    pub name: String,
    #[serde(alias = "clientName")]
    pub client_name: String,
    #[serde(alias = "clientVersion")]
    pub client_version: String,
    #[serde(alias = "clientId")]
    pub client_id: u32,
    #[serde(alias = "userAgent")]
    pub user_agent: String,
    #[serde(default, alias = "deviceMake")]
    pub device_make: Option<String>,
    #[serde(default, alias = "deviceModel")]
    pub device_model: Option<String>,
    #[serde(default, alias = "osName")]
    pub os_name: Option<String>,
    #[serde(default, alias = "osVersion")]
    pub os_version: Option<String>,
    #[serde(default, alias = "requiresSts")]
    pub requires_sts: bool,
}

pub fn components_dir() -> PathBuf {
    crate::learning::data_dir().join("components")
}

fn ejs_dir() -> PathBuf {
    components_dir().join("ejs")
}

pub fn updates_enabled() -> bool {
    match std::env::var("DLYT_DISABLE_COMPONENT_UPDATES") {
        Ok(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => true,
    }
}

fn age(path: &Path) -> Option<Duration> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .elapsed()
        .ok()
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, data)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e.into())
        }
    }
}

fn valid_solver_script(text: &str, min_len: usize) -> bool {
    // The bundled lib and core are minified JS; the core defines `jsc` while
    // the lib is pure helper code. Length plus a JS marker is the cheap guard;
    // `solver::validate_solver_scripts` performs the real execution check.
    text.len() >= min_len && text.contains("function")
}

/// The active EJS solver scripts: cached auto-updated copies when valid,
/// otherwise the copies embedded in the binary.
pub fn solver_scripts() -> (String, String) {
    let dir = ejs_dir();
    let lib = std::fs::read_to_string(dir.join(EJS_LIB_FILE))
        .ok()
        .filter(|t| valid_solver_script(t, 10_000));
    let core = std::fs::read_to_string(dir.join(EJS_CORE_FILE))
        .ok()
        .filter(|t| valid_solver_script(t, 1_000));
    match (lib, core) {
        (Some(lib), Some(core)) => (lib, core),
        _ => (EMBEDDED_EJS_LIB.to_string(), EMBEDDED_EJS_CORE.to_string()),
    }
}

pub fn solver_scripts_source() -> &'static str {
    let dir = ejs_dir();
    let cached = std::fs::read_to_string(dir.join(EJS_LIB_FILE))
        .ok()
        .is_some_and(|t| valid_solver_script(&t, 10_000))
        && std::fs::read_to_string(dir.join(EJS_CORE_FILE))
            .ok()
            .is_some_and(|t| valid_solver_script(&t, 1_000));
    if cached {
        "auto-updated cache"
    } else {
        "embedded"
    }
}

fn component_client() -> Result<reqwest::Client> {
    static CLIENT: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();
    let built = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(concat!(
                "DLYT/",
                env!("CARGO_PKG_VERSION"),
                " component-updater"
            ))
            .timeout(Duration::from_secs(8))
            .connect_timeout(Duration::from_secs(4))
            .build()
            .map_err(|e| e.to_string())
    });
    match built {
        Ok(client) => Ok(client.clone()),
        Err(err) => Err(anyhow::anyhow!("build component HTTP client: {err}")),
    }
}

async fn fetch_text_limited(
    client: &reqwest::Client,
    url: &str,
    max_bytes: usize,
) -> Result<String> {
    let response = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("GET {url}"))?
        .error_for_status()
        .with_context(|| format!("GET {url}"))?;
    if let Some(len) = response.content_length()
        && len as usize > max_bytes
    {
        bail!("response from {url} is too large ({len} bytes)");
    }
    let bytes = response.bytes().await?;
    if bytes.len() > max_bytes {
        bail!("response from {url} is too large ({} bytes)", bytes.len());
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| anyhow!("response from {url} is not UTF-8 text"))
}

async fn refresh_ejs(client: &reqwest::Client, force: bool) -> Result<bool> {
    let dir = ejs_dir();
    let ok_stamp = dir.join("checked_ok");
    let fail_stamp = dir.join("checked_fail");
    if !force {
        if age(&ok_stamp).is_some_and(|a| a < EJS_TTL) {
            return Ok(false);
        }
        if age(&fail_stamp).is_some_and(|a| a < FAILURE_TTL) {
            return Ok(false);
        }
    }
    let result: Result<bool> = async {
        let (lib_url, core_url) = (
            format!("{EJS_RELEASE_BASE}/{EJS_LIB_FILE}"),
            format!("{EJS_RELEASE_BASE}/{EJS_CORE_FILE}"),
        );
        let (lib, core) = tokio::try_join!(
            fetch_text_limited(client, &lib_url, 2 * 1024 * 1024),
            fetch_text_limited(client, &core_url, 512 * 1024)
        )?;
        if !valid_solver_script(&lib, 10_000) || !valid_solver_script(&core, 1_000) {
            bail!("downloaded EJS solver scripts failed content validation");
        }
        let (check_lib, check_core) = (lib.clone(), core.clone());
        tokio::task::spawn_blocking(move || {
            super::solver::validate_solver_scripts(&check_lib, &check_core)
        })
        .await??;
        std::fs::create_dir_all(&dir)?;
        write_atomic(&dir.join(EJS_LIB_FILE), lib.as_bytes())?;
        write_atomic(&dir.join(EJS_CORE_FILE), core.as_bytes())?;
        let _ = std::fs::remove_file(&fail_stamp);
        let _ = std::fs::write(&ok_stamp, chrono::Utc::now().to_rfc3339());
        Ok(true)
    }
    .await;
    if result.is_err() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(&fail_stamp, chrono::Utc::now().to_rfc3339());
    }
    result
}

pub fn parse_profile_configs(text: &str) -> Result<Vec<ProfileConfig>> {
    let value: serde_json::Value = serde_json::from_str(text)?;
    let list = match value {
        serde_json::Value::Array(items) => items,
        serde_json::Value::Object(mut obj) => obj
            .remove("profiles")
            .and_then(|v| v.as_array().cloned())
            .ok_or_else(|| anyhow!("profiles JSON must be an array or {{profiles:[...]}}"))?,
        _ => bail!("profiles JSON must be an array"),
    };
    if list.is_empty() || list.len() > 20 {
        bail!("profiles JSON must contain 1..20 profiles");
    }
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let p: ProfileConfig = serde_json::from_value(item)?;
        let name = p.name.trim();
        if name.is_empty()
            || name.len() > 40
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            bail!("invalid profile name {:?}", p.name);
        }
        if p.client_name.trim().is_empty()
            || p.client_version.trim().is_empty()
            || p.user_agent.trim().len() < 16
            || p.client_id == 0
        {
            bail!("profile {name} is missing required fields");
        }
        out.push(p);
    }
    Ok(out)
}

fn profiles_cache_path() -> PathBuf {
    components_dir().join("players.json")
}

fn profiles_ok_stamp() -> PathBuf {
    components_dir().join("players.checked_ok")
}

fn profiles_fail_stamp() -> PathBuf {
    components_dir().join("players.checked_fail")
}

/// A validated auto-updated player-profile override, when one has been cached.
pub fn profile_override() -> Option<Vec<ProfileConfig>> {
    let text = std::fs::read_to_string(profiles_cache_path()).ok()?;
    parse_profile_configs(&text).ok()
}

pub fn profile_source_label() -> &'static str {
    if profile_override().is_some() {
        "auto-updated cache"
    } else {
        "embedded"
    }
}

fn profiles_url() -> String {
    if let Ok(v) = std::env::var("DLYT_PLAYERS_URL") {
        let v = v.trim();
        if !v.is_empty() {
            return v.to_string();
        }
    }
    "https://github.com/danielytuk/dlyt/releases/latest/download/players.json".to_string()
}

async fn refresh_profiles(client: &reqwest::Client, force: bool) -> Result<bool> {
    let ok_stamp = profiles_ok_stamp();
    let fail_stamp = profiles_fail_stamp();
    if !force {
        if age(&ok_stamp).is_some_and(|a| a < PLAYERS_TTL) {
            return Ok(false);
        }
        if age(&fail_stamp).is_some_and(|a| a < FAILURE_TTL) {
            return Ok(false);
        }
    }
    let url = profiles_url();
    let result: Result<bool> = async {
        let text = fetch_text_limited(client, &url, 256 * 1024).await?;
        let profiles = parse_profile_configs(&text)?;
        let normalized = serde_json::to_vec_pretty(&profiles)?;
        write_atomic(&profiles_cache_path(), &normalized)?;
        let _ = std::fs::remove_file(&fail_stamp);
        let _ = std::fs::write(&ok_stamp, chrono::Utc::now().to_rfc3339());
        Ok(true)
    }
    .await;
    if result.is_err() {
        let _ = std::fs::create_dir_all(components_dir());
        let _ = std::fs::write(&fail_stamp, chrono::Utc::now().to_rfc3339());
    }
    result
}

fn instance_cache_path(kind: &str) -> PathBuf {
    components_dir()
        .join("instances")
        .join(format!("{kind}.json"))
}

pub fn load_instance_cache(kind: &str, max_age: Duration) -> Option<Vec<String>> {
    let path = instance_cache_path(kind);
    let age = age(&path)?;
    if age > max_age {
        return None;
    }
    let text = std::fs::read_to_string(&path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let list: Vec<String> = value
        .get("instances")?
        .as_array()?
        .iter()
        .filter_map(|x| x.as_str())
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| s.starts_with("https://"))
        .collect();
    (!list.is_empty()).then_some(list)
}

pub fn store_instance_cache(kind: &str, instances: &[String]) {
    let value = serde_json::json!({
        "updated_at": chrono::Utc::now().to_rfc3339(),
        "instances": instances,
    });
    if let Ok(bytes) = serde_json::to_vec_pretty(&value) {
        let _ = write_atomic(&instance_cache_path(kind), &bytes);
    }
}

pub fn clear_instance_caches() {
    let dir = components_dir().join("instances");
    for kind in ["invidious", "piped"] {
        let _ = std::fs::remove_file(dir.join(format!("{kind}.json")));
    }
}

static REFRESHED_THIS_PROCESS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Refresh key components when the on-disk check stamp is stale. Best-effort,
/// bounded, and never makes a download fail. Call once per process/run.
pub async fn refresh_if_stale() {
    if !updates_enabled() {
        return;
    }
    let stamp = components_dir().join("last_refresh");
    if age(&stamp).is_some_and(|a| a < REFRESH_TTL) {
        return;
    }
    if REFRESHED_THIS_PROCESS.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    if let Ok(client) = component_client() {
        let _ = tokio::time::timeout(Duration::from_secs(8), async {
            let _ = tokio::join!(
                refresh_ejs(&client, false),
                refresh_profiles(&client, false)
            );
        })
        .await;
    }
    let _ = std::fs::create_dir_all(components_dir());
    let _ = std::fs::write(&stamp, chrono::Utc::now().to_rfc3339());
}

/// Force-refresh all refreshable components (used by `dlyt update`).
pub async fn force_refresh() -> String {
    if !updates_enabled() {
        return "component updates disabled by DLYT_DISABLE_COMPONENT_UPDATES".into();
    }
    let client = match component_client() {
        Ok(c) => c,
        Err(e) => return format!("component update client failed: {e}"),
    };
    let (ejs, profiles) = tokio::join!(refresh_ejs(&client, true), refresh_profiles(&client, true));
    clear_instance_caches();
    let _ = std::fs::create_dir_all(components_dir());
    let _ = std::fs::write(
        components_dir().join("last_refresh"),
        chrono::Utc::now().to_rfc3339(),
    );
    let mut lines = Vec::new();
    match ejs {
        Ok(_) => lines.push(format!(
            "EJS solver scripts: updated (source: {})",
            solver_scripts_source()
        )),
        Err(e) => lines.push(format!("EJS solver scripts: kept existing ({e})")),
    }
    match profiles {
        Ok(_) => lines.push(format!(
            "player profiles: updated (source: {})",
            profile_source_label()
        )),
        Err(e) => lines.push(format!("player profiles: kept existing ({e})")),
    }
    lines.push("instance caches: cleared (will rediscover on next use)".into());
    lines.join("\n")
}

pub fn status() -> String {
    let dir = components_dir();
    let ejs_age = age(&ejs_dir().join("checked_ok"))
        .map(|a| format!("{}h ago", a.as_secs() / 3600))
        .unwrap_or_else(|| "never".into());
    let players_age = age(&profiles_ok_stamp())
        .map(|a| format!("{}h ago", a.as_secs() / 3600))
        .unwrap_or_else(|| "never".into());
    format!(
        "components_dir={} updates_enabled={} ejs={} (checked {}) players={} (checked {})",
        dir.display(),
        updates_enabled(),
        solver_scripts_source(),
        ejs_age,
        profile_source_label(),
        players_age
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_solver_scripts_are_present_and_valid() {
        assert!(valid_solver_script(EMBEDDED_EJS_LIB, 10_000));
        assert!(valid_solver_script(EMBEDDED_EJS_CORE, 1_000));
    }

    #[test]
    fn parses_and_validates_profile_configs() {
        let good = r#"[
            {"name":"VISIONOS","client_name":"VISIONOS","client_version":"1.02","client_id":101,"user_agent":"Mozilla/5.0 Test Agent/1.0","device_make":"Apple","requires_sts":false}
        ]"#;
        let profiles = parse_profile_configs(good).unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].client_id, 101);
        assert!(parse_profile_configs("[]").is_err());
        assert!(parse_profile_configs(r#"{"profiles":[]}"#).is_err());
        let bad_name = r#"[{"name":"bad name!","client_name":"X","client_version":"1","client_id":1,"user_agent":"Mozilla/5.0 Test Agent/1.0"}]"#;
        assert!(parse_profile_configs(bad_name).is_err());
        let missing_ua = r#"[{"name":"X","client_name":"X","client_version":"1","client_id":1,"user_agent":"short"}]"#;
        assert!(parse_profile_configs(missing_ua).is_err());
    }
}
