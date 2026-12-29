//! Live-Edit & Auto-Sync for remote phone files.
//!
//! Downloads a phone file into a deterministic local cache directory
//! (`~/.cache/oplus-connect/live-edit/<device>/<hash>/<filename>`), opens it
//! with the user's native Linux application (`xdg-open`), watches for local
//! saves (using stat polling so atomic write-and-rename editors like Vim,
//! LibreOffice, GIMP, and VS Code work reliably), and automatically uploads
//! changes back to overwrite the original file on the phone via OShare
//! `opFilepath` + `sync.file.state`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;
use tracing::{debug, info, warn};

use super::browse::{self, RemoteDownloadItem};
use super::send;
use super::FileShareRegistry;

const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(750);
const INITIAL_SETTLE_WINDOW: Duration = Duration::from_millis(2500);
const RECENT_SYNC_SUPPRESS_WINDOW: Duration = Duration::from_secs(30);
const SYNC_UPLOAD_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_LIVE_EDITS: usize = 32;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LiveEditRecord {
    pub id: String,
    pub device_id: String,
    pub remote_path: String,
    pub local_path: String,
    pub name: String,
    /// `"opening"`, `"watching"`, `"syncing"`, `"synced"`, `"stopped"`, or `"error"`.
    pub state: String,
    pub sync_count: u32,
    pub last_synced_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

struct WatchedEntry {
    record: LiveEditRecord,
    stop_tx: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
struct LiveEditStore {
    entries: HashMap<String, WatchedEntry>,
    /// Keyed by `(device_id_lower, remote_path)` -> instant of last completed edit-back sync.
    recent_syncs: HashMap<(String, String), Instant>,
}

static STORE: LazyLock<Mutex<LiveEditStore>> = LazyLock::new(Default::default);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn file_mtime_ms(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn live_edit_cache_root() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("oplus-connect").join("live-edit");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home)
            .join(".cache")
            .join("oplus-connect")
            .join("live-edit");
    }
    std::env::temp_dir().join("oplus-connect-live-edit")
}

/// Computes a deterministic, safe local cache path preserving the original
/// filename and extension so `xdg-open` launches the proper application.
pub fn resolve_local_cache_path(device_id: &str, remote_path: &str, name_hint: &str) -> PathBuf {
    let safe_dev: String = device_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let mut hasher = Sha256::new();
    hasher.update(remote_path.as_bytes());
    let digest = hasher.finalize();
    let short_hash: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();

    let remote_base = remote_path
        .rsplit('/')
        .find(|seg| !seg.is_empty())
        .unwrap_or("");
    let hint = name_hint.trim();
    let has_ext = |s: &str| {
        s.rfind('.')
            .is_some_and(|dot| dot > 0 && dot + 1 < s.len())
    };
    let raw_name = if !remote_base.is_empty() && has_ext(remote_base) {
        remote_base
    } else if !hint.is_empty() {
        hint
    } else if !remote_base.is_empty() {
        remote_base
    } else {
        "file"
    };
    let clean_name: String = raw_name
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | '\0') && !c.is_control())
        .collect();
    let final_name = if clean_name.is_empty() || clean_name == "." || clean_name == ".." {
        "file".to_string()
    } else {
        clean_name
    };

    live_edit_cache_root()
        .join(if safe_dev.is_empty() { "device" } else { &safe_dev })
        .join(short_hash)
        .join(final_name)
}

