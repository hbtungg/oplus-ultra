//! DataBus (DBRouter) JSON envelope, business event parsers, and smart OTP extractor.

use crate::{ProtoError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const TOPIC_MAC_CONNECT: &str = "Oplus_MacConnect";
pub const TOPIC_NOTIFY_PUB: &str = "Oplus_HeySynergy_PcConnect_SyncNotification_Publisher";
pub const TOPIC_NOTIFY_SUB: &str = "Oplus_HeySynergy_PcConnect_SyncNotification_Subscriber";
pub const TOPIC_CAST: &str = "Oplus_Cast";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbsTopic {
    pub dbs_topic_name: String,
    #[serde(default)]
    pub dbs_topic_tag: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbsEnvelope {
    pub dbs_msg_topic: DbsTopic,
    pub dbs_msg_type: String,
    #[serde(default)]
    pub dbs_msg_encrypt: Option<Value>,
    pub dbs_msg_payload: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DataBusEvent {
    ClipboardText {
        content: String,
    },
    NotificationAdd {
        key: String,
        package_name: Option<String>,
        app_name: Option<String>,
        title: String,
        content: String,
        otp_code: Option<String>,
        small_icon_b64: Option<String>,
    },
    NotificationDelete {
        key: String,
    },
    IncomingCall {
        caller_name: String,
        phone_number: String,
        call_state: i64,
    },
    AppRelay {
        title: String,
        url: String,
        package_name: Option<String>,
    },
    Unknown {
        topic: String,
        raw_payload: String,
    },
}

impl DbsEnvelope {
    pub fn from_json_str(raw: &str) -> Result<Self> {
        Ok(serde_json::from_str(raw)?)
    }

    pub fn parse_event(&self) -> Result<DataBusEvent> {
        let inner: Value = serde_json::from_str(&self.dbs_msg_payload)?;
        let topic = self.dbs_msg_topic.dbs_topic_name.as_str();

        if topic == TOPIC_MAC_CONNECT {
            let key = inner.get("key").and_then(Value::as_str).unwrap_or_default();
            match key {
                "clipboard_data" => {
                    let nested_val: Option<Value> = inner
                        .get("value")
                        .and_then(Value::as_str)
                        .and_then(|s| serde_json::from_str::<Value>(s).ok());
                    let content = inner
                        .pointer("/data/text/content")
                        .or_else(|| inner.pointer("/value/data/text/content"))
                        .or_else(|| {
                            nested_val
                                .as_ref()
                                .and_then(|v| v.pointer("/data/text/content"))
                        })
                        .and_then(Value::as_str)
                        .ok_or(ProtoError::MissingField("data.text.content"))?;
                    return Ok(DataBusEvent::ClipboardText {
                        content: content.to_string(),
                    });
                }
                "incallui_info" => {
                    let val = inner.get("value").unwrap_or(&Value::Null);
                    return Ok(DataBusEvent::IncomingCall {
                        caller_name: val
                            .get("callerName")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        phone_number: val
                            .get("phoneNumber")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        call_state: val.get("callState").and_then(Value::as_i64).unwrap_or(0),
                    });
                }
                "Notice_AppRelay" | "Notice_MaterialFlow" => {
                    let val = inner.get("value").unwrap_or(&Value::Null);
                    let url = val
                        .get("url")
                        .and_then(Value::as_str)
                        .ok_or(ProtoError::MissingField("value.url"))?;
                    return Ok(DataBusEvent::AppRelay {
                        title: val
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        url: url.to_string(),
                        package_name: val
                            .get("packageName")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    });
                }
                "VerificationCode" => {
                    let val = inner.get("value").unwrap_or(&inner);
                    let code = val
                        .get("code")
                        .or_else(|| val.get("verificationCode"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| {
                            val.get("content")
                                .and_then(Value::as_str)
                                .and_then(extract_smart_otp)
                        });
                    let title = val
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("Verification Code")
                        .to_string();
                    let content = val
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    return Ok(DataBusEvent::NotificationAdd {
                        key: format!("otp:{}", code.as_deref().unwrap_or("unknown")),
                        package_name: val
                            .get("packageName")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        app_name: Some("Verification Code".into()),
                        title,
                        content,
                        otp_code: code,
                        small_icon_b64: None,
                    });
                }
                _ => {}
            }
        }

        if topic == TOPIC_NOTIFY_PUB {
            match inner.get("type").and_then(Value::as_str) {
                Some("HeySynergy_Notification_Add") => {
                    let key = inner
                        .pointer("/notification/key")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let package_name = inner
                        .pointer("/notification/packageName")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let app_name = inner
                        .pointer("/headerView/appName")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let title = inner
                        .pointer("/contractedChild/contractedTitle")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let content = inner
                        .pointer("/contractedChild/contractedContent")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let small_icon_b64 = inner
                        .pointer("/headerView/smallIconByteStr")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_string);
                    let otp_code = extract_smart_otp(&format!("{title} {content}"));

                    return Ok(DataBusEvent::NotificationAdd {
                        key,
                        package_name,
                        app_name,
                        title,
                        content,
                        otp_code,
                        small_icon_b64,
                    });
                }
                Some("HeySynergy_Notification_Delete") => {
                    let key = inner
                        .pointer("/notification/key")
                        .or_else(|| inner.get("key"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    return Ok(DataBusEvent::NotificationDelete { key });
                }
                _ => {}
            }
        }

        Ok(DataBusEvent::Unknown {
            topic: self.dbs_msg_topic.dbs_topic_name.clone(),
            raw_payload: self.dbs_msg_payload.clone(),
        })
    }
}

/// Extract a 4–8 digit OTP code when OTP context keywords (VI/EN/ZH) are present,
/// avoiding dates, timestamps, and phone numbers.
pub fn extract_smart_otp(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    const KEYWORDS: &[&str] = &[
        "mã xác",
        "ma xac",
        "xác thực",
        "xac thuc",
        "mã bảo mật",
        "ma bao mat",
        "mã otp",
        "ma otp",
        "otp",
        "verification",
        "passcode",
        "security code",
        "验证码",
    ];
    if !KEYWORDS.iter().any(|kw| lower.contains(kw)) {
        return None;
    }

    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let end = i;
            let len = end - start;
            if !(4..=8).contains(&len) {
                continue;
            }
            let prev = if start > 0 {
                Some(bytes[start - 1])
            } else {
                None
            };
            let next = bytes.get(end).copied();

            // Skip dates (28/12/2026, 2026-12-28), timestamps (16:05), phone prefixes (+84, 09-...).
            if matches!(prev, Some(b'/' | b'-' | b':' | b'+' | b'.'))
                || matches!(next, Some(b'/' | b'-' | b':'))
            {
                continue;
            }
            // Skip likely Vietnamese/local phone prefixes starting with 0 when 7-8 digits.
            let token = &text[start..end];
            if len >= 7 && token.starts_with('0') {
                continue;
            }
            return Some(token.to_string());
        } else {
            i += 1;
        }
    }
    None
}

/// Feature toggle state synchronized via `Oplus_MacConnect.switchStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataBusSwitches {
    pub clipboard: bool,
    pub notifications: bool,
    pub incoming_call: bool,
    pub app_relay: bool,
}

impl Default for DataBusSwitches {
    fn default() -> Self {
        Self {
            clipboard: true,
            notifications: true,
            incoming_call: true,
            app_relay: true,
        }
    }
}

/// Build a standard ColorOS `msg_normal_topic_data` DataBus envelope for `topic`.
pub fn topic_data_json(topic: &str, payload_json: &str) -> String {
    json!({
        "dbs_msg_topic": {
            "dbs_topic_name": topic,
            "dbs_topic_tag": 0
        },
        "dbs_msg_to_device": "",
        "dbs_msg_priority": 1,
        "dbs_msg_type": "msg_normal_topic_data",
        "dbs_msg_id": "default",
        "dbs_msg_encrypt": true,
        "dbs_msg_payload": payload_json,
    })
    .to_string()
}

/// Build an outbound `Oplus_MacConnect.switchStatus` DBS JSON envelope.
pub fn build_switch_status_envelope(switches: &DataBusSwitches) -> Value {
    let payload = json!({
        "key": "switchStatus",
        "value": {
            "Notice_ClipBoard": switches.clipboard,
            "Notice_CrossDevice": switches.notifications,
            "Notice_IncomingCall": switches.incoming_call,
            "Notice_AppRelay": switches.app_relay,
        }
    })
    .to_string();
    serde_json::from_str(&topic_data_json(TOPIC_MAC_CONNECT, &payload)).expect("valid switch json")
}

/// Build an outbound `Oplus_MacConnect` `clipboard_data` DBS JSON envelope for PC -> Phone sync.
/// Matches ColorOS 17 Windows peer wire format (`source: "windows"`, `crossdeviceClipboardVersion: "1000"`).
pub fn build_clipboard_text_envelope(content: &str) -> String {
    let ts_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let data = json!({
        "data": {
            "files": null,
            "html": null,
            "htmlData": null,
            "image": null,
            "text": {
                "content": content,
                "encoding": "UTF-8"
            }
        },
        "source": "windows",
        "timestamp": ts_ms,
        "crossdeviceClipboardVersion": "1000",
    });
    let inner = json!({
        "key": "clipboard_data",
        "value": data.to_string(),
    })
    .to_string();
    topic_data_json(TOPIC_MAC_CONNECT, &inner)
}

/// Build the 3 ordered Notification Subscriber bootstrap envelopes (`Delete` -> `Add` -> `Error`)
/// required to activate phone notification push on `Oplus_HeySynergy_PcConnect_SyncNotification_Publisher`.
pub fn build_notification_subscriber_bootstrap() -> Vec<String> {
    [
        "HeySynergy_Notification_Delete",
        "HeySynergy_Notification_Add",
        "HeySynergy_Notification_Error",
    ]
    .into_iter()
    .map(|event_type| {
        topic_data_json(
            TOPIC_NOTIFY_SUB,
            &json!({ "key": event_type, "value": "" }).to_string(),
        )
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_dbs_fixtures_and_smart_otp() {
        let clip = include_str!("../../../fixtures/dbs_clipboard_text.json");
        let ev = DbsEnvelope::from_json_str(clip)
            .expect("clip env")
            .parse_event()
            .expect("clip ev");
        assert_eq!(
            ev,
            DataBusEvent::ClipboardText {
                content: "Hello from OPPO Find X8!".into()
            }
        );

        let otp_vi = include_str!("../../../fixtures/dbs_notification_otp_vi.json");
        let ev = DbsEnvelope::from_json_str(otp_vi)
            .expect("otp env")
            .parse_event()
            .expect("otp ev");
        assert_eq!(
            ev,
            DataBusEvent::NotificationAdd {
                key: "0|com.android.mms|101|null|1000".into(),
                package_name: Some("com.android.mms".into()),
                app_name: Some("Tin nhan".into()),
                title: "Vietcombank".into(),
                content: "Ma xac thuc giao dich cua quy khach la 482910. Khong chia se ma OTP nay cho bat ky ai. Ngay 28/12/2026 luc 16:05.".into(),
                otp_code: Some("482910".into()),
                small_icon_b64: None,
            }
        );

        let call = include_str!("../../../fixtures/dbs_incallui_info.json");
        let ev = DbsEnvelope::from_json_str(call)
            .expect("call env")
            .parse_event()
            .expect("call ev");
        assert_eq!(
            ev,
            DataBusEvent::IncomingCall {
                caller_name: "Anh Minh".into(),
                phone_number: "+84901234567".into(),
                call_state: 1,
            }
        );

        let relay = include_str!("../../../fixtures/dbs_app_relay.json");
        let ev = DbsEnvelope::from_json_str(relay)
            .expect("relay env")
            .parse_event()
            .expect("relay ev");
        assert_eq!(
            ev,
            DataBusEvent::AppRelay {
                title: "GitHub - oplus-ultra".into(),
                url: "https://github.com/ruyan-lyu/oplus-ultra".into(),
                package_name: Some("com.android.chrome".into()),
            }
        );
    }

    #[test]
    fn outbound_clipboard_and_notification_delete_roundtrip() {
        let wire = build_clipboard_text_envelope("Copied from Hyprland");
        let ev = DbsEnvelope::from_json_str(&wire)
            .expect("env")
            .parse_event()
            .expect("ev");
        assert_eq!(
            ev,
            DataBusEvent::ClipboardText {
                content: "Copied from Hyprland".into()
            }
        );

        let del = json!({
            "dbs_msg_topic": { "dbs_topic_name": TOPIC_NOTIFY_PUB, "dbs_topic_tag": 0 },
            "dbs_msg_type": "msg_normal_topic_data",
            "dbs_msg_encrypt": 0,
            "dbs_msg_payload": json!({
                "type": "HeySynergy_Notification_Delete",
                "notification": { "key": "0|com.android.mms|101|null|1000" }
            }).to_string()
        })
        .to_string();
        assert_eq!(
            DbsEnvelope::from_json_str(&del)
                .expect("del env")
                .parse_event()
                .expect("del ev"),
            DataBusEvent::NotificationDelete {
                key: "0|com.android.mms|101|null|1000".into()
            }
        );

        let sub = build_notification_subscriber_bootstrap();
        assert_eq!(sub.len(), 3);
        assert!(sub[0].contains("HeySynergy_Notification_Delete"));
        assert!(sub[1].contains("HeySynergy_Notification_Add"));
        assert!(sub[2].contains("HeySynergy_Notification_Error"));

        let sw = DataBusSwitches {
            clipboard: true,
            notifications: false,
            incoming_call: true,
            app_relay: false,
        };
        let sw_env = build_switch_status_envelope(&sw);
        let payload = sw_env["dbs_msg_payload"].as_str().unwrap();
        assert!(payload.contains("\"switchStatus\""));
        assert!(payload.contains("\"Notice_ClipBoard\":true"));
        assert!(payload.contains("\"Notice_CrossDevice\":false"));
    }

    #[test]
    fn smart_otp_rejects_dates_times_and_phone_numbers() {
        assert_eq!(
            extract_smart_otp("Your OTP on 28/12/2026 at 16:05 is 938271."),
            Some("938271".into())
        );
        assert_eq!(
            extract_smart_otp("Mã xác thực: 2026-12-28 16:05 gọi +84901234567 hoặc 09123456"),
            None
        );
        assert_eq!(extract_smart_otp("验证码：604912，5分钟内有效"), Some("604912".into()));
        assert_eq!(extract_smart_otp("Số đơn hàng 482910 đã giao"), None);
    }
}
