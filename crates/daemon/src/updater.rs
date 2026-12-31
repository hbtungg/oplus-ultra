//! GitHub Releases self-updater for `oplus-ultra`.
//!
//! Features:
//! - Accurate SemVer 2.0 comparison (including pre-release ordering).
//! - Quiet background check on startup (with 12h cache in `$XDG_CACHE_HOME/oplus-ultra/`).
//! - Mandatory SHA-256 verification against `SHA256SUMS` before extraction.
//! - Atomic binary replacement (`*.bak` rollback) for user-writable installs (`~/.local/bin`),
//!   or friendly manual-update notice for system-managed paths (`/usr/bin`).
//! - Never touches `$XDG_CONFIG_HOME/oplus-ultra/`.

use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::process::Command;
use tracing::{debug, info, warn};

use crate::state::AppState;

/// Default GitHub repository (`owner/repo`). Can be overridden at compile time via
/// `OPLUS_ULTRA_REPO` or at runtime via `OPLUS_ULTRA_REPO` env var.
pub const DEFAULT_GITHUB_REPO: &str = match option_env!("OPLUS_ULTRA_REPO") {
    Some(repo) => repo,
    None => "ruyan-lyu/oplus-ultra",
};

const STARTUP_CHECK_DELAY: Duration = Duration::from_secs(25);
const CACHE_TTL_SECS: u64 = 12 * 3600;
const ASSET_ARCH_MARKER: &str = "linux-x86_64";
const CHECKSUM_ASSET_NAME: &str = "SHA256SUMS";

pub fn github_repo() -> String {
    std::env::var("OPLUS_ULTRA_REPO")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.contains('/'))
        .unwrap_or_else(|| DEFAULT_GITHUB_REPO.to_string())
}

pub fn cache_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CACHE_HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir).join("oplus-ultra");
    }
    let home = std::env::var_os("HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join(".cache").join("oplus-ultra")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub state: String,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub release_notes: Option<String>,
    pub release_url: Option<String>,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub checksums_url: Option<String>,
    pub progress: u8,
    pub install_mode: String,
    pub message: Option<String>,
    pub last_checked_at: Option<u64>,
}

impl Default for UpdateStatus {
    fn default() -> Self {
        Self {
            state: "idle".to_string(),
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            latest_version: None,
            release_notes: None,
            release_url: None,
            asset_name: None,
            asset_url: None,
            checksums_url: None,
            progress: 0,
            install_mode: detect_install_mode_for_current_exe().as_str().to_string(),
            message: None,
            last_checked_at: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMode {
    UserLocal,
    SystemManaged,
}

impl InstallMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserLocal => "user_local",
            Self::SystemManaged => "system_managed",
        }
    }
}

pub fn detect_install_mode(exe_path: &Path) -> InstallMode {
    let Some(parent) = exe_path.parent() else {
        return InstallMode::SystemManaged;
    };
    let s = parent.to_string_lossy();
    if s.starts_with("/usr/") || s == "/bin" || s == "/sbin" || s.starts_with("/opt/") {
        return InstallMode::SystemManaged;
    }
    // Probe whether parent directory is writable by the current user.
    let probe = parent.join(format!(".oplus-write-probe-{}", std::process::id()));
    match File::create(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            InstallMode::UserLocal
        }
        Err(_) => InstallMode::SystemManaged,
    }
}

pub fn detect_install_mode_for_current_exe() -> InstallMode {
    std::env::current_exe()
        .map(|p| detect_install_mode(&p))
        .unwrap_or(InstallMode::SystemManaged)
}

