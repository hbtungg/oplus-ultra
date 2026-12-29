//! OShare file browser, Live-Edit filename helpers, and Recent Files (`file.monitor`) parser.

use crate::{ProtoError, Result};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};

pub const MAX_OSHARE_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
pub const TL_MODE2_BLOCK_ACK_MAGIC: [u8; 2] = [0x54, 0x4C]; // "TL"
pub const OSHARE_FOLDER_STREAM_MIN_VERSION: u32 = 2000;
pub const OSHARE_PAGINATION_FALLBACK_SIZE: u32 = 25_000;

/// Photo album entry parsed from `album.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumEntry {
    pub album_id: String,
    pub album_name: String,
    pub count: u64,
    pub cover_path: Option<String>,
}

/// File or directory item parsed from `album.set`, `file.category.query`, or `file.path.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserFileItem {
    pub file_name: String,
    pub file_path: String,
    pub file_size: u64,
    pub last_modify_date: u64,
    pub is_dir: bool,
    pub file_type: Option<String>,
    pub file_format: Option<String>,
}

// ---------------------------------------------------------------------------
// OShare TL-Mode-2 Reliable Transport (64-bit Replay Window, BLOCK_ACK, Gzip)
// ---------------------------------------------------------------------------

/// 64-bit sliding replay window for OShare TL-mode-2 frames.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayWindow64 {
    initialized: bool,
    max_seq: u64,
    bitmap: u64,
}

impl ReplayWindow64 {
    pub fn new() -> Self {
        Self::default()
    }

    /// Validate and record an incoming sequence number.
    /// Returns `true` if accepted (fresh and within window), `false` if duplicate or too old.
    pub fn accept(&mut self, seq: u64) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.max_seq = seq;
            self.bitmap = 1;
            return true;
        }
        if seq > self.max_seq {
            let shift = seq - self.max_seq;
            if shift >= 64 {
                self.bitmap = 1;
            } else {
                self.bitmap = (self.bitmap << shift) | 1;
            }
            self.max_seq = seq;
            true
        } else {
            let diff = self.max_seq - seq;
            if diff >= 64 {
                return false;
            }
            let mask = 1u64 << diff;
            if (self.bitmap & mask) != 0 {
                return false;
            }
            self.bitmap |= mask;
            true
        }
    }

    pub fn max_seq(&self) -> u64 {
        self.max_seq
    }

    pub fn bitmap(&self) -> u64 {
        self.bitmap
    }

    pub fn block_ack(&self) -> TlBlockAck {
        TlBlockAck {
            ack_base_seq: self.max_seq,
            ack_bitmap: self.bitmap,
        }
    }
}

/// TL-mode-2 `BLOCK_ACK` frame payload (`magic(2) + ack_base_seq(u64 BE) + ack_bitmap(u64 BE)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TlBlockAck {
    pub ack_base_seq: u64,
    pub ack_bitmap: u64,
}

impl TlBlockAck {
    pub const WIRE_LEN: usize = 18;

    pub fn encode(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[0..2].copy_from_slice(&TL_MODE2_BLOCK_ACK_MAGIC);
        out[2..10].copy_from_slice(&self.ack_base_seq.to_be_bytes());
        out[10..18].copy_from_slice(&self.ack_bitmap.to_be_bytes());
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        if buf.len() < Self::WIRE_LEN || buf[0..2] != TL_MODE2_BLOCK_ACK_MAGIC {
            return Err(ProtoError::MalformedFrame(
                "invalid TL-mode-2 BLOCK_ACK frame".into(),
            ));
        }
        Ok(Self {
            ack_base_seq: u64::from_be_bytes(buf[2..10].try_into().unwrap()),
            ack_bitmap: u64::from_be_bytes(buf[10..18].try_into().unwrap()),
        })
    }
}

