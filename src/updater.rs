#[cfg(feature = "updater")]
use anyhow::Context;
use anyhow::{Result, anyhow};
#[cfg(feature = "updater")]
use serde::Deserialize;
#[cfg(feature = "updater")]
use std::path::Path;

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub asset_name: String,
    pub download_url: Option<String>,
    pub checksums_url: Option<String>,
    pub release_url: String,
    pub offline: bool,
    pub skipped_reason: Option<String>,
    pub release_notes: String,
}

#[cfg(feature = "updater")]
#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: Option<String>,
    body: Option<String>,
    draft: Option<bool>,
    prerelease: Option<bool>,
    assets: Vec<GitHubAsset>,
}
#[cfg(feature = "updater")]
#[derive(Debug, Deserialize, Clone)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

pub fn platform_asset_name() -> &'static str {
    #[cfg(all(target_arch = "x86_64", target_os = "windows"))]
    {
        "dlyt-x86_64-pc-windows-msvc.exe"
    }
    #[cfg(all(target_arch = "aarch64", target_os = "windows"))]
    {
        "dlyt-aarch64-pc-windows-msvc.exe"
    }
    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    {
        "dlyt-x86_64-unknown-linux-gnu"
    }
    #[cfg(all(target_arch = "aarch64", target_os = "linux"))]
    {
        "dlyt-aarch64-unknown-linux-gnu"
    }
    #[cfg(not(any(
        all(target_arch = "x86_64", target_os = "windows"),
        all(target_arch = "aarch64", target_os = "windows"),
        all(target_arch = "x86_64", target_os = "linux"),
        all(target_arch = "aarch64", target_os = "linux")
    )))]
    {
        "dlyt-unsupported-platform"
    }
}

pub async fn check_for_update(
    repo_owner: Option<&str>,
    repo_name: Option<&str>,
) -> Result<UpdateInfo> {
    check_for_update_impl(repo_owner, repo_name).await
}