/// Minimal SemVer 2.0 representation supporting `MAJOR.MINOR.PATCH[-PRERELEASE]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<String>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
        let without_build = trimmed.split('+').next().unwrap_or(trimmed);
        let (core, pre_part) = match without_build.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch = parts.next()?.parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre_part {
            Some(p) if !p.is_empty() => p.split('.').map(str::to_string).collect(),
            Some(_) => return None,
            None => Vec::new(),
        };
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                // Stable release has higher precedence than pre-release of same version.
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => {
                    for (a, b) in self.pre.iter().zip(other.pre.iter()) {
                        let ord = match (a.parse::<u64>(), b.parse::<u64>()) {
                            (Ok(na), Ok(nb)) => na.cmp(&nb),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            (Err(_), Err(_)) => a.cmp(b),
                        };
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                    self.pre.len().cmp(&other.pre.len())
                }
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (SemVer::parse(current), SemVer::parse(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

/// Computes lowercase hex SHA-256 of a file.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    Ok(hex)
}

/// Parses a standard `SHA256SUMS` file and verifies `asset_name` matches `file_path`.
pub fn verify_sha256_sums(
    sums_text: &str,
    asset_name: &str,
    file_path: &Path,
) -> Result<(), String> {
    let expected = sums_text
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                return None;
            }
            let mut parts = trimmed.split_whitespace();
            let hash = parts.next()?.to_ascii_lowercase();
            let name = parts.next()?.trim_start_matches('*');
            let basename = Path::new(name)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(name);
            (basename == asset_name).then_some(hash)
        })
        .next()
        .ok_or_else(|| format!("Checksum entry for '{asset_name}' not found in SHA256SUMS"))?;

    if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("Malformed SHA-256 digest in SHA256SUMS".to_string());
    }

    let actual =
        sha256_file(file_path).map_err(|err| format!("Failed to hash downloaded archive: {err}"))?;
    if actual != expected {
        return Err(format!(
            "SHA-256 mismatch for {asset_name}: expected {expected}, got {actual}"
        ));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct UpdateCacheFile {
    checked_at: u64,
    status: UpdateStatus,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn cache_file_path() -> PathBuf {
    cache_dir().join("update_cache.json")
}

fn load_fresh_cache() -> Option<UpdateStatus> {
    let raw = fs::read_to_string(cache_file_path()).ok()?;
    let cached: UpdateCacheFile = serde_json::from_str(&raw).ok()?;
    if now_unix_secs().saturating_sub(cached.checked_at) <= CACHE_TTL_SECS {
        Some(cached.status)
    } else {
        None
    }
}

fn save_cache(status: &UpdateStatus) {
    let dir = cache_dir();
    let _ = fs::create_dir_all(&dir);
    let payload = UpdateCacheFile {
        checked_at: now_unix_secs(),
        status: status.clone(),
    };
    if let Ok(bytes) = serde_json::to_vec_pretty(&payload) {
        let _ = fs::write(cache_file_path(), bytes);
    }
}

/// Evaluates a parsed GitHub release response JSON into an `UpdateStatus`.
pub fn evaluate_release_json(current_version: &str, json_body: &str) -> Result<UpdateStatus, String> {
    let release: GitHubRelease = serde_json::from_str(json_body)
        .map_err(|err| format!("Invalid GitHub Releases API JSON: {err}"))?;

    let latest_clean = release
        .tag_name
        .trim()
        .strip_prefix('v')
        .unwrap_or(release.tag_name.trim())
        .to_string();

    let tarball = release.assets.iter().find(|a| {
        a.name.contains(ASSET_ARCH_MARKER)
            && (a.name.ends_with(".tar.gz") || a.name.ends_with(".tgz"))
    });
    let checksums = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(CHECKSUM_ASSET_NAME));

    let install_mode = detect_install_mode_for_current_exe().as_str().to_string();
    let newer = is_newer_version(current_version, &latest_clean);
    let notes = release
        .body
        .map(|b| b.trim().chars().take(1200).collect::<String>())
        .filter(|b| !b.is_empty());

    let (state, message) = if newer {
        (
            "available".to_string(),
            Some(format!("New version v{latest_clean} is available")),
        )
    } else {
        (
            "up_to_date".to_string(),
            Some(format!("Already on latest version v{current_version}")),
        )
    };

    Ok(UpdateStatus {
        state,
        current_version: current_version.to_string(),
        latest_version: Some(latest_clean),
        release_notes: notes,
        release_url: release.html_url,
        asset_name: tarball.map(|a| a.name.clone()),
        asset_url: tarball.map(|a| a.browser_download_url.clone()),
        checksums_url: checksums.map(|a| a.browser_download_url.clone()),
        progress: 0,
        install_mode,
        message,
        last_checked_at: Some(now_unix_secs()),
    })
}

/// Classifies HTTP status codes from GitHub API into user-friendly error strings.
pub fn classify_api_http_error(http_code: u16) -> String {
    match http_code {
        403 | 429 => "GitHub API rate limit reached; please try again later.".to_string(),
        404 => "No published GitHub release found yet.".to_string(),
        0 => "Could not reach GitHub (offline or network unavailable).".to_string(),
        code => format!("GitHub API returned HTTP {code}."),
    }
}

async fn fetch_latest_release_raw(repo: &str) -> Result<String, (u16, String)> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let ua = format!("oplus-ultra/{}", env!("CARGO_PKG_VERSION"));
    let output = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--location",
            "--max-time",
            "15",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            &format!("User-Agent: {ua}"),
            "-w",
            "\n%{http_code}",
            &url,
        ])
        .output()
        .await
        .map_err(|err| (0u16, format!("Failed to launch curl: {err}")))?;

    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let (body, code_str) = match text.rsplit_once('\n') {
        Some((b, c)) => (b.to_string(), c.trim().to_string()),
        None => (String::new(), text.trim().to_string()),
    };
    let http_code = code_str.parse::<u16>().unwrap_or(0);
    if !output.status.success() || !(200..300).contains(&http_code) {
        return Err((http_code, classify_api_http_error(http_code)));
    }
    Ok(body)
}