/// Decompress a phone uplink OShare payload if it is gzip-compressed (`0x1f 0x8b`),
/// enforcing `MAX_OSHARE_DECOMPRESSED_BYTES` to defend against zip bombs.
pub fn decompress_oshare_payload(raw: &[u8]) -> Result<Vec<u8>> {
    if raw.len() >= 2 && raw[0] == 0x1f && raw[1] == 0x8b {
        let decoder = GzDecoder::new(raw);
        let mut limited = decoder.take((MAX_OSHARE_DECOMPRESSED_BYTES as u64) + 1);
        let mut out = Vec::new();
        limited.read_to_end(&mut out).map_err(|e| {
            ProtoError::MalformedFrame(format!("OShare gzip decompression failed: {e}"))
        })?;
        if out.len() > MAX_OSHARE_DECOMPRESSED_BYTES {
            return Err(ProtoError::FrameTooLarge {
                len: out.len(),
                max: MAX_OSHARE_DECOMPRESSED_BYTES,
            });
        }
        Ok(out)
    } else {
        Ok(raw.to_vec())
    }
}

/// Metadata and optional mTLS credentials received from phone's `init.connected` OShare message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitConnectedInfo {
    pub file_mgr_version: u32,
    pub default_dir: Option<String>,
    pub phone_ip: Option<String>,
    pub phone_port: Option<u16>,
    pub client_cert_pem: Option<String>,
    pub client_key_pem: Option<String>,
    pub peer_cert_pem: Option<String>,
}

