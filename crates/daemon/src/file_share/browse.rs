//! Cross-device file management (browse folders, categories, photo albums,
//! search, thumbnails, and PC-initiated downloads) over the authenticated
//! `app:oshare.win.agent` Panta win channel and phone mTLS OShare HTTPS/WSS.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tracing::{debug, info, warn};

use super::protocol::{
    DownloadFileInfo, Envelope, EnvelopeKind, Status, TaskName, WsMessage, WsStream, version,
};
use super::receive::{
    connect_tls, extract_zip, get_identity, https_get_bytes_with_type,
    https_get_to_file_with_host, notify_received, register_serverstart_waiter, safe_target_path,
};
use super::{FileShareRegistry, FileTransferRecord};

const RPC_TIMEOUT: Duration = Duration::from_secs(20);
const CLIENTSTART_TIMEOUT: Duration = Duration::from_secs(8);
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const WS_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const DOWNLOAD_ACK_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_DOWNLOAD_ITEMS: usize = 256;
const MAX_THUMBNAIL_CACHE_ENTRIES: usize = 256;
const MAX_CONCURRENT_THUMBNAILS: usize = 4;
const MAX_RECENT_PROMPTS: usize = 12;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecentFilesPrompt {
    pub device_id: String,
    pub items: Vec<RemoteFileItem>,
    pub timestamp: u64,
}

#[derive(Default)]
struct RecentPromptStore {
    prompts: VecDeque<RecentFilesPrompt>,
    /// Keyed by `(device_id_lower, path)` -> last prompted instant (dedupes notify:1 + notify:6).
    seen_paths: HashMap<(String, String), Instant>,
    /// Stashed thumbnail bytes from `notify: 1` (`thumbnailData: [i8, ...]`) awaiting `notify: 6`.
    pending_thumbnails: HashMap<String, (Instant, Vec<u8>)>,
}

static RECENT_PROMPTS: LazyLock<Mutex<RecentPromptStore>> = LazyLock::new(Default::default);
const RECENT_PROMPT_DEDUP_WINDOW: Duration = Duration::from_secs(60);
const PENDING_THUMBNAIL_TTL: Duration = Duration::from_secs(15);

struct BrowseLink {
    generation: u64,
    win_tx: mpsc::UnboundedSender<String>,
}

struct ThumbnailCache {
    map: HashMap<String, (String, Vec<u8>)>,
    order: VecDeque<String>,
}

impl ThumbnailCache {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&self, key: &str) -> Option<(String, Vec<u8>)> {
        self.map.get(key).cloned()
    }

    fn insert(&mut self, key: String, value: (String, Vec<u8>)) {
        if let Some(slot) = self.map.get_mut(&key) {
            *slot = value;
            return;
        }
        while self.order.len() >= MAX_THUMBNAIL_CACHE_ENTRIES {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, value);
    }
}

static LINKS: LazyLock<Mutex<HashMap<String, BrowseLink>>> = LazyLock::new(Default::default);
static PENDING_RPC: LazyLock<Mutex<HashMap<String, oneshot::Sender<Value>>>> =
    LazyLock::new(Default::default);
static THUMBNAIL_CACHE: LazyLock<Mutex<ThumbnailCache>> =
    LazyLock::new(|| Mutex::new(ThumbnailCache::new()));
static THUMBNAIL_SEMAPHORE: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(MAX_CONCURRENT_THUMBNAILS));
static THUMBNAIL_DEBUG_LOGS: AtomicUsize = AtomicUsize::new(0);

pub fn attach_session(generation: u64, device_id: String, win_tx: mpsc::UnboundedSender<String>) {
    let key = device_id.to_ascii_lowercase();
    let sub_tx = win_tx.clone();
    let sub_device = device_id.clone();
    LINKS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(key, BrowseLink { generation, win_tx });

    // Subscribe to ColorOS recent-file push notifications (`file.recently.list`
    // with `sessionId: "toast_<deviceId>"`), matching macOS `startFileRecentlyListPoll`.
    let subscribe_payload = json!({
        "api": "file.recently.list",
        "deviceId": sub_device,
        "header": {
            "clientVersion": "1.0.0",
            "apilevel": "1",
        },
        "body": {
            "type": 1,
            "deviceId": sub_device,
        },
        "sessionId": format!("toast_{}", sub_device.trim()),
    })
    .to_string();
    debug!("cross_file: subscribing to recent files monitor for {}", sub_device);
    let _ = sub_tx.send(subscribe_payload);
}

pub fn detach_session(device_id: &str, generation: u64) {
    let key = device_id.to_ascii_lowercase();
    let mut guard = LINKS.lock().unwrap_or_else(|p| p.into_inner());
    if guard
        .get(&key)
        .is_some_and(|link| link.generation == generation)
    {
        guard.remove(&key);
    }
    super::live_edit::detach_device(device_id);
}

pub fn recent_prompts() -> Vec<RecentFilesPrompt> {
    RECENT_PROMPTS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .prompts
        .iter()
        .cloned()
        .collect()
}

pub fn clear_recent_prompts(device_id: Option<&str>) {
    let mut store = RECENT_PROMPTS.lock().unwrap_or_else(|p| p.into_inner());
    match device_id {
        Some(dev) => store
            .prompts
            .retain(|p| !p.device_id.eq_ignore_ascii_case(dev)),
        None => store.prompts.clear(),
    }
}