async fn download_to_file(url: &str, dest: &Path) -> Result<(), String> {
    let ua = format!("oplus-ultra/{}", env!("CARGO_PKG_VERSION"));
    let output = Command::new("curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--max-time",
            "180",
            "-H",
            &format!("User-Agent: {ua}"),
            "-o",
            &dest.to_string_lossy(),
            url,
        ])
        .output()
        .await
        .map_err(|err| format!("Failed to launch curl: {err}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("Download failed: {}", stderr.trim()));
    }
    Ok(())
}

/// Checks GitHub Releases for updates. When `background` is true, respects the 12h
/// cache TTL and suppresses error states so offline/private repos fail quietly.
pub async fn check_for_updates(state: &AppState, background: bool) -> UpdateStatus {
    if background && let Some(cached) = load_fresh_cache() {
        state.set_update_status(cached.clone()).await;
        return cached;
    }

    if !background {
        let mut checking = state.get_update_status().await;
        checking.state = "checking".to_string();
        checking.progress = 0;
        checking.message = Some("Checking GitHub Releases...".to_string());
        state.set_update_status(checking).await;
    }

    let repo = github_repo();
    match fetch_latest_release_raw(&repo).await {
        Ok(body) => match evaluate_release_json(env!("CARGO_PKG_VERSION"), &body) {
            Ok(status) => {
                save_cache(&status);
                state.set_update_status(status.clone()).await;
                if status.state == "available" {
                    info!(
                        "updater: new release v{} available (current v{})",
                        status.latest_version.as_deref().unwrap_or("?"),
                        status.current_version
                    );
                }
                status
            }
            Err(err) => {
                if background {
                    debug!("updater: background check parse skipped: {err}");
                    return state.get_update_status().await;
                }
                let mut status = state.get_update_status().await;
                status.state = "error".to_string();
                status.message = Some(err);
                status.last_checked_at = Some(now_unix_secs());
                state.set_update_status(status.clone()).await;
                status
            }
        },
        Err((code, msg)) => {
            if background {
                debug!("updater: background check skipped (HTTP {code}): {msg}");
                return state.get_update_status().await;
            }
            let mut status = state.get_update_status().await;
            status.state = if code == 404 {
                "up_to_date".to_string()
            } else {
                "error".to_string()
            };
            status.message = Some(msg);
            status.last_checked_at = Some(now_unix_secs());
            state.set_update_status(status.clone()).await;
            status
        }
    }
}