/// Parse an OShare `init.connected` JSON payload.
pub fn parse_init_connected(raw: &str) -> Result<InitConnectedInfo> {
    let v: Value = serde_json::from_str(raw)?;
    let api = v.get("api").and_then(Value::as_str).unwrap_or_default();
    if api != "init.connected" {
        return Err(ProtoError::InvalidField {
            field: "api",
            detail: format!("expected 'init.connected', got '{api}'"),
        });
    }
    let container = v
        .get("body")
        .or_else(|| v.get("result"))
        .unwrap_or(&v);

    let file_mgr_version = container
        .get("fileMgrVersion")
        .and_then(|n| {
            n.as_u64()
                .or_else(|| n.as_str().and_then(|s| s.parse::<u64>().ok()))
        })
        .unwrap_or(0) as u32;

    let default_dir = container
        .get("defaultDir")
        .or_else(|| container.get("defaultDirectory"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let phone_ip = container
        .get("ip")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);

    let phone_port = container
        .get("port")
        .and_then(|n| {
            n.as_u64()
                .or_else(|| n.as_str().and_then(|s| s.parse::<u64>().ok()))
        })
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p > 0);

    let client_cert_pem = container
        .get("cert")
        .or_else(|| container.get("clientCert"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);

    let client_key_pem = container
        .get("privateKey")
        .or_else(|| container.get("clientKey"))
        .or_else(|| container.get("clientPriKey"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);

    let peer_cert_pem = container
        .get("peerCert")
        .or_else(|| container.get("serverCert"))
        .or_else(|| container.get("caCert"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);

    Ok(InitConnectedInfo {
        file_mgr_version,
        default_dir,
        phone_ip,
        phone_port,
        client_cert_pem,
        client_key_pem,
        peer_cert_pem,
    })
}

/// Parsed `file.monitor` push event (handles ColorOS 17 omitted `sessionId` and single-object `result.file`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileMonitorEvent {
    /// `notify: 1` — WebP thumbnail delivered as signed `i8` bytes (converted to `u8`).
    Thumbnail {
        file_path: String,
        webp_bytes: Vec<u8>,
    },
    /// `notify: 6` — Metadata for a newly created/updated file on phone.
    Metadata(RemoteFileMeta),
    /// `notify: 4` — File deleted on phone (ignored by notification pipeline).
    Deleted { file_path: Option<String> },
    /// Other/unknown notify code.
    Other(i64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteFileMeta {
    pub file_name: String,
    pub file_format: Option<String>,
    pub file_path: String,
    pub file_size: u64,
    pub last_modify_date: u64,
    pub file_type: Option<String>,
}

/// Parse a `file.monitor` JSON payload from ColorOS 17.
pub fn parse_file_monitor(raw: &str) -> Result<FileMonitorEvent> {
    let v: Value = serde_json::from_str(raw)?;
    let api = v.get("api").and_then(Value::as_str).unwrap_or_default();
    if api != "file.monitor" {
        return Err(ProtoError::InvalidField {
            field: "api",
            detail: format!("expected 'file.monitor', got '{api}'"),
        });
    }

    let result = v.get("result").ok_or(ProtoError::MissingField("result"))?;
    let notify = result
        .get("notify")
        .and_then(Value::as_i64)
        .ok_or(ProtoError::MissingField("result.notify"))?;

    // ColorOS 17 may send `result.file` as a single object instead of an array.
    let file_obj = result.get("file").and_then(|f| {
        if f.is_array() {
            f.as_array().and_then(|a| a.first())
        } else {
            Some(f)
        }
    });

    match notify {
        1 => {
            let file = file_obj.ok_or(ProtoError::MissingField("result.file"))?;
            let file_path = file
                .get("filePath")
                .and_then(Value::as_str)
                .ok_or(ProtoError::MissingField("result.file.filePath"))?
                .to_string();
            let raw_arr = file
                .get("thumbnailData")
                .and_then(Value::as_array)
                .ok_or(ProtoError::MissingField("result.file.thumbnailData"))?;
            let mut webp_bytes = Vec::with_capacity(raw_arr.len());
            for elem in raw_arr {
                let signed = elem.as_i64().ok_or_else(|| ProtoError::InvalidField {
                    field: "thumbnailData",
                    detail: "non-integer byte element".into(),
                })?;
                if !(-128..=255).contains(&signed) {
                    return Err(ProtoError::InvalidField {
                        field: "thumbnailData",
                        detail: format!("byte out of i8/u8 range: {signed}"),
                    });
                }
                webp_bytes.push((signed as i8) as u8);
            }
            Ok(FileMonitorEvent::Thumbnail {
                file_path,
                webp_bytes,
            })
        }
        6 => {
            let file = file_obj.ok_or(ProtoError::MissingField("result.file"))?;
            let file_path = file
                .get("filePath")
                .and_then(Value::as_str)
                .ok_or(ProtoError::MissingField("result.file.filePath"))?
                .to_string();
            let file_name = file
                .get("fileName")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            Ok(FileMonitorEvent::Metadata(RemoteFileMeta {
                file_name,
                file_format: file
                    .get("fileFormat")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                file_path,
                file_size: file.get("fileSize").and_then(Value::as_u64).unwrap_or(0),
                last_modify_date: file
                    .get("lastModifyDate")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                file_type: file
                    .get("fileType")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            }))
        }
        4 => Ok(FileMonitorEvent::Deleted {
            file_path: file_obj
                .and_then(|f| f.get("filePath"))
                .and_then(Value::as_str)
                .map(str::to_string),
        }),
        other => Ok(FileMonitorEvent::Other(other)),
    }
}

/// Build a safe local cache filename for Live-Edit, preserving the extension from `remote_path`
/// because ColorOS frequently truncates extensions from `fileName`.
pub fn live_edit_local_filename(file_name: &str, remote_path: &str) -> String {
    let remote_base = remote_path
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(file_name);

    let sanitized_base = sanitize_filename(if file_name.is_empty() {
        remote_base
    } else {
        file_name
    });

    if let Some((_, ext)) = remote_base.rsplit_once('.')
        && !ext.is_empty()
        && !sanitized_base
            .to_ascii_lowercase()
            .ends_with(&format!(".{}", ext.to_ascii_lowercase()))
    {
        return format!("{sanitized_base}.{}", sanitize_filename(ext));
    }
    sanitized_base
}

/// Sanitize an untrusted remote filename against path traversal and control/BiDi characters.
pub fn sanitize_filename(input: &str) -> String {
    let cleaned: String = input
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(
                    c,
                    '/' | '\\'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{200E}'
                        | '\u{200F}'
                )
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "unnamed".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Returns `true` if `name` looks like a ColorOS temporary UUID directory (e.g. `550e8400-e29b-41d4-a716-446655440000`).
pub fn is_temp_uuid_dir(name: &str) -> bool {
    let b = name.as_bytes();
    if b.len() != 36 {
        return false;
    }
    b[8] == b'-'
        && b[13] == b'-'
        && b[18] == b'-'
        && b[23] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, &c)| matches!(i, 8 | 13 | 18 | 23) || c.is_ascii_hexdigit())
}

/// Auto-deduplicate a target file path inside `dir` (e.g., `photo.jpg` -> `photo (1).jpg`).
pub fn deduplicate_local_path(dir: &Path, filename: &str) -> PathBuf {
    let safe = sanitize_filename(filename);
    let initial = dir.join(&safe);
    if !initial.exists() {
        return initial;
    }
    let (stem, ext) = match safe.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
        _ => (safe.as_str(), None),
    };
    for idx in 1..=9999u32 {
        let candidate = match ext {
            Some(e) => dir.join(format!("{stem} ({idx}).{e}")),
            None => dir.join(format!("{stem} ({idx})")),
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{safe}.dup"))
}

// ---------------------------------------------------------------------------
// OShare JSON RPC Builders & Parsers
// ---------------------------------------------------------------------------

pub fn build_oshare_request(api: &str, session_id: &str, body: Value) -> String {
    json!({
        "api": api,
        "header": {
            "clientVersion": "1.0.0",
            "apilevel": "1"
        },
        "body": body,
        "sessionId": session_id
    })
    .to_string()
}

pub fn build_file_root_request(device_id: &str, session_id: &str) -> String {
    build_oshare_request("file.root", session_id, json!({ "deviceId": device_id }))
}

pub fn build_album_list_request(session_id: &str) -> String {
    build_oshare_request(
        "album.list",
        session_id,
        json!({ "categoryId": 1, "needThumbnail": false }),
    )
}

pub fn build_album_set_request(
    album_id: &str,
    page_no: u32,
    page_size: u32,
    session_id: &str,
) -> String {
    build_oshare_request(
        "album.set",
        session_id,
        json!({
            "bucketKey": album_id,
            "albumId": album_id,
            "pageNo": page_no,
            "pageSize": page_size,
            "needThumbnail": false
        }),
    )
}

pub fn build_file_category_query(
    category_id: u32,
    page_no: u32,
    page_size: u32,
    sort_order: u32,
    session_id: &str,
) -> String {
    build_oshare_request(
        "file.category.query",
        session_id,
        json!({
            "categoryId": category_id,
            "pageNo": page_no,
            "pageSize": page_size,
            "sortOrder": sort_order
        }),
    )
}

pub fn build_file_path_list(
    file_path: &str,
    page_no: u32,
    page_size: u32,
    session_id: &str,
) -> String {
    build_oshare_request(
        "file.path.list",
        session_id,
        json!({
            "pageName": "sn",
            "sortOrder": 0,
            "filePath": file_path,
            "pageNo": page_no,
            "pageSize": page_size
        }),
    )
}

pub fn build_file_info_search(paths: &[&str], session_id: &str) -> String {
    build_oshare_request("file.info.search", session_id, json!({ "list": paths }))
}

pub fn build_sync_file_state(
    file_path: &str,
    total_size: u64,
    upt_stamp_ms: u64,
    session_id: &str,
) -> String {
    build_oshare_request(
        "sync.file.state",
        session_id,
        json!({
            "flag": "1",
            "data": [{
                "filePath": file_path,
                "totalSize": total_size,
                "uptStamp": upt_stamp_ms
            }]
        }),
    )
}

/// Subscribe to live ColorOS 17 phone file creation/modification stream (`file.monitor`).
pub fn build_file_recently_list_subscribe() -> String {
    build_oshare_request("file.recently.list", "toast_late", json!({ "type": 1 }))
}

pub fn build_thumbnail_request(file_path: &str, session_id: &str) -> String {
    build_oshare_request("/thumbnail", session_id, json!({ "filePath": file_path }))
}

/// Request phone to connect to PC's OShare mTLS WebSocket + HTTPS server (`websocket.request`).
pub fn build_websocket_serverstart_request(ip: &str, port: u16, session_id: &str) -> String {
    build_oshare_request(
        "websocket.request",
        session_id,
        json!({
            "method": "serverstart",
            "ip": ip,
            "port": port
        }),
    )
}

/// Format an OShare WebSocket control frame (`<kind>:<id>:<taskName>?<json>`).
pub fn build_ws_control_message(kind: &str, id: &str, task: &str, payload: &Value) -> String {
    format!("{kind}:{id}:{task}?{payload}")
}

/// Build Phone -> PC download request (`action:2:downloadRequest?<json>`).
pub fn build_download_request_ws(
    transfer_id: &str,
    remote_path: &str,
    ip: &str,
    port: u16,
) -> String {
    build_ws_control_message(
        "action",
        "2",
        "downloadRequest",
        &json!({
            "transferId": transfer_id,
            "filePath": remote_path,
            "ip": ip,
            "port": port,
            "endpoint": "/bigmessage"
        }),
    )
}

/// Build PC -> Phone upload request (`action:0:sendRequest?<json>`), supporting stored ZIP
/// for regular files, `folder-stream` for directories when `fileMgrVersion >= 2000`,
/// and Live-Edit pushback fields (`opFilepath`, `uptStamp`, `targetPath`).
#[allow(clippy::too_many_arguments)]
pub fn build_send_request_ws(
    transfer_id: &str,
    file_name: &str,
    file_size: u64,
    is_dir: bool,
    file_mgr_version: u32,
    ip: &str,
    port: u16,
    op_filepath: Option<&str>,
    upt_stamp_ms: Option<u64>,
    target_path: Option<&str>,
) -> String {
    let use_folder_stream = is_dir && file_mgr_version >= OSHARE_FOLDER_STREAM_MIN_VERSION;
    let mode = if use_folder_stream {
        "folder-stream"
    } else {
        "zip-stored"
    };
    let endpoint = if use_folder_stream {
        format!("/folder-stream/{transfer_id}")
    } else {
        format!("/download/{transfer_id}")
    };
    let mut body = json!({
        "transferId": transfer_id,
        "fileName": file_name,
        "fileSize": file_size,
        "isDir": is_dir,
        "transferMode": mode,
        "ip": ip,
        "port": port,
        "endpoint": endpoint
    });
    if let Some(obj) = body.as_object_mut() {
        if let Some(op) = op_filepath {
            obj.insert("opFilepath".into(), Value::String(op.to_string()));
        }
        if let Some(ts) = upt_stamp_ms {
            obj.insert("uptStamp".into(), Value::from(ts));
        }
        if let Some(tp) = target_path {
            obj.insert("targetPath".into(), Value::String(tp.to_string()));
        }
    }
    build_ws_control_message("action", "0", "sendRequest", &body)
}

/// Parse a `file.info.search` response payload into a list of `RemoteFileMeta`.
pub fn parse_file_info_search(raw: &str) -> Result<Vec<RemoteFileMeta>> {
    let v: Value = serde_json::from_str(raw)?;
    let api = v.get("api").and_then(Value::as_str).unwrap_or_default();
    if api != "file.info.search" {
        return Err(ProtoError::InvalidField {
            field: "api",
            detail: format!("expected 'file.info.search', got '{api}'"),
        });
    }
    let arr = v
        .pointer("/result/data")
        .and_then(Value::as_array)
        .ok_or(ProtoError::MissingField("result.data"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let file_path = item
            .get("filePath")
            .and_then(Value::as_str)
            .ok_or(ProtoError::MissingField("result.data[].filePath"))?
            .to_string();
        let file_name = item
            .get("fileName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        out.push(RemoteFileMeta {
            file_name,
            file_format: item
                .get("fileFormat")
                .and_then(Value::as_str)
                .map(str::to_string),
            file_path,
            file_size: item.get("fileSize").and_then(Value::as_u64).unwrap_or(0),
            last_modify_date: item
                .get("lastModifyDate")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            file_type: item
                .get("fileType")
                .and_then(Value::as_str)
                .map(str::to_string),
        });
    }
    Ok(out)
}

/// Parse `album.list` JSON response into a list of `AlbumEntry`.
/// Supports both direct `result.data`/`result.list` and ColorOS 17's nested `result.AlbumFileResult` JSON string.
pub fn parse_album_list(val: &Value) -> Vec<AlbumEntry> {
    let nested_val = val
        .pointer("/result/AlbumFileResult")
        .and_then(Value::as_str)
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let arr = nested_val
        .as_ref()
        .and_then(|nv| nv.pointer("/data/result").or_else(|| nv.pointer("/data/list")))
        .or_else(|| val.pointer("/result/data/result"))
        .or_else(|| val.pointer("/result/data"))
        .or_else(|| val.pointer("/result/list"))
        .or_else(|| val.pointer("/result/albums"))
        .and_then(Value::as_array);
    let Some(items) = arr else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let album_id = item
                .get("albumId")
                .or_else(|| item.get("bucketId"))
                .or_else(|| item.get("id"))
                .or_else(|| item.get("bucketName"))
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                })?;
            let album_name = item
                .get("albumName")
                .or_else(|| item.get("bucketName"))
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .unwrap_or(&album_id)
                .to_string();
            let count = item
                .get("count")
                .or_else(|| item.get("fileCount"))
                .or_else(|| item.get("itemCount"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cover_path = item
                .get("coverPath")
                .or_else(|| item.get("filePath"))
                .or_else(|| item.get("firstFilePath"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            Some(AlbumEntry {
                album_id,
                album_name,
                count,
                cover_path,
            })
        })
        .collect()
}

/// Parse `album.set`, `file.category.query`, or `file.path.list` JSON response into `BrowserFileItem`s.
/// When `filter_temp_uuid` is `true`, ColorOS temporary UUID directories are excluded.
pub fn parse_browser_file_list(val: &Value, filter_temp_uuid: bool) -> Vec<BrowserFileItem> {
    let nested_album_json: Option<Value> = val
        .pointer("/result/AlbumFileResult")
        .and_then(Value::as_str)
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let arr = val
        .pointer("/result/data/result")
        .or_else(|| val.pointer("/result/data/list"))
        .or_else(|| val.pointer("/result/data"))
        .or_else(|| val.pointer("/result/list"))
        .or_else(|| val.pointer("/result/files"))
        .or_else(|| {
            nested_album_json
                .as_ref()
                .and_then(|v| v.pointer("/data/result").or_else(|| v.pointer("/data")))
        })
        .and_then(Value::as_array);
    let Some(items) = arr else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(file_path) = item
            .get("filePath")
            .or_else(|| item.get("path"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let raw_name = item
            .get("fileName")
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let is_dir = item
            .get("isDir")
            .or_else(|| item.get("isDirectory"))
            .or_else(|| item.get("isFolder"))
            .and_then(|v| {
                v.as_bool()
                    .or_else(|| v.as_i64().map(|n| n != 0))
            })
            .unwrap_or_else(|| {
                item.get("fileType")
                    .and_then(Value::as_str)
                    .is_some_and(|t| {
                        t.eq_ignore_ascii_case("dir") || t.eq_ignore_ascii_case("folder")
                    })
                    || item
                        .get("fileFormat")
                        .and_then(Value::as_str)
                        .is_some_and(|f| f.is_empty())
                        && item.get("fileSize").and_then(Value::as_u64).unwrap_or(0) == 0
            });
        let display_name = if is_dir {
            let base = if raw_name.is_empty() {
                file_path.rsplit('/').next().unwrap_or(file_path)
            } else {
                raw_name
            };
            if filter_temp_uuid && is_temp_uuid_dir(base) {
                continue;
            }
            base.to_string()
        } else {
            live_edit_local_filename(raw_name, file_path)
        };
        out.push(BrowserFileItem {
            file_name: display_name,
            file_path: file_path.to_string(),
            file_size: item.get("fileSize").and_then(Value::as_u64).unwrap_or(0),
            last_modify_date: item
                .get("lastModifyDate")
                .or_else(|| item.get("dataModified"))
                .or_else(|| item.get("dateModified"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
            is_dir,
            file_type: item
                .get("fileType")
                .and_then(Value::as_str)
                .map(str::to_string),
            file_format: item
                .get("fileFormat")
                .and_then(Value::as_str)
                .map(str::to_string),
        });
    }
    out
}

/// Extract Base64 thumbnail payload from an OShare `/thumbnail` response.
pub fn parse_thumbnail_b64(val: &Value) -> Option<String> {
    val.pointer("/result/thumbnail")
        .or_else(|| val.pointer("/result/data"))
        .or_else(|| val.pointer("/result/thumbnailBase64"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
}

/// Parse an OShare WebSocket control frame (`<kind>:<id>:<taskName>?<json>`).
pub fn parse_ws_control_message(raw: &str) -> Result<(String, String, String, Value)> {
    let (prefix, json_part) = raw.split_once('?').ok_or_else(|| {
        ProtoError::MalformedFrame("OShare WS control message missing '?'".into())
    })?;
    let mut parts = prefix.splitn(3, ':');
    let kind = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or(ProtoError::MissingField("ws.kind"))?;
    let id = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or(ProtoError::MissingField("ws.id"))?;
    let task = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or(ProtoError::MissingField("ws.taskName"))?;
    let payload: Value = serde_json::from_str(json_part)?;
    Ok((kind.to_string(), id.to_string(), task.to_string(), payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_oshare_fixtures() {
        let thumb_raw = include_str!("../../../fixtures/oshare_file_monitor_thumb_notify1.json");
        let thumb_ev = parse_file_monitor(thumb_raw).expect("parse thumb");
        match thumb_ev {
            FileMonitorEvent::Thumbnail {
                file_path,
                webp_bytes,
            } => {
                assert_eq!(file_path, "/storage/emulated/0/DCIM/Camera/IMG_20261228_160501.jpg");
                assert_eq!(&webp_bytes[0..4], b"RIFF");
                assert_eq!(&webp_bytes[8..12], b"WEBP");
                assert_eq!(&webp_bytes[12..16], &[0xff, 0xd8, 0x7f, 0x80]);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let meta_raw = include_str!("../../../fixtures/oshare_file_monitor_meta_notify6.json");
        let meta_ev = parse_file_monitor(meta_raw).expect("parse meta");
        match meta_ev {
            FileMonitorEvent::Metadata(m) => {
                assert_eq!(m.file_name, "IMG_20261228_160501");
                assert_eq!(m.file_format.as_deref(), Some("jpg"));
                assert_eq!(m.file_size, 3_482_910);
                assert_eq!(
                    live_edit_local_filename(&m.file_name, &m.file_path),
                    "IMG_20261228_160501.jpg"
                );
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let search_raw = include_str!("../../../fixtures/oshare_file_info_search.json");
        let items = parse_file_info_search(search_raw).expect("parse file.info.search");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].file_name, "notes_2026");
        assert_eq!(
            live_edit_local_filename(&items[0].file_name, &items[0].file_path),
            "notes_2026.md"
        );
    }

    #[test]
    fn sanitizes_filenames_and_parses_ws_control() {
        assert_eq!(sanitize_filename("../../etc/passwd\u{202E}.txt"), "etcpasswd.txt");
        assert!(is_temp_uuid_dir("550e8400-e29b-41d4-a716-446655440000"));
        assert!(!is_temp_uuid_dir("DCIM"));

        let sub = build_file_recently_list_subscribe();
        assert!(sub.contains("\"file.recently.list\""));
        assert!(sub.contains("\"toast_late\""));

        let (kind, id, task, payload) =
            parse_ws_control_message("action:2:downloadRequest?{\"port\":46890}").expect("ws");
        assert_eq!((kind.as_str(), id.as_str(), task.as_str()), ("action", "2", "downloadRequest"));
        assert_eq!(payload["port"], 46890);
    }

    #[test]
    fn tl_mode2_replay_window_block_ack_and_gzip_decompress() {
        let mut win = ReplayWindow64::new();
        assert!(win.accept(10));
        assert!(!win.accept(10)); // duplicate rejected
        assert!(win.accept(12));
        assert!(win.accept(11)); // out-of-order within window accepted
        assert!(!win.accept(11)); // now duplicate
        assert!(win.accept(100)); // advances window > 64
        assert!(!win.accept(36)); // 100 - 36 == 64 -> too old
        assert!(win.accept(37)); // 100 - 37 == 63 -> edge of window accepted

        let ack = win.block_ack();
        assert_eq!(ack.ack_base_seq, 100);
        let wire = ack.encode();
        let decoded = TlBlockAck::decode(&wire).expect("decode block ack");
        assert_eq!(decoded, ack);

        // Gzip uplink decompression
        use flate2::Compression;
        use flate2::write::GzEncoder;
        use std::io::Write;
        let orig = br#"{"api":"init.connected","body":{"fileMgrVersion":2100,"defaultDir":"/storage/emulated/0/Download"}}"#;
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(orig).unwrap();
        let gz = enc.finish().unwrap();
        let plain = decompress_oshare_payload(&gz).expect("gunzip");
        assert_eq!(plain, orig);

        // Non-gzip passes through unchanged
        assert_eq!(decompress_oshare_payload(orig).unwrap(), orig);

        let init = parse_init_connected(std::str::from_utf8(&plain).unwrap()).expect("parse init");
        assert_eq!(init.file_mgr_version, 2100);
        assert_eq!(
            init.default_dir.as_deref(),
            Some("/storage/emulated/0/Download")
        );

        let send_ws = build_send_request_ws(
            "tx1",
            "Photos",
            4096,
            true,
            2100,
            "192.0.2.10",
            46890,
            Some("/storage/emulated/0/Docs/a.md"),
            Some(1_700_000_000_000),
            Some("/storage/emulated/0/Docs/a.md"),
        );
        let (k, i, t, p) = parse_ws_control_message(&send_ws).expect("parse send ws");
        assert_eq!((k.as_str(), i.as_str(), t.as_str()), ("action", "0", "sendRequest"));
        assert_eq!(p["transferMode"], "folder-stream");
        assert_eq!(p["opFilepath"], "/storage/emulated/0/Docs/a.md");

        let albums = parse_album_list(&json!({
            "result": {
                "data": [{
                    "albumId": "camera",
                    "albumName": "Camera",
                    "count": 42,
                    "coverPath": "/storage/emulated/0/DCIM/Camera/IMG_1.jpg"
                }]
            }
        }));
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].album_name, "Camera");
        assert_eq!(albums[0].count, 42);

        let files = parse_browser_file_list(
            &json!({
                "result": {
                    "data": [
                        {
                            "fileName": "550e8400-e29b-41d4-a716-446655440000",
                            "filePath": "/storage/emulated/0/550e8400-e29b-41d4-a716-446655440000",
                            "isDir": true
                        },
                        {
                            "fileName": "DCIM",
                            "filePath": "/storage/emulated/0/DCIM",
                            "isDir": true
                        },
                        {
                            "fileName": "photo_1",
                            "filePath": "/storage/emulated/0/DCIM/photo_1.jpg",
                            "fileSize": 1024,
                            "isDir": false
                        }
                    ]
                }
            }),
            true,
        );
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].file_name, "DCIM");
        assert_eq!(files[1].file_name, "photo_1.jpg");
    }
}