fn entry_id(device_id: &str, remote_path: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(device_id.to_ascii_lowercase().as_bytes());
    hasher.update(b"::");
    hasher.update(remote_path.as_bytes());
    let digest = hasher.finalize();
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

fn record_recent_sync(device_id: &str, remote_path: &str) {
    let mut store = STORE.lock().unwrap_or_else(|p| p.into_inner());
    let now = Instant::now();
    store
        .recent_syncs
        .retain(|_, ts| now.duration_since(*ts) <= RECENT_SYNC_SUPPRESS_WINDOW);
    store.recent_syncs.insert(
        (device_id.to_ascii_lowercase(), remote_path.to_string()),
        now,
    );
}

/// Returns `true` if the given phone file was uploaded back by Live-Edit within
/// the last 30 seconds (used to suppress redundant `file.monitor` prompts).
pub fn was_recently_synced(device_id: &str, remote_path: &str) -> bool {
    let store = STORE.lock().unwrap_or_else(|p| p.into_inner());
    store
        .recent_syncs
        .get(&(device_id.to_ascii_lowercase(), remote_path.to_string()))
        .is_some_and(|ts| ts.elapsed() <= RECENT_SYNC_SUPPRESS_WINDOW)
}

fn broadcast_record(registry: &Arc<FileShareRegistry>, record: &LiveEditRecord) {
    let payload = serde_json::json!({
        "event": "file_live_edit_update",
        "data": record,
    })
    .to_string();
    registry.broadcast_event(&payload);
}

fn update_record(
    registry: &Arc<FileShareRegistry>,
    id: &str,
    mutate: impl FnOnce(&mut LiveEditRecord),
) {
    let updated = {
        let mut store = STORE.lock().unwrap_or_else(|p| p.into_inner());
        store.entries.get_mut(id).map(|entry| {
            mutate(&mut entry.record);
            entry.record.clone()
        })
    };
    if let Some(rec) = updated {
        broadcast_record(registry, &rec);
    }
}

pub fn list_live_edits() -> Vec<LiveEditRecord> {
    let store = STORE.lock().unwrap_or_else(|p| p.into_inner());
    let mut list: Vec<LiveEditRecord> = store
        .entries
        .values()
        .map(|e| e.record.clone())
        .collect();
    list.sort_by(|a, b| b.last_synced_ms.cmp(&a.last_synced_ms).then(a.name.cmp(&b.name)));
    list
}

pub fn stop_live_edit(registry: &Arc<FileShareRegistry>, id: &str) -> Result<(), String> {
    let removed = {
        let mut store = STORE.lock().unwrap_or_else(|p| p.into_inner());
        store.entries.remove(id)
    };
    let Some(mut entry) = removed else {
        return Err("Live-edit session not found".into());
    };
    if let Some(tx) = entry.stop_tx.take() {
        let _ = tx.send(());
    }
    entry.record.state = "stopped".to_string();
    broadcast_record(registry, &entry.record);
    info!(
        "live_edit: stopped watching {} ({})",
        entry.record.name, entry.record.remote_path
    );
    Ok(())
}

pub fn detach_device(device_id: &str) {
    let key = device_id.to_ascii_lowercase();
    let mut store = STORE.lock().unwrap_or_else(|p| p.into_inner());
    let ids: Vec<String> = store
        .entries
        .iter()
        .filter(|(_, e)| e.record.device_id.eq_ignore_ascii_case(&key))
        .map(|(id, _)| id.clone())
        .collect();
    for id in ids {
        if let Some(mut entry) = store.entries.remove(&id)
            && let Some(tx) = entry.stop_tx.take()
        {
            let _ = tx.send(());
        }
    }
}

fn launch_with_system_app(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    let cmd_name = "xdg-open";
    #[cfg(target_os = "macos")]
    let cmd_name = "open";
    #[cfg(target_os = "windows")]
    let cmd_name = "cmd";

    let mut cmd = std::process::Command::new(cmd_name);
    #[cfg(target_os = "windows")]
    cmd.args(["/C", "start", ""]).arg(path);
    #[cfg(not(target_os = "windows"))]
    cmd.arg(path);

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to open {} with {cmd_name}: {e}", path.display()))?;
    Ok(())
}

/// Downloads the phone file into the live-edit cache (skipping re-download if
/// the local copy is already up-to-date per `file.info.search`), opens it with
/// `xdg-open`, and starts watching it for saves to auto-sync back to the phone.
pub async fn open_for_live_edit(
    registry: Arc<FileShareRegistry>,
    device_id: String,
    item: RemoteDownloadItem,
) -> Result<LiveEditRecord, String> {
    if item.is_folder {
        return Err("Cannot open a folder for live-edit".into());
    }
    if item.file_path.trim().is_empty() {
        return Err("Missing remote file_path".into());
    }

    let id = entry_id(&device_id, &item.file_path);
    let local_path = resolve_local_cache_path(&device_id, &item.file_path, &item.name);
    let display_name = local_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "file".to_string());

    // Determine whether we need to download from phone.
    let mut need_download = !local_path.exists();
    if !need_download {
        if let Ok(local_meta) = tokio::fs::metadata(&local_path).await {
            let local_mtime = file_mtime_ms(&local_meta);
            match browse::fetch_file_mtime_ms(&device_id, &item.file_path).await {
                Ok(Some(phone_mtime)) if phone_mtime > local_mtime => {
                    debug!(
                        "live_edit: phone copy is newer ({} > {}) for {}; re-downloading",
                        phone_mtime, local_mtime, item.file_path
                    );
                    need_download = true;
                }
                Ok(phone_mtime) => {
                    debug!(
                        "live_edit: reusing local cache for {} (phone_mtime={:?}, local_mtime={})",
                        item.file_path, phone_mtime, local_mtime
                    );
                }
                Err(err) => {
                    debug!(
                        "live_edit: file.info.search failed ({}); reusing local cache",
                        err
                    );
                }
            }
        } else {
            need_download = true;
        }
    }

    if need_download {
        if let Some(parent) = local_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("Cannot create live-edit cache dir: {e}"))?;
        }
        browse::download_single_to_path(&device_id, &item, &local_path).await?;
    }

    launch_with_system_app(&local_path)?;

    let (stop_tx, stop_rx) = oneshot::channel();
    let record = LiveEditRecord {
        id: id.clone(),
        device_id: device_id.clone(),
        remote_path: item.file_path.clone(),
        local_path: local_path.to_string_lossy().into_owned(),
        name: display_name,
        state: "watching".to_string(),
        sync_count: 0,
        last_synced_ms: now_ms(),
        error: None,
    };

    // Replace any existing watcher for the same (device, remote_path).
    {
        let mut store = STORE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(mut old) = store.entries.remove(&id)
            && let Some(tx) = old.stop_tx.take()
        {
            let _ = tx.send(());
        }
        while store.entries.len() >= MAX_LIVE_EDITS {
            if let Some(oldest_id) = store
                .entries
                .iter()
                .min_by_key(|(_, e)| e.record.last_synced_ms)
                .map(|(k, _)| k.clone())
                && let Some(mut evicted) = store.entries.remove(&oldest_id)
                && let Some(tx) = evicted.stop_tx.take()
            {
                let _ = tx.send(());
            } else {
                break;
            }
        }
        store.entries.insert(
            id.clone(),
            WatchedEntry {
                record: record.clone(),
                stop_tx: Some(stop_tx),
            },
        );
    }

    broadcast_record(&registry, &record);
    info!(
        "live_edit: opened {} -> {} (watching for edits)",
        item.file_path,
        local_path.display()
    );

    tokio::spawn(watch_loop(
        registry,
        id,
        device_id,
        item.file_path,
        local_path,
        stop_rx,
    ));

    Ok(record)
}