#[cfg(feature = "updater")]
async fn check_for_update_impl(
    repo_owner: Option<&str>,
    repo_name: Option<&str>,
) -> Result<UpdateInfo> {
    let owner = repo_owner
        .map(str::to_string)
        .or_else(|| std::env::var("DLYT_REPO_OWNER").ok())
        .unwrap_or_else(|| "danielytuk".into());
    let repo = repo_name
        .map(str::to_string)
        .or_else(|| std::env::var("DLYT_REPO_NAME").ok())
        .unwrap_or_else(|| "dlyt".into());
    let current_version = env!("CARGO_PKG_VERSION").to_string();
    let asset_name = platform_asset_name().to_string();
    if std::env::var("DLYT_DISABLE_UPDATER").is_ok() {
        return Ok(UpdateInfo {
            current_version,
            latest_version: String::new(),
            update_available: false,
            asset_name,
            download_url: None,
            checksums_url: None,
            release_url: format!("https://github.com/{owner}/{repo}/releases"),
            offline: false,
            skipped_reason: Some("disabled by DLYT_DISABLE_UPDATER".into()),
            release_notes: String::new(),
        });
    }
    if let Some(reason) = read_only_or_package_manager_reason() {
        return Ok(UpdateInfo {
            current_version,
            latest_version: String::new(),
            update_available: false,
            asset_name,
            download_url: None,
            checksums_url: None,
            release_url: format!("https://github.com/{owner}/{repo}/releases"),
            offline: false,
            skipped_reason: Some(reason),
            release_notes: String::new(),
        });
    }

    let client = reqwest::Client::builder()
        .user_agent("DLYT updater")
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let api_url = format!("https://api.github.com/repos/{owner}/{repo}/releases");
    let response = match client
        .get(&api_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
    {
        Ok(r) => r,
        Err(err) => {
            return Ok(UpdateInfo {
                current_version,
                latest_version: String::new(),
                update_available: false,
                asset_name,
                download_url: None,
                checksums_url: None,
                release_url: format!("https://github.com/{owner}/{repo}/releases"),
                offline: true,
                skipped_reason: Some(format!("offline/nonfatal update check failed: {err}")),
                release_notes: String::new(),
            });
        }
    };
    let mut releases = match response.json::<Vec<GitHubRelease>>().await {
        Ok(r) => r,
        Err(err) => {
            return Ok(UpdateInfo {
                current_version,
                latest_version: String::new(),
                update_available: false,
                asset_name,
                download_url: None,
                checksums_url: None,
                release_url: format!("https://github.com/{owner}/{repo}/releases"),
                offline: true,
                skipped_reason: Some(format!("could not parse releases; nonfatal: {err}")),
                release_notes: String::new(),
            });
        }
    };
    releases.retain(|r| !r.draft.unwrap_or(false) && !r.prerelease.unwrap_or(false));
    releases.sort_by_key(|a| std::cmp::Reverse(release_version(a)));
    let Some(release) = releases.into_iter().next() else {
        return Ok(UpdateInfo {
            current_version,
            latest_version: String::new(),
            update_available: false,
            asset_name,
            download_url: None,
            checksums_url: None,
            release_url: format!("https://github.com/{owner}/{repo}/releases"),
            offline: false,
            skipped_reason: Some("no stable vX.Y.Z releases".into()),
            release_notes: String::new(),
        });
    };
    let latest_version = release_version(&release).to_string();
    let update_available =
        latest_version != current_version && release_version(&release) > current_version_version();
    let download_url = release
        .assets
        .iter()
        .find(|a| a.name == asset_name)
        .map(|a| a.browser_download_url.clone());
    let checksums_url = release
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS")
        .map(|a| a.browser_download_url.clone());
    let release_url = release.html_url.clone().unwrap_or_else(|| {
        format!(
            "https://github.com/{owner}/{repo}/releases/tag/{}",
            release.tag_name
        )
    });
    Ok(UpdateInfo {
        current_version,
        latest_version,
        update_available,
        asset_name,
        download_url,
        checksums_url,
        release_url,
        offline: false,
        skipped_reason: if update_available {
            None
        } else {
            Some("already up to date".into())
        },
        release_notes: release.body.clone().unwrap_or_default(),
    })
}

#[cfg(not(feature = "updater"))]
async fn check_for_update_impl(
    _repo_owner: Option<&str>,
    _repo_name: Option<&str>,
) -> Result<UpdateInfo> {
    Ok(UpdateInfo {
        current_version: env!("CARGO_PKG_VERSION").into(),
        latest_version: String::new(),
        update_available: false,
        asset_name: platform_asset_name().into(),
        download_url: None,
        checksums_url: None,
        release_url: "https://github.com/danielytuk/dlyt/releases".into(),
        offline: false,
        skipped_reason: Some("updater not compiled".into()),
        release_notes: String::new(),
    })
}

#[cfg(feature = "updater")]
fn current_version_version() -> semver::Version {
    semver::Version::parse(env!("CARGO_PKG_VERSION"))
        .unwrap_or_else(|_| semver::Version::new(0, 0, 0))
}

#[cfg(feature = "updater")]
fn release_version(r: &GitHubRelease) -> semver::Version {
    semver::Version::parse(r.tag_name.trim_start_matches('v'))
        .unwrap_or_else(|_| semver::Version::new(0, 0, 0))
}

#[cfg(feature = "updater")]
pub async fn install_update(info: UpdateInfo) -> Result<()> {
    let download_url = info
        .download_url
        .clone()
        .ok_or_else(|| anyhow!("release has no raw binary asset named {}", info.asset_name))?;
    let checksums_url = info
        .checksums_url
        .clone()
        .ok_or_else(|| anyhow!("release has no SHA256SUMS; refusing unchecked update"))?;
    if !info.update_available {
        return Ok(());
    }
    if let Some(reason) = read_only_or_package_manager_reason() {
        return Err(anyhow!("update not permitted: {reason}"));
    }
    let client = reqwest::Client::builder()
        .user_agent("DLYT updater")
        .timeout(std::time::Duration::from_secs(300))
        .build()?;
    let binary = client
        .get(download_url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?
        .to_vec();
    let checksums_text = client
        .get(checksums_url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let expected = checksum_for_asset(&checksums_text, &info.asset_name).ok_or_else(|| {
        anyhow!(
            "SHA256SUMS has missing or duplicate checksum for {}",
            info.asset_name
        )
    })?;
    let actual = sha256_hex(&binary);
    if !actual.eq_ignore_ascii_case(&expected) {
        anyhow::bail!(
            "SHA-256 verification failed; current version left intact. expected={expected} actual={actual}"
        );
    }

    let current_exe = std::env::current_exe().context("current executable")?;
    let backup = current_exe.with_extension(format!("bak-{}", std::process::id()));
    let tmp_dir = std::env::temp_dir().join(format!("dlyt-update-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir)?;
    let new_path = tmp_dir.join(if cfg!(windows) {
        "dlyt-new.exe"
    } else {
        "dlyt-new"
    });
    std::fs::write(&new_path, binary)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&new_path)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&new_path, perms)?;
    }
    let _ = backup; // self-replace uses atomic replacement; checksum is verified before touching current exe.
    match self_replace::self_replace(&new_path) {
        Ok(()) => {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            restart_process(&current_exe)?;
            Ok(())
        }
        Err(err) => {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            Err(anyhow!(
                "atomic replacement failed; current version left intact: {err}"
            ))
        }
    }
}

#[cfg(not(feature = "updater"))]
pub async fn install_update(_info: UpdateInfo) -> Result<()> {
    Err(anyhow!("updater not compiled"))
}

pub fn checksum_for_asset(sums: &str, asset: &str) -> Option<String> {
    let mut found = Vec::new();
    for line in sums.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        let name = name.trim_start_matches('*').trim_start_matches("./");
        if name == asset {
            if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            found.push(hash.to_lowercase());
        }
    }
    if found.len() == 1 {
        found.into_iter().next()
    } else {
        None
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    #[cfg(feature = "updater")]
    {
        use sha2::Digest;
        let mut h = sha2::Sha256::new();
        h.update(data);
        format!("{:x}", h.finalize())
    }
    #[cfg(not(feature = "updater"))]
    {
        let _ = data;
        String::new()
    }
}

#[cfg(feature = "updater")]
fn read_only_or_package_manager_reason() -> Option<String> {
    if let Ok(exe) = std::env::current_exe() {
        let exe_s = exe.display().to_string();
        if exe_s.contains("Caskroom")
            || exe_s.contains("Cellar")
            || exe_s.contains("scoop/apps")
            || exe_s.contains("chocolatey")
            || exe_s.contains("winget")
        {
            return Some("package-manager-managed installation; use its package manager".into());
        }
        if exe
            .metadata()
            .map(|m| m.permissions().readonly())
            .unwrap_or(false)
        {
            return Some("current executable is read-only".into());
        }
        let dir = exe.parent().unwrap_or_else(|| Path::new("."));
        if dir
            .metadata()
            .map(|m| m.permissions().readonly())
            .unwrap_or(false)
        {
            return Some("install directory is read-only".into());
        }
    }
    if std::env::var("DLYT_PACKAGE_MANAGED").is_ok() {
        return Some("DLYT_PACKAGE_MANAGED set".into());
    }
    None
}

#[cfg(feature = "updater")]
fn restart_process(current_exe: &Path) -> Result<()> {
    let args = std::env::args_os()
        .skip(1)
        .filter(|x| x != "update")
        .collect::<Vec<_>>();
    std::process::Command::new(current_exe)
        .args(&args)
        .spawn()
        .context("restart after update")?;
    std::process::exit(0);
}