/// Atomically replaces `target_dir/oplus-ultra-daemon` and `target_dir/oplus-ultra-gui`
/// from `extracted_dir`, keeping `.bak` backups for rollback. Never touches config dirs.
pub fn atomic_replace_binaries(extracted_dir: &Path, target_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut replaced = Vec::new();
    for bin_name in ["oplus-ultra-daemon", "oplus-ultra-gui"] {
        let Some(src) = find_file_recursive(extracted_dir, bin_name) else {
            if bin_name == "oplus-ultra-daemon" {
                return Err(format!("Archive is missing required binary '{bin_name}'"));
            }
            continue;
        };
        #[cfg(unix)]
        fs::set_permissions(&src, fs::Permissions::from_mode(0o755))
            .map_err(|err| format!("Failed to chmod {bin_name}: {err}"))?;

        let dest = target_dir.join(bin_name);
        let staging = target_dir.join(format!("{bin_name}.new"));
        let backup = target_dir.join(format!("{bin_name}.bak"));

        fs::copy(&src, &staging)
            .map_err(|err| format!("Failed to stage {bin_name}: {err}"))?;
        #[cfg(unix)]
        fs::set_permissions(&staging, fs::Permissions::from_mode(0o755))
            .map_err(|err| format!("Failed to set permissions on staged {bin_name}: {err}"))?;

        if dest.exists() {
            let _ = fs::remove_file(&backup);
            fs::copy(&dest, &backup)
                .map_err(|err| format!("Failed to back up {bin_name}: {err}"))?;
        }
        if let Err(err) = fs::rename(&staging, &dest) {
            let _ = fs::remove_file(&staging);
            // Rollback previously replaced binaries on failure.
            rollback_binaries(&replaced);
            return Err(format!("Atomic rename failed for {bin_name}: {err}"));
        }
        replaced.push(dest);
    }
    Ok(replaced)
}

pub fn rollback_binaries(replaced: &[PathBuf]) {
    for dest in replaced {
        let backup = dest.with_extension("bak");
        if backup.exists() {
            let _ = fs::rename(&backup, dest);
        }
    }
}

fn find_file_recursive(root: &Path, wanted: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.file_name().and_then(|s| s.to_str()) == Some(wanted) {
            return Some(path);
        }
        if path.is_dir()
            && let Some(found) = find_file_recursive(&path, wanted)
        {
            return Some(found);
        }
    }
    None
}