/// Checks whether a file path or MIME type looks like an image.
pub fn is_image_path_or_mime(path: &str, mime: &str) -> bool {
    if mime.to_ascii_lowercase().starts_with("image/") {
        return true;
    }
    let ext = path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "heic" | "heif" | "avif"
    )
}

/// Converts raw image bytes (e.g. WebP thumbnail from `notify: 1`) into a PNG
/// file on disk for Freedesktop D-Bus notification `image-path` hints.
pub fn save_thumbnail_as_png(bytes: &[u8], key: &str) -> Option<PathBuf> {
    if bytes.is_empty() {
        return None;
    }
    let dir = live_edit_cache_root()
        .parent()
        .map(|p| p.join("notify-thumbs"))
        .unwrap_or_else(|| std::env::temp_dir().join("oplus-connect-notify-thumbs"));
    std::fs::create_dir_all(&dir).ok()?;

    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    let digest = hasher.finalize();
    let short_hash: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    let png_path = dir.join(format!("{short_hash}.png"));

    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        std::fs::write(&png_path, bytes).ok()?;
        return Some(png_path);
    }

    let tmp_in = dir.join(format!("{short_hash}.in"));
    std::fs::write(&tmp_in, bytes).ok()?;
    let status = std::process::Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-i"])
        .arg(&tmp_in)
        .args(["-frames:v", "1"])
        .arg(&png_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = std::fs::remove_file(&tmp_in);
    if status.is_ok_and(|s| s.success()) && png_path.exists() {
        return Some(png_path);
    }

    // Fallback: write raw bytes (e.g. .webp) if ffmpeg is unavailable.
    let raw_ext = if bytes.starts_with(b"RIFF") {
        "webp"
    } else if bytes.starts_with(b"\xFF\xD8\xFF") {
        "jpg"
    } else {
        "img"
    };
    let raw_path = dir.join(format!("{short_hash}.{raw_ext}"));
    std::fs::write(&raw_path, bytes).ok()?;
    Some(raw_path)
}