/// Dispatches an incoming win-channel JSON message to any pending CrossFile RPC
/// or unsolicited `file.monitor` / `file.recently.list` push notification.
/// Returns `true` if the message was consumed by CrossFile.
pub fn on_win_message(registry: &Arc<FileShareRegistry>, device_id: &str, text: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    if let Some(session_id) = value.get("sessionId").and_then(Value::as_str) {
        let tx = PENDING_RPC
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(session_id);
        if let Some(tx) = tx {
            let _ = tx.send(value);
            return true;
        }
    }

    let api = value
        .get("api")
        .or_else(|| value.get("event"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let is_recent_push = api == "file.monitor" || api == "file.recently.list";
    if !is_recent_push {
        return false;
    }

    let dev_key = device_id.to_ascii_lowercase();
    let notify_kind = value.pointer("/result/notify").and_then(Value::as_i64);
    // ColorOS notify codes: 1=create/thumbnail, 2=move/rename, 4=delete, 5/6=metadata ready.
    if notify_kind == Some(4) {
        debug!("cross_file: ignoring file delete push (notify=4) from {}", device_id);
        return true;
    }

    // Extract inline signed-byte `thumbnailData` (e.g. WebP RIFF bytes in notify=1).
    let inline_thumb = value
        .pointer("/result/file/thumbnailData")
        .and_then(parse_signed_byte_array);

    let mut parsed_items = Vec::new();
    if let Some(file_obj) = value.pointer("/result/file")
        && file_obj.is_object()
    {
        if let Some(mut item) = parse_item(file_obj, false)
            && !item.path.trim().is_empty()
            && !should_filter_item(&item, false)
        {
            // Ensure filename includes extension from `filePath` or `fileFormat`.
            if let Some(base) = item.path.rsplit('/').find(|s| !s.is_empty())
                && base.contains('.')
                && !item.name.contains('.')
            {
                item.name = base.to_string();
            }
            parsed_items.push(item);
        }
    } else {
        parsed_items = parse_browse_response(&value, false).items;
    }

    // If packet only carried `thumbnailData` (ColorOS notify=1 before notify=6),
    // stash the decoded WebP bytes so we can pre-seed `THUMBNAIL_CACHE` when notify=6 arrives.
    if parsed_items.is_empty() {
        if let Some(thumb_bytes) = inline_thumb
            && !thumb_bytes.is_empty()
        {
            debug!(
                "cross_file: stashed {}B inline thumbnailData (notify={:?}) from {}",
                thumb_bytes.len(),
                notify_kind,
                device_id
            );
            let mut store = RECENT_PROMPTS.lock().unwrap_or_else(|p| p.into_inner());
            store
                .pending_thumbnails
                .insert(dev_key, (Instant::now(), thumb_bytes));
        }
        return true;
    }

    let mut fresh_items = Vec::new();
    let mut stashed_thumb: Option<Vec<u8>> = inline_thumb;
    {
        let mut store = RECENT_PROMPTS.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        store
            .seen_paths
            .retain(|_, ts| now.duration_since(*ts) <= RECENT_PROMPT_DEDUP_WINDOW);
        if stashed_thumb.is_none()
            && let Some((ts, bytes)) = store.pending_thumbnails.remove(&dev_key)
            && now.duration_since(ts) <= PENDING_THUMBNAIL_TTL
        {
            stashed_thumb = Some(bytes);
        }

        for item in parsed_items {
            if item.is_dir || item.path.trim().is_empty() {
                continue;
            }
            if super::live_edit::was_recently_synced(device_id, &item.path) {
                debug!(
                    "cross_file: suppressing recent-file prompt for just-synced {}",
                    item.path
                );
                continue;
            }
            let dedup_key = (dev_key.clone(), item.path.clone());
            if let std::collections::hash_map::Entry::Vacant(e) = store.seen_paths.entry(dedup_key) {
                e.insert(now);
                fresh_items.push(item);
            }
        }

        // Pre-seed thumbnail cache for the first fresh item if we have inline WebP bytes.
        let mut notif_thumb_bytes: Option<Vec<u8>> = None;
        if let (Some(bytes), Some(first)) = (stashed_thumb, fresh_items.first()) {
            let ct = if bytes.starts_with(b"RIFF") {
                "image/webp"
            } else if bytes.starts_with(b"\xFF\xD8\xFF") {
                "image/jpeg"
            } else if bytes.starts_with(b"\x89PNG") {
                "image/png"
            } else {
                "application/octet-stream"
            };
            notif_thumb_bytes = Some(bytes.clone());
            let cache_key = format!("{}:{}", dev_key, first.path);
            THUMBNAIL_CACHE
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(cache_key, (ct.to_string(), bytes));
        }

        if !fresh_items.is_empty() {
            let prompt = RecentFilesPrompt {
                device_id: device_id.to_string(),
                items: fresh_items.clone(),
                timestamp: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
            };
            store.prompts.push_front(prompt.clone());
            store.prompts.truncate(MAX_RECENT_PROMPTS);
            drop(store);
            debug!(
                "cross_file: recent_files_prompt ({} new item(s), notify={:?}) from {}",
                prompt.items.len(),
                notify_kind,
                device_id
            );
            let payload = json!({
                "event": "recent_files_prompt",
                "data": prompt,
            })
            .to_string();
            registry.broadcast_event(&payload);
            notify_recent_files(
                Arc::clone(registry),
                device_id.to_string(),
                prompt.items,
                notif_thumb_bytes,
            );
        }
    }
    true
}

fn parse_signed_byte_array(v: &Value) -> Option<Vec<u8>> {
    let arr = v.as_array()?;
    if arr.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(arr.len());
    for elem in arr {
        let n = elem.as_i64()?;
        out.push((n as i8) as u8);
    }
    Some(out)
}

fn notify_recent_files(
    registry: Arc<FileShareRegistry>,
    device_id: String,
    items: Vec<RemoteFileItem>,
    thumb_bytes: Option<Vec<u8>>,
) {
    #[cfg(all(target_os = "linux", not(test)))]
    {
        let Some(first) = items.first().cloned() else {
            return;
        };
        let Ok(rt_handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let is_image = super::live_edit::is_image_path_or_mime(&first.path, &first.mime_type);
        let summary = if is_image {
            "New photo on phone".to_string()
        } else {
            "New file on phone".to_string()
        };
        let body = if items.len() == 1 {
            first.name.clone()
        } else {
            format!("{} and {} more", first.name, items.len() - 1)
        };
        let dl_item = RemoteDownloadItem {
            file_path: first.path.clone(),
            file_id: first.file_id.clone(),
            file_uri: first.file_uri.clone(),
            name: first.name.clone(),
            size: first.size,
            is_folder: first.is_dir,
        };
        let _ = std::thread::Builder::new()
            .name("oplus-recent-notify".into())
            .spawn(move || {
                let thumb_path = thumb_bytes
                    .as_deref()
                    .and_then(|b| super::live_edit::save_thumbnail_as_png(b, &first.path));
                let mut notif = notify_rust::Notification::new();
                notif
                    .appname("OPLUS Connect")
                    .summary(&summary)
                    .body(&body)
                    .timeout(notify_rust::Timeout::Milliseconds(10_000));
                if let Some(ref p) = thumb_path {
                    let s = p.to_string_lossy().into_owned();
                    notif.hint(notify_rust::Hint::ImagePath(s.clone()));
                    notif.icon(&s);
                }
                if is_image {
                    notif.action("copy", "Copy");
                }
                notif.action("open", "Open");
                notif.action("download", "Download");

                match notif.show() {
                    Ok(handle) => {
                        handle.wait_for_action(|action| match action {
                            "copy" => {
                                let dev = device_id.clone();
                                let item = dl_item.clone();
                                rt_handle.spawn(async move {
                                    match super::live_edit::copy_image_to_clipboard(&dev, &item)
                                        .await
                                    {
                                        Ok(name) => {
                                            let _ = std::thread::Builder::new()
                                                .name("oplus-copy-notify".into())
                                                .spawn(move || {
                                                    let _ = notify_rust::Notification::new()
                                                        .appname("OPLUS Connect")
                                                        .summary("Copied to clipboard")
                                                        .body(&name)
                                                        .timeout(
                                                            notify_rust::Timeout::Milliseconds(
                                                                3_000,
                                                            ),
                                                        )
                                                        .show();
                                                });
                                        }
                                        Err(err) => {
                                            warn!("recent notify Copy failed: {}", err);
                                        }
                                    }
                                });
                            }
                            "open" => {
                                let reg = Arc::clone(&registry);
                                let dev = device_id.clone();
                                let item = dl_item.clone();
                                rt_handle.spawn(async move {
                                    if let Err(err) =
                                        super::live_edit::open_for_live_edit(reg, dev, item).await
                                    {
                                        warn!("recent notify Open failed: {}", err);
                                    }
                                });
                            }
                            "download" => {
                                let reg = Arc::clone(&registry);
                                let dev = device_id.clone();
                                let item = dl_item.clone();
                                rt_handle.spawn(async move {
                                    if let Err(err) =
                                        start_remote_download(reg, dev, vec![item]).await
                                    {
                                        warn!("recent notify Download failed: {}", err);
                                    }
                                });
                            }
                            _ => {}
                        });
                    }
                    Err(err) => {
                        warn!("desktop recent-file notification failed: {}", err);
                    }
                }
            });
    }
    #[cfg(any(not(target_os = "linux"), test))]
    {
        let _ = (registry, device_id, items, thumb_bytes);
    }
}

fn preview_json(v: &Value, max_len: usize) -> String {
    let s = v.to_string();
    if s.len() <= max_len {
        s
    } else {
        let mut end = max_len;
        while !s.is_char_boundary(end) && end > 0 {
            end -= 1;
        }
        format!("{}…({}B)", &s[..end], s.len())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowseRequest {
    pub device_id: String,
    /// `"path"`, `"category"`, `"albums"`, `"album_items"`, `"search"`, `"root"`, `"permissions"`
    pub mode: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub category: Option<i64>,
    #[serde(default)]
    pub pkg_name: Option<String>,
    #[serde(default)]
    pub bucket_key: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub is_album: bool,
    #[serde(default = "default_page_no")]
    pub page_no: u32,
    #[serde(default = "default_page_size")]
    pub page_size: u32,
}

fn default_page_no() -> u32 {
    1
}

fn default_page_size() -> u32 {
    80
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteFileItem {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub file_id: String,
    #[serde(default)]
    pub file_uri: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub is_dir: bool,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub modified_ms: u64,
    /// For album entries: bucket key to query `album.set`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket_key: Option<String>,
    /// For album entries: item count inside the album.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_count: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowseResponse {
    pub items: Vec<RemoteFileItem>,
    pub total: u64,
    pub status_code: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_result: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteDownloadItem {
    pub file_path: String,
    #[serde(default)]
    pub file_id: String,
    #[serde(default)]
    pub file_uri: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub is_folder: bool,
}

/// Sends one JSON-RPC request over the device's `app:oshare.win.agent` channel
/// and waits for the matching `sessionId` response.
pub async fn rpc_call_with_timeout(
    device_id: &str,
    api: &str,
    mut body: Value,
    timeout: Duration,
) -> Result<Value, String> {
    let key = device_id.to_ascii_lowercase();
    let win_tx = {
        let guard = LINKS.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .get(&key)
            .map(|l| l.win_tx.clone())
            .ok_or_else(|| format!("File channel not ready for device {device_id}"))?
    };

    let session_id = uuid::Uuid::new_v4().to_string();
    if let Some(obj) = body.as_object_mut() {
        obj.entry("deviceId".to_string())
            .or_insert_with(|| Value::String(device_id.to_string()));
    }

    let req_val = json!({
        "api": api,
        "sessionId": session_id,
        "deviceId": device_id,
        "header": {
            "clientVersion": "1.0.0",
            "apilevel": "1",
        },
        "body": body,
    });
    let payload = req_val.to_string();

    let (tx, rx) = oneshot::channel();
    PENDING_RPC
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(session_id.clone(), tx);

    debug!(
        "cross_file: rpc -> {} session={} req={}",
        api,
        session_id,
        preview_json(&req_val, 320)
    );

    if win_tx.send(payload).is_err() {
        PENDING_RPC
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&session_id);
        return Err("File channel closed while sending request".to_string());
    }

    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(resp)) => {
            let code = response_status_code(&resp);
            if code != 200 && code != 0 {
                warn!(
                    "cross_file: rpc <- {} session={} code={} raw={}",
                    api,
                    session_id,
                    code,
                    preview_json(&resp, 400)
                );
            } else {
                debug!(
                    "cross_file: rpc <- {} session={} code={} raw={}",
                    api,
                    session_id,
                    code,
                    preview_json(&resp, 320)
                );
            }
            Ok(resp)
        }
        Ok(Err(_)) => Err("File channel dropped before response".to_string()),
        Err(_) => {
            PENDING_RPC
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&session_id);
            warn!(
                "cross_file: rpc timeout {} session={} after {}s",
                api,
                session_id,
                timeout.as_secs()
            );
            Err(format!("Request {api} timed out after {}s", timeout.as_secs()))
        }
    }
}

pub async fn rpc_call(device_id: &str, api: &str, body: Value) -> Result<Value, String> {
    rpc_call_with_timeout(device_id, api, body, RPC_TIMEOUT).await
}

fn response_status_code(resp: &Value) -> i64 {
    if let Some(code) = resp.get("statusCode").and_then(Value::as_i64)
        && code != 0
        && code != 200
    {
        return code;
    }
    resp.pointer("/result/code")
        .and_then(Value::as_i64)
        .unwrap_or(200)
}

/// Normalizes heterogeneous OPPO File Manager / Gallery JSON rows into `RemoteFileItem`.
pub fn parse_browse_response(resp: &Value, is_albums: bool) -> BrowseResponse {
    let status_code = response_status_code(resp);
    let data = resp
        .pointer("/result/data")
        .or_else(|| resp.get("result"))
        .unwrap_or(&Value::Null);

    let total = data.get("total").and_then(Value::as_u64).unwrap_or(0);

    // Handle all known ColorOS/O+ Connect list container shapes:
    // - result.data.result: [...]
    // - result.data.list / albums / buckets / items: [...]
    // - result.data: [...] (direct array, common for album.list / file.root)
    // - result.result: "[...]" (stringified JSON array)
    let mut parsed_string_arr: Option<Value> = None;
    let list_val = data
        .get("result")
        .or_else(|| data.get("list"))
        .or_else(|| data.get("albums"))
        .or_else(|| data.get("buckets"))
        .or_else(|| data.get("items"))
        .or_else(|| data.as_array().map(|_| data))
        .or_else(|| {
            if let Some(s) = data.as_str() {
                parsed_string_arr = serde_json::from_str::<Value>(s).ok();
                parsed_string_arr.as_ref()
            } else {
                None
            }
        });

    let mut items = Vec::new();
    if let Some(arr) = list_val.and_then(Value::as_array) {
        for entry in arr {
            if let Some(item) = parse_item(entry, is_albums)
                && !should_filter_item(&item, is_albums)
            {
                items.push(item);
            }
        }
    } else if let Some(obj) = list_val.and_then(Value::as_object) {
        // Some search / album APIs return { "<bucket>": [ ... ] }
        for val in obj.values() {
            if let Some(arr) = val.as_array() {
                for entry in arr {
                    if let Some(item) = parse_item(entry, is_albums)
                        && !should_filter_item(&item, is_albums)
                    {
                        items.push(item);
                    }
                }
            }
        }
    }

    let total = if total == 0 { items.len() as u64 } else { total };
    BrowseResponse {
        items,
        total,
        status_code,
        raw_result: None,
    }
}

/// Filters out ColorOS blocked virtual paths (`dfs`/`odfs`), dotfiles, and
/// ColorOS Camera internal empty UUID subdirectories (LivePhoto/motion cache).
fn should_filter_item(item: &RemoteFileItem, is_albums: bool) -> bool {
    let norm = item.path.replace('\\', "/");
    let lower = norm.to_ascii_lowercase();
    if lower.starts_with("/storage/emulated/0/dfs")
        || lower.starts_with("/storage/emulated/0/odfs")
        || lower.starts_with("/storage/6f646673-")
    {
        return true;
    }
    if item.name.starts_with('.') {
        return true;
    }
    // Filter ColorOS Camera empty UUID temp folders like `0CCBCA73_B1DD76DA-C1C1-460D-9307-0C18EE8F02FB`
    if !is_albums && item.is_dir && item.item_count == Some(0) && is_uuid_temp_name(&item.name) {
        return true;
    }
    false
}

fn is_uuid_temp_name(name: &str) -> bool {
    if name.len() < 32 {
        return false;
    }
    let hex_or_sep = name
        .bytes()
        .all(|b| b.is_ascii_hexdigit() || b == b'-' || b == b'_');
    let hyphens = name.bytes().filter(|&b| b == b'-').count();
    hex_or_sep && hyphens >= 4
}

fn parse_item(v: &Value, is_albums: bool) -> Option<RemoteFileItem> {
    let obj = v.as_object()?;
    let path = obj
        .get("filePath")
        .or_else(|| obj.get("path"))
        .or_else(|| obj.get("coverPath"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let bucket_key = obj
        .get("bucketKey")
        .or_else(|| obj.get("key"))
        .or_else(|| obj.get("bucketId"))
        .and_then(|val| match val {
            Value::String(s) if !s.is_empty() => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        });

    let name = obj
        .get("fileName")
        .or_else(|| obj.get("name"))
        .or_else(|| obj.get("albumName"))
        .or_else(|| obj.get("bucketName"))
        .or_else(|| obj.get("title"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            path.rsplit('/')
                .find(|seg| !seg.is_empty())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_default();

    if name.is_empty() && path.is_empty() && bucket_key.is_none() {
        return None;
    }

    let file_id = obj
        .get("fileId")
        .or_else(|| obj.get("id"))
        .and_then(|val| match val {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .unwrap_or_default();

    let file_uri = obj
        .get("fileUri")
        .or_else(|| obj.get("uri"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let size = obj
        .get("size")
        .or_else(|| obj.get("fileSize"))
        .or_else(|| obj.get("totalSize"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let file_type = obj.get("fileType").and_then(Value::as_str).unwrap_or("");
    let is_dir = is_albums
        || obj.get("isFolder").and_then(Value::as_bool).unwrap_or(false)
        || obj.get("isfolder").and_then(Value::as_bool).unwrap_or(false)
        || obj.get("isDir").and_then(Value::as_bool).unwrap_or(false)
        || obj.get("isDirectory").and_then(Value::as_bool).unwrap_or(false)
        || file_type.eq_ignore_ascii_case("folder")
        || file_type.eq_ignore_ascii_case("dir")
        || file_type.eq_ignore_ascii_case("files");

    let mime_type = obj
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let modified_ms = obj
        .get("uptStamp")
        .or_else(|| obj.get("modifyTime"))
        .or_else(|| obj.get("lastModified"))
        .or_else(|| obj.get("dateModified"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let item_count = obj
        .get("count")
        .or_else(|| obj.get("folderItem"))
        .or_else(|| obj.get("fileCount"))
        .or_else(|| obj.get("itemCount"))
        .and_then(Value::as_u64);

    Some(RemoteFileItem {
        name,
        path,
        file_id,
        file_uri,
        size,
        is_dir,
        mime_type,
        modified_ms,
        bucket_key,
        item_count,
    })
}

pub async fn handle_browse(req: BrowseRequest) -> Result<BrowseResponse, String> {
    let page_no = req.page_no.max(1);
    let page_size = req.page_size.clamp(1, 500);

    match req.mode.as_str() {
        "root" => {
            let resp = rpc_call(&req.device_id, "file.root", json!({})).await?;
            let mut parsed = parse_browse_response(&resp, false);
            parsed.raw_result = Some(resp);
            Ok(parsed)
        }
        "permissions" => {
            let resp = rpc_call(
                &req.device_id,
                "app.permissions",
                json!({ "type": 1, "permissions": 0 }),
            )
            .await?;
            Ok(BrowseResponse {
                items: Vec::new(),
                total: 0,
                status_code: response_status_code(&resp),
                raw_result: Some(resp),
            })
        }
        "path" => {
            // Official macOS O+ Connect (`utils/index.js:1435`):
            // Storage (`file.path.list`) MUST send `pageName: "sn"` and `sortOrder: 0`
            // (sending `sortOrder: 1` causes ColorOS to return status 109).
            let file_path = req.path.unwrap_or_default();
            let resp = rpc_call(
                &req.device_id,
                "file.path.list",
                json!({
                    "pageNo": page_no,
                    "pageSize": page_size,
                    "pageName": "sn",
                    "sortOrder": 0,
                    "filePath": file_path,
                    "needThumbnail": false,
                }),
            )
            .await?;
            Ok(parse_browse_response(&resp, false))
        }
        "category" => {
            let category_id = req.category.unwrap_or(2048);
            // Official macOS O+ Connect (`utils/index.js:1425-1449`):
            // Categories use `categoryId` + `sortOrder: 9` (newest first; 99 for trash 1001).
            let sort_order = if category_id == 1001 { 99 } else { 9 };
            let mut body = json!({
                "pageNo": page_no,
                "pageSize": page_size,
                "sortOrder": sort_order,
                "categoryId": category_id,
                "needThumbnail": false,
            });
            if let Some(pkg) = req.pkg_name.filter(|s| !s.is_empty())
                && let Some(obj) = body.as_object_mut()
            {
                obj.insert("pkgName".to_string(), Value::String(pkg));
            }
            let resp = rpc_call(&req.device_id, "file.category.query", body).await?;
            Ok(parse_browse_response(&resp, false))
        }
        "albums" => {
            // Official macOS O+ Connect loads the Album grid via `file.category.query`
            // with `categoryId: 1` and `sortOrder: 9` (see `atlasPath.js` & `utils/index.js:1425`).
            let resp = rpc_call(
                &req.device_id,
                "file.category.query",
                json!({
                    "pageNo": page_no,
                    "pageSize": page_size,
                    "sortOrder": 9,
                    "categoryId": 1,
                    "needThumbnail": false,
                }),
            )
            .await?;
            let mut parsed = parse_browse_response(&resp, true);
            if parsed.items.is_empty() {
                debug!(
                    "cross_file: albums (categoryId=1) returned 0 items; raw={}",
                    preview_json(&resp, 600)
                );
                if let Ok(fb_resp) = rpc_call(
                    &req.device_id,
                    "album.list",
                    json!({
                        "pageNo": page_no,
                        "pageSize": page_size,
                        "sortOrder": 0,
                        "needThumbnail": false,
                    }),
                )
                .await
                {
                    let fb_parsed = parse_browse_response(&fb_resp, true);
                    if !fb_parsed.items.is_empty() {
                        parsed = fb_parsed;
                    } else {
                        debug!(
                            "cross_file: albums fallback album.list also returned 0 items; raw={}",
                            preview_json(&fb_resp, 600)
                        );
                    }
                }
            } else if parsed.items.iter().all(|it| it.bucket_key.is_none()) {
                // ROM returned flat images for categoryId=1; group by parent directory into albums
                // so the Albums tab always shows clean album cards with cover thumbnails.
                parsed = group_images_into_albums(parsed);
            }
            Ok(parsed)
        }
        "album_items" => {
            let bucket_key = req
                .bucket_key
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Missing bucket_key for album_items".to_string())?;
            let resp = rpc_call(
                &req.device_id,
                "album.set",
                json!({
                    "bucketKey": bucket_key,
                    "pageNo": page_no,
                    "pageSize": page_size,
                    "needThumbnail": false,
                }),
            )
            .await?;
            let parsed = parse_browse_response(&resp, false);
            if parsed.items.is_empty() {
                debug!(
                    "cross_file: album.set bucketKey={:?} returned 0 items; raw={}",
                    bucket_key,
                    preview_json(&resp, 500)
                );
                // Fallback: resolve bucket_key as a directory under /storage/emulated/0
                let folder_path = if bucket_key.starts_with("/storage/emulated/0") {
                    bucket_key.trim_end_matches('/').to_string()
                } else {
                    format!(
                        "/storage/emulated/0/{}",
                        bucket_key.trim_matches('/')
                    )
                };
                if let Ok(path_resp) = rpc_call(
                    &req.device_id,
                    "file.path.list",
                    json!({
                        "pageNo": page_no,
                        "pageSize": page_size,
                        "pageName": "sn",
                        "sortOrder": 0,
                        "filePath": folder_path,
                        "needThumbnail": false,
                    }),
                )
                .await
                {
                    let fb = parse_browse_response(&path_resp, false);
                    if !fb.items.is_empty() {
                        return Ok(fb);
                    }
                }
            }
            Ok(parsed)
        }
        "search" => {
            let keyword = req
                .query
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Search query must not be empty".to_string())?;
            let primary_api = if req.is_album {
                "album.search"
            } else {
                "media.file.search"
            };
            let fallback_api = if req.is_album {
                "dmp.gallery.search"
            } else {
                "dmp.file.search"
            };
            let body = json!({
                "keyword": keyword,
                "keyWord": keyword,
                "query": keyword,
                "pageNo": page_no,
                "pageSize": page_size,
                "needThumbnail": false,
            });
            let resp = rpc_call(&req.device_id, primary_api, body.clone()).await?;
            let parsed = parse_browse_response(&resp, false);
            if parsed.status_code != 200
                && parsed.items.is_empty()
                && let Ok(fb_resp) = rpc_call(&req.device_id, fallback_api, body).await
            {
                return Ok(parse_browse_response(&fb_resp, false));
            }
            Ok(parsed)
        }
        other => Err(format!("Unsupported browse mode: {other}")),
    }
}

/// Groups a flat list of remote images by parent directory into album cards
/// when a ROM returns individual images instead of album buckets for `categoryId: 1`.
fn group_images_into_albums(parsed: BrowseResponse) -> BrowseResponse {
    let mut order: Vec<String> = Vec::new();
    let mut buckets: HashMap<String, (RemoteFileItem, u64)> = HashMap::new();
    for item in parsed.items {
        let dir = match item.path.rfind('/') {
            Some(idx) if idx > 0 => item.path[..idx].to_string(),
            _ => "/storage/emulated/0".to_string(),
        };
        if let Some((_, count)) = buckets.get_mut(&dir) {
            *count += 1;
        } else {
            let rel_key = dir
                .strip_prefix("/storage/emulated/0/")
                .unwrap_or(&dir)
                .trim_matches('/')
                .to_string();
            let album_name = dir
                .rsplit('/')
                .find(|s| !s.is_empty())
                .unwrap_or("Album")
                .to_string();
            let cover = RemoteFileItem {
                name: album_name,
                // Keep cover image path & file_id so thumbnail preview renders the album cover!
                path: item.path.clone(),
                file_id: item.file_id.clone(),
                file_uri: item.file_uri.clone(),
                size: 0,
                is_dir: true,
                mime_type: "image/jpeg".to_string(),
                modified_ms: item.modified_ms,
                bucket_key: Some(if rel_key.is_empty() { dir.clone() } else { rel_key }),
                item_count: Some(1),
            };
            order.push(dir.clone());
            buckets.insert(dir, (cover, 1));
        }
    }
    let items: Vec<RemoteFileItem> = order
        .into_iter()
        .filter_map(|k| {
            buckets.remove(&k).map(|(mut album, count)| {
                album.item_count = Some(count);
                album
            })
        })
        .collect();
    let total = items.len() as u64;
    BrowseResponse {
        items,
        total,
        status_code: parsed.status_code,
        raw_result: None,
    }
}

/// Encodes a phone file path for `GET /thumbnail?id=...&path=...` matching
/// macOS `util/fileOperation.js: utf8_to_b64` which strips the leading `/`
/// (`s.slice(1)`) before standard Base64 encoding.
pub(crate) fn encode_thumbnail_path(file_path: &str) -> String {
    let trimmed = file_path.strip_prefix('/').unwrap_or(file_path);
    base64::engine::general_purpose::STANDARD.encode(trimmed.as_bytes())
}

/// Fetches a thumbnail from the phone's mTLS HTTPS server (`GET /thumbnail?id=...&path=<b64>`),
/// backed by an in-memory bounded cache and concurrency limiter.
pub async fn fetch_thumbnail(
    device_id: &str,
    file_id: Option<&str>,
    file_path: &str,
) -> Result<(String, Vec<u8>), String> {
    if file_path.trim().is_empty() {
        return Err("Thumbnail file_path must not be empty".to_string());
    }
    let cache_key = format!("{}:{}", device_id.to_ascii_lowercase(), file_path);
    if let Some(hit) = THUMBNAIL_CACHE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&cache_key)
    {
        return Ok(hit);
    }

    let _permit = THUMBNAIL_SEMAPHORE
        .acquire()
        .await
        .map_err(|_| "Thumbnail limiter closed".to_string())?;

    // Re-check cache after acquiring semaphore in case another task just populated it.
    if let Some(hit) = THUMBNAIL_CACHE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&cache_key)
    {
        return Ok(hit);
    }

    let identity = get_identity(device_id)
        .ok_or_else(|| format!("Phone HTTPS identity not ready for {device_id}"))?;
    if identity.port == 0 || identity.ip.is_empty() {
        return Err("Phone HTTPS server address unavailable".to_string());
    }
    let id_param = file_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("thum");
    let b64_path = encode_thumbnail_path(file_path);
    let req_path = format!("/thumbnail?id={id_param}&path={b64_path}");
    let log_sample = THUMBNAIL_DEBUG_LOGS.fetch_add(1, Ordering::Relaxed) < 5;
    if log_sample {
        debug!(
            "cross_file: thumbnail[sample] GET https://{}:{}{} (Host: localhost, file={})",
            identity.ip, identity.port, req_path, file_path
        );
    }
    let res = https_get_bytes_with_type(&identity, &identity.ip, identity.port, &req_path)
        .await
        .map_err(|err| {
            if log_sample {
                warn!(
                    "cross_file: thumbnail[sample] failed for {} ({}:{}): {}",
                    file_path, identity.ip, identity.port, err
                );
            }
            err
        })?;
    if log_sample {
        debug!(
            "cross_file: thumbnail[sample] OK 200 content_type={} bytes={} file={}",
            res.0,
            res.1.len(),
            file_path
        );
    }
    THUMBNAIL_CACHE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(cache_key, res.clone());
    Ok(res)
}

/// Initiates a PC-requested download of one or more remote phone files/folders
/// over the phone's mTLS OShare WebSocket + HTTPS `/download` endpoint.
pub async fn start_remote_download(
    registry: Arc<FileShareRegistry>,
    device_id: String,
    items: Vec<RemoteDownloadItem>,
) -> Result<String, String> {
    if items.is_empty() || items.len() > MAX_DOWNLOAD_ITEMS {
        return Err(format!(
            "Download item count must be between 1 and {MAX_DOWNLOAD_ITEMS}"
        ));
    }
    let identity = get_identity(&device_id)
        .ok_or_else(|| format!("Phone OShare identity not ready for {device_id}"))?;
    if identity.port == 0 || identity.ip.is_empty() {
        return Err("Phone OShare server address unavailable".to_string());
    }

    let dir = registry.download_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("cannot create download dir {}: {e}", dir.display()))?;

    let task_id = format!("dl-{}", uuid::Uuid::new_v4());
    let remote_task_id = uuid::Uuid::new_v4().to_string();
    let names: Vec<String> = items
        .iter()
        .map(|it| {
            if !it.name.is_empty() {
                it.name.clone()
            } else {
                it.file_path
                    .rsplit('/')
                    .next()
                    .unwrap_or("file")
                    .to_string()
            }
        })
        .collect();
    let total_bytes: u64 = items.iter().map(|it| it.size).sum();

    let mut record = FileTransferRecord::new(
        task_id.clone(),
        device_id.clone(),
        "incoming",
        "receiving",
        names,
        total_bytes,
        Some(dir.display().to_string()),
    );
    record.remote_task_id = Some(remote_task_id.clone());
    registry.record_update(record.clone());

    let task_id_ret = task_id.clone();
    tokio::spawn(async move {
        let result = run_remote_download(
            &registry,
            &device_id,
            &identity,
            &remote_task_id,
            &items,
            &dir,
            &mut record,
        )
        .await;
        if let Err(err) = result {
            warn!("cross_file: remote download {} failed: {}", task_id, err);
            record.state = "failed".to_string();
            record.error = Some(err);
            registry.record_update(record);
        }
    });

    Ok(task_id_ret)
}

/// Builds the `files` array for `action:2:downloadRequest` matching
/// `libOshareLib.dylib`'s `DownloadFile.CodingKeys` (`filePath`, `fileId`, optional `fileUri`).
fn build_download_files_payload(items: &[RemoteDownloadItem]) -> Vec<Value> {
    items
        .iter()
        .map(|it| {
            let fid = if it.file_id.trim().is_empty() {
                uuid::Uuid::new_v4().to_string()
            } else {
                it.file_id.clone()
            };
            let mut obj = json!({
                "filePath": it.file_path,
                "fileId": fid,
            });
            if !it.file_uri.trim().is_empty()
                && let Some(map) = obj.as_object_mut()
            {
                map.insert("fileUri".to_string(), Value::String(it.file_uri.clone()));
            }
            obj
        })
        .collect()
}

/// Asks the phone to start/expose its OShare WebSocket server (`websocket.request`
/// `method: "clientstart"`). Official macOS O+ Connect receives the phone's ephemeral
/// download port via an unsolicited `websocket.request { method: "serverstart", ip, port }`
/// push (which we intercept via `register_serverstart_waiter` so `receive.rs` doesn't
/// compete for it), or via the `clientstart` RPC response itself.
async fn negotiate_download_endpoint(
    device_id: &str,
    identity: &super::tls::OshareIdentity,
) -> (String, u16) {
    let mut waiter = register_serverstart_waiter(device_id);
    debug!(
        "cross_file: download[1/4] sending websocket.request method=clientstart device={} (identity={}:{})",
        device_id, identity.ip, identity.port
    );

    let rpc_fut = rpc_call_with_timeout(
        device_id,
        "websocket.request",
        json!({ "method": "clientstart" }),
        CLIENTSTART_TIMEOUT,
    );
    tokio::pin!(rpc_fut);

    let deadline = tokio::time::sleep(CLIENTSTART_TIMEOUT);
    tokio::pin!(deadline);

    let mut rpc_done = false;
    loop {
        tokio::select! {
            res = waiter.receiver_mut() => {
                match res {
                    Ok((ip, port)) if !ip.is_empty() && port > 0 => {
                        info!(
                            "cross_file: download[1/4] serverstart negotiated {}:{} (identity={}:{})",
                            ip, port, identity.ip, identity.port
                        );
                        return (ip, port);
                    }
                    _ => break,
                }
            }
            rpc_res = &mut rpc_fut, if !rpc_done => {
                rpc_done = true;
                match rpc_res {
                    Ok(resp) => {
                        debug!(
                            "cross_file: download[1/4] clientstart rpc reply: {}",
                            preview_json(&resp, 300)
                        );
                        let port = resp
                            .pointer("/result/port")
                            .or_else(|| resp.pointer("/result/data/port"))
                            .or_else(|| resp.pointer("/body/port"))
                            .and_then(Value::as_u64)
                            .map(|p| p as u16)
                            .filter(|&p| p > 0);
                        if let Some(port) = port {
                            let ip = resp
                                .pointer("/result/ip")
                                .or_else(|| resp.pointer("/result/data/ip"))
                                .or_else(|| resp.pointer("/body/ip"))
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .unwrap_or(&identity.ip)
                                .to_string();
                            info!(
                                "cross_file: download[1/4] clientstart rpc negotiated {}:{}",
                                ip, port
                            );
                            return (ip, port);
                        }
                        // RPC acked without port; keep waiting for pushed `serverstart` until deadline.
                    }
                    Err(err) => {
                        debug!(
                            "cross_file: download[1/4] clientstart rpc returned err ({}); still waiting for serverstart",
                            err
                        );
                    }
                }
            }
            _ = &mut deadline => {
                break;
            }
        }
    }

    warn!(
        "cross_file: download[1/4] no serverstart/port within {:?}; falling back to identity {}:{}",
        CLIENTSTART_TIMEOUT, identity.ip, identity.port
    );
    (identity.ip.clone(), identity.port)
}

async fn run_remote_download(
    registry: &Arc<FileShareRegistry>,
    device_id: &str,
    identity: &super::tls::OshareIdentity,
    remote_task_id: &str,
    items: &[RemoteDownloadItem],
    dir: &Path,
    record: &mut FileTransferRecord,
) -> Result<(), String> {
    let (ip, port) = negotiate_download_endpoint(device_id, identity).await;

    debug!(
        "cross_file: download[2/4] connecting mTLS WebSocket wss://{}:{}/websocket (task={})",
        ip, port, remote_task_id
    );
    let stream = connect_tls(identity, &ip, port, false).await?;
    let mut ws = tokio::time::timeout(
        WS_CONNECT_TIMEOUT,
        WsStream::connect_client(stream, &format!("{ip}:{port}"), "/websocket"),
    )
    .await
    .map_err(|_| format!("Timed out upgrading WebSocket at {ip}:{port}"))?
    .map_err(|e| format!("WebSocket upgrade failed at {ip}:{port}: {e}"))?;

    // 1. Version negotiation (exact payload matching receive.rs & libOshareLib)
    let ver = Envelope::new(
        EnvelopeKind::Action,
        0,
        TaskName::VersionNegotiation,
        json!({
            "version": version::DEFAULT_DEVICE,
            "protocolVersion": version::LOCAL,
        }),
    );
    let ver_wire = ver.encode();
    debug!("cross_file: download[2/4] ws -> {}", ver_wire);
    tokio::time::timeout(WS_WRITE_TIMEOUT, ws.send_text(&ver_wire))
        .await
        .map_err(|_| "Timed out sending versionNegotiation".to_string())?
        .map_err(|e| format!("send versionNegotiation failed: {e}"))?;

    // 2. Send downloadRequest using official DownloadFile CodingKeys and channel id `2`
    let files_json = build_download_files_payload(items);
    let sender_id = format!("{}i1Tx", crate::net_utils::pdid());
    let sender_name = crate::net_utils::hostname();
    // Verified in libOshareLib.dylib (`ClientWebSocketHandler.swift`):
    // downloadRequest MUST use channel/action id `2` (`action:2:downloadRequest?...`),
    // and the phone responds with `ack:2:downloadRequest?...`.
    let req = Envelope::new(
        EnvelopeKind::Action,
        2,
        TaskName::DownloadRequest,
        json!({
            "taskId": remote_task_id,
            "senderId": sender_id,
            "senderName": sender_name,
            "files": files_json,
        }),
    );
    let req_wire = req.encode();
    debug!("cross_file: download[2/4] ws -> {}", req_wire);
    tokio::time::timeout(WS_WRITE_TIMEOUT, ws.send_text(&req_wire))
        .await
        .map_err(|_| "Timed out sending downloadRequest".to_string())?
        .map_err(|e| format!("send downloadRequest failed: {e}"))?;

    // 3. Wait for phone ack / file list response (handling interleaved versionNegotiation & /bigmessage)
    let mut resolved_files: Vec<(String, String)> = Vec::new();
    let mut effective_task_id = remote_task_id.to_string();
    let deadline = Instant::now() + DOWNLOAD_ACK_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            warn!(
                "cross_file: download[2/4] ack timeout for task={} endpoint={}:{}",
                remote_task_id, ip, port
            );
            return Err("Timed out waiting for phone download ack".to_string());
        }
        let msg = tokio::time::timeout(remaining, ws.recv())
            .await
            .map_err(|_| {
                warn!(
                    "cross_file: download[2/4] ack timeout waiting for ws.recv task={} endpoint={}:{}",
                    remote_task_id, ip, port
                );
                "Timed out waiting for phone download ack".to_string()
            })?
            .map_err(|e| format!("WebSocket read failed: {e}"))?;
        let Some(msg) = msg else {
            debug!("cross_file: download[2/4] ws <- EOF");
            break;
        };
        match msg {
            WsMessage::Ping(p) => {
                debug!("cross_file: download[2/4] ws <- Ping ({}B)", p.len());
                let _ = tokio::time::timeout(WS_WRITE_TIMEOUT, ws.send_pong(&p)).await;
            }
            WsMessage::Pong(p) => {
                debug!("cross_file: download[2/4] ws <- Pong ({}B)", p.len());
            }
            WsMessage::Binary(b) => {
                debug!(
                    "cross_file: download[2/4] ws <- Binary ({}B): {}",
                    b.len(),
                    String::from_utf8_lossy(&b[..b.len().min(300)])
                );
            }
            WsMessage::Close => {
                debug!("cross_file: download[2/4] ws <- Close");
                break;
            }
            WsMessage::Text(text) => {
                debug!("cross_file: download[2/4] ws <- {}", text);
                let Ok(env) = Envelope::parse(&text) else {
                    warn!("cross_file: download[2/4] ws <- unparsed frame: {}", text);
                    continue;
                };
                match (env.kind, env.task) {
                    (EnvelopeKind::Action, TaskName::VersionNegotiation) => {
                        let ack = Envelope::new(
                            EnvelopeKind::Ack,
                            env.id,
                            TaskName::VersionNegotiation,
                            json!({
                                "version": version::DEFAULT_DEVICE,
                                "protocolVersion": version::LOCAL,
                            }),
                        );
                        let ack_wire = ack.encode();
                        debug!("cross_file: download[2/4] ws -> {}", ack_wire);
                        let _ = tokio::time::timeout(WS_WRITE_TIMEOUT, ws.send_text(&ack_wire)).await;
                    }
                    (EnvelopeKind::Ack, TaskName::VersionNegotiation) => {
                        // Phone acknowledged our versionNegotiation; keep waiting for downloadRequest ack.
                    }
                    (EnvelopeKind::Ack, TaskName::DownloadRequest) => {
                        if let Some(tid) = env.body["taskId"].as_str().filter(|s| !s.is_empty()) {
                            effective_task_id = tid.to_string();
                        }
                        if env.body["isMessageSend"] == "true" {
                            let mid = env.body["messageId"].as_str().unwrap_or_default();
                            let enc_task =
                                utf8_percent_encode(&effective_task_id, NON_ALPHANUMERIC);
                            let enc_mid = utf8_percent_encode(mid, NON_ALPHANUMERIC);
                            let bm_path =
                                format!("/bigmessage?taskId={enc_task}&messageId={enc_mid}");
                            debug!(
                                "cross_file: download[2/4] fetching GET https://{}:{}{} (Host: localhost)",
                                ip, port, bm_path
                            );
                            let (ct, body) =
                                https_get_bytes_with_type(identity, &ip, port, &bm_path).await?;
                            debug!(
                                "cross_file: download[2/4] /bigmessage OK ct={} bytes={} preview={}",
                                ct,
                                body.len(),
                                String::from_utf8_lossy(&body[..body.len().min(300)])
                            );
                            let info: DownloadFileInfo = serde_json::from_slice(&body)
                                .map_err(|e| format!("malformed /bigmessage download ack: {e}"))?;
                            if !info.task_id.is_empty() {
                                effective_task_id = info.task_id;
                            }
                            for f in info.files {
                                if !f.is_folder {
                                    resolved_files.push((f.file_id, f.name));
                                }
                            }
                        } else if let Ok(info) =
                            serde_json::from_value::<DownloadFileInfo>(env.body.clone())
                            && !info.files.is_empty()
                        {
                            if !info.task_id.is_empty() {
                                effective_task_id = info.task_id;
                            }
                            for f in info.files {
                                if !f.is_folder {
                                    resolved_files.push((f.file_id, f.name));
                                }
                            }
                        } else if let Some(arr) = env.body.get("files").and_then(Value::as_array) {
                            for f in arr {
                                let fid = f["fileId"].as_str().unwrap_or_default().to_string();
                                let name = f["name"]
                                    .as_str()
                                    .or_else(|| f["fileName"].as_str())
                                    .unwrap_or_default()
                                    .to_string();
                                if !fid.is_empty() {
                                    resolved_files.push((fid, name));
                                }
                            }
                        }
                        break;
                    }
                    (EnvelopeKind::Action, TaskName::DownloadRequest | TaskName::SendRequest) => {
                        let task_id = env.body["taskId"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or(remote_task_id)
                            .to_string();
                        effective_task_id = task_id.clone();
                        let ack = Envelope::new(
                            EnvelopeKind::Ack,
                            env.id,
                            env.task,
                            json!({ "taskId": task_id }),
                        );
                        let ack_wire = ack.encode();
                        debug!("cross_file: download[2/4] ws -> {}", ack_wire);
                        let _ = tokio::time::timeout(WS_WRITE_TIMEOUT, ws.send_text(&ack_wire)).await;

                        let info: DownloadFileInfo = if env.body["isMessageSend"] == "true" {
                            let mid = env.body["messageId"].as_str().unwrap_or_default();
                            let enc_task = utf8_percent_encode(&task_id, NON_ALPHANUMERIC);
                            let enc_mid = utf8_percent_encode(mid, NON_ALPHANUMERIC);
                            let bm_path =
                                format!("/bigmessage?taskId={enc_task}&messageId={enc_mid}");
                            debug!(
                                "cross_file: download[2/4] fetching GET https://{}:{}{} (Host: localhost)",
                                ip, port, bm_path
                            );
                            let (_, body) =
                                https_get_bytes_with_type(identity, &ip, port, &bm_path).await?;
                            serde_json::from_slice(&body)
                                .map_err(|e| format!("malformed /bigmessage offer: {e}"))?
                        } else {
                            serde_json::from_value(env.body.clone())
                                .map_err(|e| format!("malformed offer body: {e}"))?
                        };
                        if !info.task_id.is_empty() {
                            effective_task_id = info.task_id;
                        }
                        for f in info.files {
                            if !f.is_folder {
                                resolved_files.push((f.file_id, f.name));
                            }
                        }
                        break;
                    }
                    (EnvelopeKind::Action, TaskName::Status) => {
                        let code = env.body["type"].as_i64().unwrap_or(0);
                        if code == Status::Failure.code() as i64
                            || code == Status::Cancel.code() as i64
                        {
                            let reason = env.body["reason"].as_str().unwrap_or("rejected");
                            return Err(format!("Phone rejected download (status {code}: {reason})"));
                        }
                    }
                    other => {
                        debug!("cross_file: download[2/4] ws <- unhandled envelope {:?}", other);
                    }
                }
            }
        }
    }

    // Fallback to requested IDs/names if phone ack omitted the file array
    if resolved_files.is_empty() {
        for (idx, it) in items.iter().enumerate() {
            let fid = if it.file_id.is_empty() {
                format!("f{idx}")
            } else {
                it.file_id.clone()
            };
            let name = if !it.name.is_empty() {
                it.name.clone()
            } else {
                it.file_path
                    .rsplit('/')
                    .next()
                    .unwrap_or("file")
                    .to_string()
            };
            resolved_files.push((fid, name));
        }
    }

    // 4. Download each file via mTLS HTTPS GET /download?taskId=...&fileId=...
    let mut received = 0u64;
    let mut saved_names = Vec::new();
    let mut last_emit = Instant::now();
    let encoded_task = utf8_percent_encode(&effective_task_id, NON_ALPHANUMERIC).to_string();

    for (file_id, name) in &resolved_files {
        let encoded_id = utf8_percent_encode(file_id, NON_ALPHANUMERIC).to_string();
        let req_path = format!("/download?taskId={encoded_task}&fileId={encoded_id}");
        let part = dir.join(format!(".dl-{}.part", uuid::Uuid::new_v4().simple()));

        debug!(
            "cross_file: download[3/4] GET https://{}:{}{} (Host: localhost, file={:?})",
            ip, port, req_path, name
        );
        let outcome = async {
            let meta = https_get_to_file_with_host(
                identity,
                &ip,
                port,
                &req_path,
                "localhost",
                &part,
            )
            .await?;
            debug!(
                "cross_file: download[3/4] HTTP {} content_type={:?} content_length={:?} written={}B is_zip={}",
                meta.status, meta.content_type, meta.content_length, meta.bytes_written, meta.is_zip
            );
            if meta.is_zip {
                let part_clone = part.clone();
                let dir_clone = dir.to_path_buf();
                let saved =
                    tokio::task::spawn_blocking(move || extract_zip(&part_clone, &dir_clone))
                        .await
                        .map_err(|e| format!("zip worker panicked: {e}"))??;
                let _ = tokio::fs::remove_file(&part).await;
                Ok::<Vec<(PathBuf, u64)>, String>(saved)
            } else {
                let target = safe_target_path(dir, name);
                tokio::fs::rename(&part, &target)
                    .await
                    .map_err(|e| format!("cannot finalize {}: {e}", target.display()))?;
                Ok(vec![(target, meta.bytes_written)])
            }
        }
        .await;

        if outcome.is_err() {
            let _ = tokio::fs::remove_file(&part).await;
        }
        let saved = outcome?;
        for (saved_path, bytes) in saved {
            info!(
                "cross_file: download[4/4] saved {} ({}B)",
                saved_path.display(),
                bytes
            );
            received = received.saturating_add(bytes);
            saved_names.push(
                saved_path
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            );
        }
        if last_emit.elapsed() >= Duration::from_millis(150) {
            last_emit = Instant::now();
            record.transferred_bytes = received;
            registry.record_update(record.clone());
        }
    }

    record.transferred_bytes = received;
    record.total_bytes = record.total_bytes.max(received);
    if !saved_names.is_empty() {
        record.files = saved_names.clone();
    }
    record.state = "done".to_string();
    registry.record_update(record.clone());
    notify_received(&saved_names, &dir.to_string_lossy());

    let done_msg = Envelope::new(
        EnvelopeKind::Action,
        0,
        TaskName::Status,
        json!({
            "taskId": effective_task_id,
            "type": Status::Success.code(),
        }),
    );
    let _ = tokio::time::timeout(WS_WRITE_TIMEOUT, ws.send_text(&done_msg.encode())).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.send_close()).await;
    Ok(())
}

/// Queries `file.info.search` on the phone to get a single file's last-modified
/// timestamp in milliseconds (used by Live-Edit to check if local cache is stale).
pub async fn fetch_file_mtime_ms(device_id: &str, remote_path: &str) -> Result<Option<u64>, String> {
    let resp = rpc_call_with_timeout(
        device_id,
        "file.info.search",
        json!({
            "list": [remote_path],
        }),
        Duration::from_secs(5),
    )
    .await?;
    let parsed = parse_browse_response(&resp, false);
    let found = parsed
        .items
        .iter()
        .find(|i| i.path == remote_path)
        .or_else(|| parsed.items.first());
    Ok(found.map(|i| i.modified_ms).filter(|&m| m > 0))
}

/// Notifies the phone via `sync.file.state` after a live-edited file has been
/// uploaded back (matching macOS `fileVerification`).
pub async fn sync_file_state(
    device_id: &str,
    remote_path: &str,
    total_size: u64,
    upt_stamp: u64,
) -> Result<(), String> {
    let _ = rpc_call_with_timeout(
        device_id,
        "sync.file.state",
        json!({
            "flag": "1",
            "data": [{
                "filePath": remote_path,
                "totalSize": total_size,
                "uptStamp": upt_stamp,
            }],
        }),
        Duration::from_secs(10),
    )
    .await?;
    Ok(())
}

/// Downloads a single remote phone file directly to `target_path` (used by Live-Edit).
pub async fn download_single_to_path(
    device_id: &str,
    item: &RemoteDownloadItem,
    target_path: &Path,
) -> Result<PathBuf, String> {
    let identity = get_identity(device_id)
        .ok_or_else(|| format!("Phone HTTPS identity not ready for {device_id}"))?;
    let parent_dir = target_path
        .parent()
        .ok_or_else(|| "Invalid live-edit target path".to_string())?;
    tokio::fs::create_dir_all(parent_dir)
        .await
        .map_err(|e| format!("Cannot create live-edit dir: {e}"))?;

    let (ip, port) = negotiate_download_endpoint(device_id, &identity).await;
    let tls_stream = connect_tls(&identity, &ip, port, false).await?;
    let mut ws = tokio::time::timeout(
        WS_CONNECT_TIMEOUT,
        WsStream::connect_client(tls_stream, &format!("{ip}:{port}"), "/websocket"),
    )
    .await
    .map_err(|_| format!("Timed out opening phone WebSocket {}:{}", ip, port))?
    .map_err(|e| format!("Phone WebSocket handshake failed: {e}"))?;

    let ver = Envelope::new(
        EnvelopeKind::Action,
        0,
        TaskName::VersionNegotiation,
        json!({
            "version": version::DEFAULT_DEVICE,
            "protocolVersion": version::LOCAL,
        }),
    );
    tokio::time::timeout(WS_WRITE_TIMEOUT, ws.send_text(&ver.encode()))
        .await
        .map_err(|_| "Timed out sending versionNegotiation".to_string())?
        .map_err(|e| format!("versionNegotiation send failed: {e}"))?;

    let task_id = format!("le-{}", uuid::Uuid::new_v4().simple());
    let fallback_file_id = if item.file_id.is_empty() {
        "f0".to_string()
    } else {
        item.file_id.clone()
    };
    let files_json = build_download_files_payload(std::slice::from_ref(item));
    let dl_req = Envelope::new(
        EnvelopeKind::Action,
        2,
        TaskName::DownloadRequest,
        json!({
            "taskId": task_id,
            "senderId": format!("{}i1Tx", crate::net_utils::pdid()),
            "senderName": crate::net_utils::hostname(),
            "files": files_json,
        }),
    );
    tokio::time::timeout(WS_WRITE_TIMEOUT, ws.send_text(&dl_req.encode()))
        .await
        .map_err(|_| "Timed out sending downloadRequest".to_string())?
        .map_err(|e| format!("downloadRequest send failed: {e}"))?;

    let deadline = Instant::now() + DOWNLOAD_ACK_TIMEOUT;
    let mut effective_task_id = task_id.clone();
    let mut effective_file_id: Option<String> = None;
    let mut got_ack = false;
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let msg = match tokio::time::timeout(deadline - now, ws.recv()).await {
            Ok(Ok(Some(m))) => m,
            Ok(Ok(None)) => break,
            Ok(Err(e)) => return Err(format!("WebSocket error during download: {e}")),
            Err(_) => break,
        };
        if let WsMessage::Text(text) = msg {
            let Ok(env) = Envelope::parse(&text) else {
                continue;
            };
            match (env.kind, env.task) {
                (EnvelopeKind::Action, TaskName::VersionNegotiation) => {
                    let ack = Envelope::new(
                        EnvelopeKind::Ack,
                        env.id,
                        TaskName::VersionNegotiation,
                        json!({
                            "version": version::DEFAULT_DEVICE,
                            "protocolVersion": version::LOCAL,
                        }),
                    );
                    let _ = tokio::time::timeout(WS_WRITE_TIMEOUT, ws.send_text(&ack.encode())).await;
                }
                (EnvelopeKind::Ack, TaskName::DownloadRequest) => {
                    if let Some(tid) = env.body["taskId"].as_str().filter(|s| !s.is_empty()) {
                        effective_task_id = tid.to_string();
                    }
                    if env.body["isMessageSend"] == "true" {
                        let mid = env.body["messageId"].as_str().unwrap_or_default();
                        let enc_task = utf8_percent_encode(&effective_task_id, NON_ALPHANUMERIC);
                        let enc_mid = utf8_percent_encode(mid, NON_ALPHANUMERIC);
                        let bm_path = format!("/bigmessage?taskId={enc_task}&messageId={enc_mid}");
                        let (_ct, body) =
                            https_get_bytes_with_type(&identity, &ip, port, &bm_path).await?;
                        let info: DownloadFileInfo = serde_json::from_slice(&body)
                            .map_err(|e| format!("malformed /bigmessage download ack: {e}"))?;
                        if !info.task_id.is_empty() {
                            effective_task_id = info.task_id;
                        }
                        if let Some(first) = info.files.first() {
                            effective_file_id = Some(first.file_id.clone());
                        }
                    } else if let Some(first_id) = env.body["file"]
                        .as_array()
                        .or_else(|| env.body["files"].as_array())
                        .and_then(|arr| arr.first())
                        .and_then(|v| v.get("fileId").or_else(|| v.get("id")).and_then(Value::as_str))
                        .filter(|s| !s.is_empty())
                    {
                        effective_file_id = Some(first_id.to_string());
                    }
                    got_ack = true;
                    break;
                }
                (EnvelopeKind::Action, TaskName::SendRequest) => {
                    let ack = Envelope::new(
                        EnvelopeKind::Ack,
                        env.id,
                        TaskName::SendRequest,
                        json!({"isAck": "true"}),
                    );
                    let _ = tokio::time::timeout(WS_WRITE_TIMEOUT, ws.send_text(&ack.encode())).await;
                    if let Some(tid) = env.body["taskId"].as_str().filter(|s| !s.is_empty()) {
                        effective_task_id = tid.to_string();
                    }
                    if env.body["isMessageSend"] == "true" {
                        let mid = env.body["messageId"].as_str().unwrap_or_default();
                        let enc_task = utf8_percent_encode(&effective_task_id, NON_ALPHANUMERIC);
                        let enc_mid = utf8_percent_encode(mid, NON_ALPHANUMERIC);
                        let bm_path = format!("/bigmessage?taskId={enc_task}&messageId={enc_mid}");
                        let (_ct, body) =
                            https_get_bytes_with_type(&identity, &ip, port, &bm_path).await?;
                        let info: DownloadFileInfo = serde_json::from_slice(&body)
                            .map_err(|e| format!("malformed /bigmessage sendRequest: {e}"))?;
                        if !info.task_id.is_empty() {
                            effective_task_id = info.task_id;
                        }
                        if let Some(first) = info.files.first() {
                            effective_file_id = Some(first.file_id.clone());
                        }
                    } else if let Ok(info) = serde_json::from_value::<DownloadFileInfo>(env.body) {
                        if !info.task_id.is_empty() {
                            effective_task_id = info.task_id;
                        }
                        if let Some(first) = info.files.first() {
                            effective_file_id = Some(first.file_id.clone());
                        }
                    }
                    got_ack = true;
                    break;
                }
                (EnvelopeKind::Action, TaskName::Status) => {
                    if let Some(code) = env.body.get("type").and_then(Value::as_i64)
                        && code != Status::Success.code() as i64
                        && code != 0
                    {
                        return Err(format!("Phone rejected download (status={code})"));
                    }
                }
                _ => {}
            }
        }
    }

    if !got_ack {
        return Err("Timed out waiting for phone download ack".to_string());
    }
    let effective_file_id = effective_file_id.unwrap_or(fallback_file_id);

    let encoded_task = utf8_percent_encode(&effective_task_id, NON_ALPHANUMERIC).to_string();
    let encoded_id = utf8_percent_encode(&effective_file_id, NON_ALPHANUMERIC).to_string();
    let req_path = format!("/download?taskId={encoded_task}&fileId={encoded_id}");
    let part = parent_dir.join(format!(".le-{}.part", uuid::Uuid::new_v4().simple()));

    let outcome = async {
        let meta =
            https_get_to_file_with_host(&identity, &ip, port, &req_path, "localhost", &part).await?;
        if meta.is_zip {
            let tmp_extract = parent_dir.join(format!(".le-unzip-{}", uuid::Uuid::new_v4().simple()));
            tokio::fs::create_dir_all(&tmp_extract)
                .await
                .map_err(|e| format!("Cannot create unzip dir: {e}"))?;
            let part_clone = part.clone();
            let dir_clone = tmp_extract.clone();
            let saved = tokio::task::spawn_blocking(move || extract_zip(&part_clone, &dir_clone))
                .await
                .map_err(|e| format!("zip worker panicked: {e}"))??;
            let _ = tokio::fs::remove_file(&part).await;
            let first = saved
                .into_iter()
                .next()
                .map(|(p, _)| p)
                .ok_or_else(|| "Zip archive was empty".to_string())?;
            tokio::fs::rename(&first, target_path)
                .await
                .map_err(|e| format!("Cannot place live-edit file: {e}"))?;
            let _ = tokio::fs::remove_dir_all(&tmp_extract).await;
        } else {
            tokio::fs::rename(&part, target_path)
                .await
                .map_err(|e| format!("Cannot finalize {}: {e}", target_path.display()))?;
        }
        Ok::<PathBuf, String>(target_path.to_path_buf())
    }
    .await;

    if outcome.is_err() {
        let _ = tokio::fs::remove_file(&part).await;
    }

    let done_msg = Envelope::new(
        EnvelopeKind::Action,
        0,
        TaskName::Status,
        json!({
            "taskId": effective_task_id,
            "type": Status::Success.code(),
        }),
    );
    let _ = tokio::time::timeout(WS_WRITE_TIMEOUT, ws.send_text(&done_msg.encode())).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.send_close()).await;

    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_file_path_list_and_direct_array_albums() {
        let path_resp = json!({
            "statusCode": 200,
            "result": {
                "code": 200,
                "data": {
                    "total": 2,
                    "result": [
                        {
                            "fileName": "DCIM",
                            "filePath": "/storage/emulated/0/DCIM",
                            "isFolder": true,
                            "uptStamp": 1700000000000u64
                        },
                        {
                            "fileName": "photo.jpg",
                            "filePath": "/storage/emulated/0/DCIM/photo.jpg",
                            "fileId": "42",
                            "size": 102400,
                            "mimeType": "image/jpeg",
                            "isFolder": false
                        }
                    ]
                }
            }
        });
        let parsed = parse_browse_response(&path_resp, false);
        assert_eq!(parsed.status_code, 200);
        assert_eq!(parsed.total, 2);
        assert_eq!(parsed.items.len(), 2);
        assert!(parsed.items[0].is_dir);
        assert_eq!(parsed.items[0].name, "DCIM");
        assert!(!parsed.items[1].is_dir);
        assert_eq!(parsed.items[1].file_id, "42");
        assert_eq!(parsed.items[1].size, 102400);

        // Direct array under result.data (observed on album.list)
        let album_resp = json!({
            "statusCode": 200,
            "result": {
                "code": 200,
                "data": [
                    {
                        "name": "Camera",
                        "key": "DCIM/Camera",
                        "coverPath": "/storage/emulated/0/DCIM/Camera/IMG_1.jpg",
                        "folderItem": 128
                    }
                ]
            }
        });
        let albums = parse_browse_response(&album_resp, true);
        assert_eq!(albums.items.len(), 1);
        assert!(albums.items[0].is_dir);
        assert_eq!(albums.items[0].bucket_key.as_deref(), Some("DCIM/Camera"));
        assert_eq!(albums.items[0].item_count, Some(128));
    }

    #[tokio::test]
    async fn category_query_sends_category_id_field() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        attach_session(101, "CATDEV".into(), tx);

        let responder = tokio::spawn(async move {
            let sub = rx.recv().await.unwrap();
            let sub_req: Value = serde_json::from_str(&sub).unwrap();
            assert_eq!(sub_req["api"], "file.recently.list");
            assert_eq!(sub_req["sessionId"], "toast_CATDEV");

            let sent = rx.recv().await.unwrap();
            let req: Value = serde_json::from_str(&sent).unwrap();
            assert_eq!(req["api"], "file.category.query");
            assert_eq!(req["body"]["categoryId"], 2048);
            assert!(req["body"].get("pageName").is_none());
            let sid = req["sessionId"].as_str().unwrap().to_string();
            let reply = json!({
                "api": "file.category.query",
                "sessionId": sid,
                "statusCode": 200,
                "result": {
                    "code": 200,
                    "data": {
                        "total": 1,
                        "result": [{"fileName": "Recent.jpg", "filePath": "/storage/emulated/0/DCIM/Recent.jpg", "size": 999}]
                    }
                }
            })
            .to_string();
            let reg = Arc::new(FileShareRegistry::new());
            assert!(on_win_message(&reg, "dev-test", &reply));
        });

        let out = handle_browse(BrowseRequest {
            device_id: "catdev".into(),
            mode: "category".into(),
            path: None,
            category: Some(2048),
            pkg_name: None,
            bucket_key: None,
            query: None,
            is_album: false,
            page_no: 1,
            page_size: 80,
        })
        .await
        .unwrap();

        responder.await.unwrap();
        detach_session("CATDEV", 101);
        assert_eq!(out.items.len(), 1);
        assert_eq!(out.items[0].name, "Recent.jpg");
    }

    #[test]
    fn recent_file_push_handles_notify1_thumbnail_and_notify6_metadata() {
        let reg = Arc::new(FileShareRegistry::new());
        let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);
        reg.set_broadcaster(Arc::new(move |payload: &str| {
            events_cb.lock().unwrap().push(payload.to_string());
        }));

        let dev = "FINDX8-RECENT-TEST";
        let notify1 = json!({
            "api": "file.recently.list",
            "statusCode": 200,
            "statusDesc": "OK",
            "result": {
                "notify": 1,
                "file": {
                    "thumbnailData": [82, 73, 70, 70, 80, 114, 0, 0, 87, 69, 66, 80, -1]
                }
            }
        })
        .to_string();
        assert!(on_win_message(&reg, dev, &notify1));
        assert!(
            events.lock().unwrap().is_empty(),
            "notify=1 thumbnail-only packet must not emit empty prompt"
        );

        let notify6 = json!({
            "api": "file.recently.list",
            "statusCode": 200,
            "statusDesc": "OK",
            "result": {
                "notify": 6,
                "file": {
                    "fileName": "IMG20261228135846",
                    "lastModifyDate": "2026/12/28 13:58:46",
                    "fileType": "image",
                    "fileFormat": "jpg",
                    "fileSize": 9605835,
                    "filePath": "/storage/emulated/0/DCIM/Camera/IMG20261228135846.jpg",
                    "folderItem": 0
                },
                "flag": 0
            }
        })
        .to_string();
        assert!(on_win_message(&reg, dev, &notify6));

        let captured = events.lock().unwrap().clone();
        assert_eq!(captured.len(), 1);
        let ev: Value = serde_json::from_str(&captured[0]).unwrap();
        assert_eq!(ev["event"], "recent_files_prompt");
        assert_eq!(ev["data"]["items"][0]["name"], "IMG20261228135846.jpg");
        assert_eq!(ev["data"]["items"][0]["size"], 9605835);
        assert_eq!(
            ev["data"]["items"][0]["path"],
            "/storage/emulated/0/DCIM/Camera/IMG20261228135846.jpg"
        );

        // Pre-seeded WebP thumbnail from notify=1 must be in THUMBNAIL_CACHE.
        let cache_key = format!(
            "{}:/storage/emulated/0/DCIM/Camera/IMG20261228135846.jpg",
            dev.to_ascii_lowercase()
        );
        let cached = THUMBNAIL_CACHE.lock().unwrap().get(&cache_key);
        let (ct, bytes) = cached.expect("expected WebP thumbnail pre-seeded in cache");
        assert_eq!(ct, "image/webp");
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(bytes[12], 0xFF);

        // Duplicate notify=6 for the same photo must not emit a second prompt.
        assert!(on_win_message(&reg, dev, &notify6));
        assert_eq!(events.lock().unwrap().len(), 1);
    }

    #[test]
    fn thumbnail_cache_evicts_oldest_at_capacity() {
        let mut cache = ThumbnailCache::new();
        for i in 0..(MAX_THUMBNAIL_CACHE_ENTRIES + 5) {
            cache.insert(format!("k{i}"), ("image/jpeg".into(), vec![i as u8]));
        }
        assert_eq!(cache.map.len(), MAX_THUMBNAIL_CACHE_ENTRIES);
        assert!(cache.get("k0").is_none());
        assert!(cache.get(&format!("k{}", MAX_THUMBNAIL_CACHE_ENTRIES + 4)).is_some());
    }

    #[test]
    fn download_request_uses_action_id_2() {
        let env = Envelope::new(
            EnvelopeKind::Action,
            2,
            TaskName::DownloadRequest,
            json!({"taskId": "t1", "files": []}),
        );
        assert!(env.encode().starts_with("action:2:downloadRequest?"));
    }

    #[test]
    fn download_files_payload_matches_osharelib_coding_keys() {
        let items = vec![RemoteDownloadItem {
            file_path: "/storage/emulated/0/DCIM/Camera/IMG_1.jpg".into(),
            file_id: "42".into(),
            file_uri: "content://media/external/images/media/42".into(),
            name: "IMG_1.jpg".into(),
            size: 1024,
            is_folder: false,
        }];
        let payload = build_download_files_payload(&items);
        assert_eq!(payload.len(), 1);
        assert_eq!(
            payload[0]["filePath"],
            "/storage/emulated/0/DCIM/Camera/IMG_1.jpg"
        );
        assert_eq!(payload[0]["fileId"], "42");
        assert_eq!(
            payload[0]["fileUri"],
            "content://media/external/images/media/42"
        );
        assert!(payload[0].get("isFolder").is_none());
    }

    #[tokio::test]
    async fn serverstart_push_routes_to_pending_download_waiter() {
        use std::net::{IpAddr, Ipv4Addr};
        let registry = Arc::new(FileShareRegistry::new());
        let peer_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 55));
        super::super::receive::attach_session("DLDEV", peer_ip, 1);

        let init_msg = json!({
            "api": "init.connected",
            "result": {
                "ip": "10.0.0.55",
                "port": 44111,
                "caCert": "ca",
                "clientCert": "cert",
                "clientPriKey": "key"
            }
        })
        .to_string();
        super::super::receive::on_win_message(&registry, "DLDEV", peer_ip, &init_msg);

        let mut waiter = register_serverstart_waiter("dldev");
        let serverstart_msg = json!({
            "api": "websocket.request",
            "body": {
                "method": "serverstart",
                "ip": "10.0.0.55",
                "port": 55222
            }
        })
        .to_string();
        super::super::receive::on_win_message(&registry, "DLDEV", peer_ip, &serverstart_msg);

        let (ip, port) = waiter.receiver_mut().await.unwrap();
        assert_eq!(ip, "10.0.0.55");
        assert_eq!(port, 55222);
        super::super::receive::detach_session("DLDEV", 1);
    }

    #[test]
    fn thumbnail_path_strips_leading_slash_before_base64() {
        let encoded = encode_thumbnail_path("/storage/emulated/0/DCIM/Camera/IMG.jpg");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        assert_eq!(
            String::from_utf8(decoded).unwrap(),
            "storage/emulated/0/DCIM/Camera/IMG.jpg"
        );
    }

    #[test]
    fn flat_images_group_into_albums_with_cover_and_count() {
        let flat = BrowseResponse {
            items: vec![
                RemoteFileItem {
                    name: "IMG_1.jpg".into(),
                    path: "/storage/emulated/0/DCIM/Camera/IMG_1.jpg".into(),
                    file_id: "1".into(),
                    file_uri: String::new(),
                    size: 100,
                    is_dir: false,
                    mime_type: "image/jpeg".into(),
                    modified_ms: 1,
                    bucket_key: None,
                    item_count: None,
                },
                RemoteFileItem {
                    name: "IMG_2.jpg".into(),
                    path: "/storage/emulated/0/DCIM/Camera/IMG_2.jpg".into(),
                    file_id: "2".into(),
                    file_uri: String::new(),
                    size: 200,
                    is_dir: false,
                    mime_type: "image/jpeg".into(),
                    modified_ms: 2,
                    bucket_key: None,
                    item_count: None,
                },
            ],
            total: 2,
            status_code: 200,
            raw_result: None,
        };
        let grouped = group_images_into_albums(flat);
        assert_eq!(grouped.items.len(), 1);
        assert_eq!(grouped.items[0].name, "Camera");
        assert_eq!(grouped.items[0].bucket_key.as_deref(), Some("DCIM/Camera"));
        assert_eq!(grouped.items[0].item_count, Some(2));
        assert_eq!(
            grouped.items[0].path,
            "/storage/emulated/0/DCIM/Camera/IMG_1.jpg"
        );
    }
}