/// Downloads, SHA-256 verifies, extracts, atomically installs, and restarts the
/// user service (`oplus-ultra.service`).
pub async fn apply_update(state: AppState) -> UpdateStatus {
    let mut status = state.get_update_status().await;
    if status.state != "available" {
        status = check_for_updates(&state, false).await;
    }
    if status.state != "available" {
        return status;
    }

    let exe_path = match std::env::current_exe() {
        Ok(p) => p,
        Err(err) => {
            status.state = "error".to_string();
            status.message = Some(format!("Cannot locate running executable: {err}"));
            state.set_update_status(status.clone()).await;
            return status;
        }
    };

    if detect_install_mode(&exe_path) == InstallMode::SystemManaged {
        status.state = "manual_required".to_string();
        status.install_mode = InstallMode::SystemManaged.as_str().to_string();
        status.message = Some(format!(
            "Installed in system directory ({}). Please update manually via your package manager or GitHub Releases.",
            exe_path.parent().map(|p| p.display().to_string()).unwrap_or_default()
        ));
        state.set_update_status(status.clone()).await;
        return status;
    }

    let (Some(asset_name), Some(asset_url), Some(checksums_url)) = (
        status.asset_name.clone(),
        status.asset_url.clone(),
        status.checksums_url.clone(),
    ) else {
        status.state = "error".to_string();
        status.message = Some(
            "Release is missing a linux-x86_64 tarball or SHA256SUMS asset; aborting for safety."
                .to_string(),
        );
        state.set_update_status(status.clone()).await;
        return status;
    };

    let staging_root = cache_dir().join(format!("staging-{}", now_unix_secs()));
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    if let Err(err) = builder.create(&staging_root) {
        status.state = "error".to_string();
        status.message = Some(format!("Failed to create staging directory: {err}"));
        state.set_update_status(status.clone()).await;
        return status;
    }

    let archive_path = staging_root.join(&asset_name);
    let sums_path = staging_root.join(CHECKSUM_ASSET_NAME);
    let extract_dir = staging_root.join("extracted");
    let _ = fs::create_dir_all(&extract_dir);

    status.state = "downloading".to_string();
    status.progress = 20;
    status.message = Some(format!("Downloading {asset_name}..."));
    state.set_update_status(status.clone()).await;

    if let Err(err) = download_to_file(&asset_url, &archive_path).await {
        let _ = fs::remove_dir_all(&staging_root);
        status.state = "error".to_string();
        status.message = Some(err);
        state.set_update_status(status.clone()).await;
        return status;
    }

    status.progress = 55;
    status.message = Some("Downloading SHA256SUMS...".to_string());
    state.set_update_status(status.clone()).await;

    if let Err(err) = download_to_file(&checksums_url, &sums_path).await {
        let _ = fs::remove_dir_all(&staging_root);
        status.state = "error".to_string();
        status.message = Some(err);
        state.set_update_status(status.clone()).await;
        return status;
    }

    status.state = "verifying".to_string();
    status.progress = 70;
    status.message = Some("Verifying SHA-256 integrity...".to_string());
    state.set_update_status(status.clone()).await;

    let sums_text = match fs::read_to_string(&sums_path) {
        Ok(s) => s,
        Err(err) => {
            let _ = fs::remove_dir_all(&staging_root);
            status.state = "error".to_string();
            status.message = Some(format!("Failed to read SHA256SUMS: {err}"));
            state.set_update_status(status.clone()).await;
            return status;
        }
    };

    if let Err(err) = verify_sha256_sums(&sums_text, &asset_name, &archive_path) {
        let _ = fs::remove_dir_all(&staging_root);
        status.state = "error".to_string();
        status.message = Some(err);
        state.set_update_status(status.clone()).await;
        return status;
    }

    status.state = "installing".to_string();
    status.progress = 85;
    status.message = Some("Extracting and installing binaries...".to_string());
    state.set_update_status(status.clone()).await;

    let tar_out = Command::new("tar")
        .args([
            "-xzf",
            &archive_path.to_string_lossy(),
            "-C",
            &extract_dir.to_string_lossy(),
        ])
        .output()
        .await;
    match tar_out {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            let _ = fs::remove_dir_all(&staging_root);
            status.state = "error".to_string();
            status.message = Some(format!(
                "tar extraction failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
            state.set_update_status(status.clone()).await;
            return status;
        }
        Err(err) => {
            let _ = fs::remove_dir_all(&staging_root);
            status.state = "error".to_string();
            status.message = Some(format!("Failed to run tar: {err}"));
            state.set_update_status(status.clone()).await;
            return status;
        }
    }

    // Pre-flight check: verify the extracted daemon binary executes cleanly on this machine
    // before replacing the running binary.
    if let Some(new_daemon) = find_file_recursive(&extract_dir, "oplus-ultra-daemon") {
        #[cfg(unix)]
        let _ = fs::set_permissions(&new_daemon, fs::Permissions::from_mode(0o755));
        match Command::new(&new_daemon).arg("--version").output().await {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                let _ = fs::remove_dir_all(&staging_root);
                status.state = "error".to_string();
                status.message = Some(format!(
                    "Downloaded binary failed compatibility check: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
                state.set_update_status(status.clone()).await;
                return status;
            }
            Err(err) => {
                let _ = fs::remove_dir_all(&staging_root);
                status.state = "error".to_string();
                status.message = Some(format!("Downloaded binary could not be executed: {err}"));
                state.set_update_status(status.clone()).await;
                return status;
            }
        }
    }

    let target_dir = exe_path.parent().unwrap_or_else(|| Path::new("."));
    let replaced = match atomic_replace_binaries(&extract_dir, target_dir) {
        Ok(r) => r,
        Err(err) => {
            let _ = fs::remove_dir_all(&staging_root);
            status.state = "error".to_string();
            status.message = Some(err);
            state.set_update_status(status.clone()).await;
            return status;
        }
    };
    let _ = fs::remove_dir_all(&staging_root);

    status.state = "restarting".to_string();
    status.progress = 100;
    status.message = Some("Update installed! Restarting oplus-ultra service...".to_string());
    state.set_update_status(status.clone()).await;

    // Restart systemd user service with `--no-block` so `systemctl` exits 0 immediately
    // after queueing the restart job instead of getting SIGTERM'd inside our own cgroup
    // and triggering a false rollback.
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(600)).await;
        let restart = Command::new("systemctl")
            .args(["--user", "restart", "--no-block", "oplus-ultra.service"])
            .output()
            .await;
        match restart {
            Ok(out) if out.status.success() => {
                info!("updater: queued systemctl --user restart --no-block oplus-ultra.service");
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                // If systemctl itself was killed by SIGTERM (exit code None), systemd is already restarting us.
                if out.status.code().is_some() {
                    warn!(
                        "updater: systemd restart failed ({}); rolling back binaries",
                        stderr.trim()
                    );
                    rollback_binaries(&replaced);
                }
            }
            Err(err) => {
                warn!("updater: systemctl unavailable ({err}); restart daemon manually to use new binary");
            }
        }
    });

    status
}