/// Converts a local image file into PNG bytes (pass-through if already PNG,
/// otherwise uses `ffmpeg` for universal JPEG/WebP/HEIC/AVIF/GIF/BMP support).
async fn load_file_as_png_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let raw = tokio::fs::read(path)
        .await
        .map_err(|e| format!("Cannot read downloaded image {}: {e}", path.display()))?;
    if raw.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Ok(raw);
    }
    let path_owned = path.to_path_buf();
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&path_owned)
            .args(["-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
    })
    .await
    .map_err(|e| format!("PNG conversion worker panicked: {e}"))?
    .map_err(|e| format!("Failed to invoke ffmpeg for PNG conversion: {e}"))?;

    if !output.status.success() || output.stdout.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ffmpeg PNG conversion failed: {}", stderr.trim()));
    }
    Ok(output.stdout)
}

/// Downloads a remote phone image into cache (reusing cached copy if fresh),
/// converts it to PNG, and copies it directly to the Wayland clipboard.
pub async fn copy_image_to_clipboard(
    device_id: &str,
    item: &RemoteDownloadItem,
) -> Result<String, String> {
    if item.file_path.trim().is_empty() {
        return Err("Missing remote file_path".into());
    }
    let local_path = resolve_local_cache_path(device_id, &item.file_path, &item.name);
    let display_name = local_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "image.png".to_string());

    if !local_path.exists() {
        if let Some(parent) = local_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("Cannot create image cache dir: {e}"))?;
        }
        browse::download_single_to_path(device_id, item, &local_path).await?;
    }

    let png_bytes = load_file_as_png_bytes(&local_path).await?;
    if !crate::platform::clipboard::write_image_png_async(png_bytes).await {
        return Err("Failed to write image to system clipboard".into());
    }
    info!(
        "live_edit: copied phone image {} to clipboard",
        display_name
    );
    Ok(display_name)
}

async fn watch_loop(
    registry: Arc<FileShareRegistry>,
    id: String,
    device_id: String,
    remote_path: String,
    local_path: PathBuf,
    mut stop_rx: oneshot::Receiver<()>,
) {
    let started_at = Instant::now();
    let initial_sig = tokio::fs::metadata(&local_path)
        .await
        .ok()
        .map(|m| (file_mtime_ms(&m), m.len()));
    let mut last_synced_sig = initial_sig;
    let mut pending_sig: Option<(u64, u64)> = None;

    let mut ticker = tokio::time::interval(WATCH_POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = &mut stop_rx => {
                debug!("live_edit: watcher stopped for {}", remote_path);
                return;
            }
            _ = ticker.tick() => {}
        }

        let Ok(meta) = tokio::fs::metadata(&local_path).await else {
            // File may be mid-atomic-rename (e.g. Vim/LibreOffice); wait for next tick.
            continue;
        };
        let mtime = file_mtime_ms(&meta);
        let size = meta.len();
        if mtime == 0 && size == 0 {
            continue;
        }
        let sig = (mtime, size);

        // Ignore initial timestamp settle right after download/open.
        if started_at.elapsed() < INITIAL_SETTLE_WINDOW
            && initial_sig.is_some_and(|(init_m, init_s)| {
                size == init_s && mtime.abs_diff(init_m) < 2000
            })
        {
            last_synced_sig = Some(sig);
            continue;
        }

        if last_synced_sig == Some(sig) {
            pending_sig = None;
            continue;
        }

        // Require 2 consecutive matching ticks (~1.5s debounce) so we never
        // upload a half-written file while an app is still flushing.
        if pending_sig != Some(sig) {
            pending_sig = Some(sig);
            continue;
        }

        // Stable modification confirmed -> sync back to phone!
        pending_sig = None;
        last_synced_sig = Some(sig);
        debug!(
            "live_edit: detected save on {} (size={}B, mtime={}); uploading to {}",
            local_path.display(),
            size,
            mtime,
            remote_path
        );

        update_record(&registry, &id, |rec| {
            rec.state = "syncing".to_string();
            rec.error = None;
        });

        let sync_res = sync_back_once(&registry, &device_id, &local_path, &remote_path, size, mtime).await;
        match sync_res {
            Ok(()) => {
                record_recent_sync(&device_id, &remote_path);
                info!(
                    "live_edit: synced {} ({}B) back to {}",
                    local_path.display(),
                    size,
                    remote_path
                );
                update_record(&registry, &id, |rec| {
                    rec.state = "synced".to_string();
                    rec.sync_count = rec.sync_count.saturating_add(1);
                    rec.last_synced_ms = now_ms();
                    rec.error = None;
                });
            }
            Err(err) => {
                warn!("live_edit: sync back failed for {}: {}", remote_path, err);
                update_record(&registry, &id, |rec| {
                    rec.state = "error".to_string();
                    rec.error = Some(err);
                });
            }
        }
    }
}

async fn sync_back_once(
    registry: &Arc<FileShareRegistry>,
    device_id: &str,
    local_path: &Path,
    remote_path: &str,
    total_size: u64,
    modified_ms: u64,
) -> Result<(), String> {
    let (_task_id, done_rx) = send::queue_edit_back(
        Arc::clone(registry),
        device_id,
        local_path,
        remote_path,
        modified_ms,
    )
    .await?;

    match tokio::time::timeout(SYNC_UPLOAD_TIMEOUT, done_rx).await {
        Ok(Ok(Ok(()))) => {
            // Best-effort sync.file.state notification (matching macOS fileVerification).
            if let Err(err) =
                browse::sync_file_state(device_id, remote_path, total_size, modified_ms).await
            {
                debug!("live_edit: sync.file.state returned non-fatal err: {}", err);
            }
            Ok(())
        }
        Ok(Ok(Err(err))) => Err(err),
        Ok(Err(_)) => Err("Upload task ended unexpectedly".into()),
        Err(_) => Err(format!(
            "Timed out waiting for phone to receive edited file ({}s)",
            SYNC_UPLOAD_TIMEOUT.as_secs()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_cache_path_is_deterministic_and_preserves_extension() {
        let a = resolve_local_cache_path("DEV-1", "/storage/emulated/0/Documents/notes.md", "notes.md");
        let b = resolve_local_cache_path("DEV-1", "/storage/emulated/0/Documents/notes.md", "");
        let c = resolve_local_cache_path("DEV-1", "/storage/emulated/0/Download/notes.md", "notes.md");
        let d = resolve_local_cache_path("DEV-1", "/storage/emulated/0/Documents/notes.txt", "notes");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.file_name().and_then(|n| n.to_str()), Some("notes.md"));
        assert_eq!(d.file_name().and_then(|n| n.to_str()), Some("notes.txt"));
    }

    #[test]
    fn recent_sync_suppression_matches_case_insensitive_device() {
        record_recent_sync("ABCD1234", "/storage/emulated/0/Documents/a.txt");
        assert!(was_recently_synced("abcd1234", "/storage/emulated/0/Documents/a.txt"));
        assert!(!was_recently_synced("abcd1234", "/storage/emulated/0/Documents/b.txt"));
    }
}