/// Runs a quiet background update check shortly after daemon startup.
pub async fn run_background_update_check(state: AppState) {
    tokio::time::sleep(STARTUP_CHECK_DELAY).await;
    if !state.is_auto_check_updates_enabled() {
        return;
    }
    let _ = check_for_updates(&state, true).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_ordering_handles_stable_and_prerelease() {
        assert!(is_newer_version("1.0.0", "1.0.1"));
        assert!(is_newer_version("1.0.0", "v1.1.0"));
        assert!(is_newer_version("1.0.0-alpha.1", "1.0.0-alpha.2"));
        assert!(is_newer_version("1.0.0-alpha.2", "1.0.0-beta.1"));
        assert!(is_newer_version("1.0.0-rc.1", "1.0.0"));
        assert!(!is_newer_version("1.0.0", "1.0.0"));
        assert!(!is_newer_version("1.0.0", "1.0.0-rc.1"));
        assert!(!is_newer_version("1.2.0", "1.1.9"));
        assert!(!is_newer_version("1.0.0", "not-a-semver"));
    }

    #[test]
    fn sha256_verification_passes_and_rejects_tampered_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("oplus-ultra-1.0.1-linux-x86_64.tar.gz");
        fs::write(&archive, b"legitimate-release-payload").unwrap();

        let digest = sha256_file(&archive).unwrap();
        let sums = format!(
            "0000000000000000000000000000000000000000000000000000000000000000  other.tar.gz\n\
             {digest}  oplus-ultra-1.0.1-linux-x86_64.tar.gz\n"
        );

        assert!(
            verify_sha256_sums(&sums, "oplus-ultra-1.0.1-linux-x86_64.tar.gz", &archive).is_ok()
        );

        // Tamper a single byte and confirm verification fails.
        fs::write(&archive, b"legitimate-release-payloaD").unwrap();
        let err = verify_sha256_sums(&sums, "oplus-ultra-1.0.1-linux-x86_64.tar.gz", &archive)
            .unwrap_err();
        assert!(err.contains("SHA-256 mismatch"), "unexpected error: {err}");

        // Missing asset entry in SHA256SUMS must also fail.
        let missing = verify_sha256_sums(&sums, "unknown.tar.gz", &archive).unwrap_err();
        assert!(missing.contains("not found"), "unexpected error: {missing}");
    }

    #[test]
    fn api_offline_and_rate_limit_messages_are_friendly() {
        assert!(classify_api_http_error(0).contains("offline"));
        assert!(classify_api_http_error(403).contains("rate limit"));
        assert!(classify_api_http_error(429).contains("rate limit"));
        assert!(classify_api_http_error(404).contains("No published"));
    }

    #[test]
    fn atomic_replace_preserves_user_config_and_supports_rollback() {
        let root = tempfile::tempdir().unwrap();
        let config_dir = root.path().join("config/oplus-ultra");
        let bin_dir = root.path().join("local/bin");
        let extract_dir = root.path().join("extracted");
        fs::create_dir_all(&config_dir).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&extract_dir).unwrap();

        let identity_path = config_dir.join("identity.json");
        let mtls_path = config_dir.join("oshare_mtls.json");
        fs::write(&identity_path, r#"{"pdid":"TEST12345678"}"#).unwrap();
        fs::write(&mtls_path, r#"{"cert":"secret"}"#).unwrap();

        fs::write(bin_dir.join("oplus-ultra-daemon"), b"old-daemon").unwrap();
        fs::write(bin_dir.join("oplus-ultra-gui"), b"old-gui").unwrap();
        fs::write(extract_dir.join("oplus-ultra-daemon"), b"new-daemon").unwrap();
        fs::write(extract_dir.join("oplus-ultra-gui"), b"new-gui").unwrap();

        let replaced = atomic_replace_binaries(&extract_dir, &bin_dir).unwrap();
        assert_eq!(replaced.len(), 2);
        assert_eq!(
            fs::read(bin_dir.join("oplus-ultra-daemon")).unwrap(),
            b"new-daemon"
        );
        assert_eq!(
            fs::read(bin_dir.join("oplus-ultra-gui")).unwrap(),
            b"new-gui"
        );
        assert!(bin_dir.join("oplus-ultra-daemon.bak").exists());

        // User config files must remain untouched.
        assert_eq!(
            fs::read_to_string(&identity_path).unwrap(),
            r#"{"pdid":"TEST12345678"}"#
        );
        assert_eq!(
            fs::read_to_string(&mtls_path).unwrap(),
            r#"{"cert":"secret"}"#
        );

        // Rollback restores original binaries.
        rollback_binaries(&replaced);
        assert_eq!(
            fs::read(bin_dir.join("oplus-ultra-daemon")).unwrap(),
            b"old-daemon"
        );
        assert_eq!(
            fs::read(bin_dir.join("oplus-ultra-gui")).unwrap(),
            b"old-gui"
        );
    }

    #[test]
    fn evaluates_release_json_and_extracts_assets() {
        let json = r####"{
            "tag_name": "v1.2.0",
            "body": "### What's New\n- Auto-connect\n- Self-updater",
            "html_url": "https://github.com/ruyan-lyu/oplus-ultra/releases/tag/v1.2.0",
            "assets": [
                {
                    "name": "oplus-ultra-1.2.0-linux-x86_64.tar.gz",
                    "browser_download_url": "https://example.invalid/oplus-ultra-1.2.0-linux-x86_64.tar.gz"
                },
                {
                    "name": "SHA256SUMS",
                    "browser_download_url": "https://example.invalid/SHA256SUMS"
                }
            ]
        }"####;
        let status = evaluate_release_json("1.0.0", json).unwrap();
        assert_eq!(status.state, "available");
        assert_eq!(status.latest_version.as_deref(), Some("1.2.0"));
        assert_eq!(
            status.asset_name.as_deref(),
            Some("oplus-ultra-1.2.0-linux-x86_64.tar.gz")
        );
        assert!(status.checksums_url.is_some());
    }
}
