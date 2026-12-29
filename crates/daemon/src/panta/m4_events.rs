//! Milestone M4 DataBus event handlers:
//! - OTP 1-click copy (`VerificationCode` + smart notification OTP extraction)
//! - Incoming Call notifications (`incallui_info`)
//! - App Relay / Material Flow handoff (`Notice_AppRelay` / `Notice_MaterialFlow`)

#[cfg(all(target_os = "linux", not(test)))]
use std::sync::Arc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(all(target_os = "linux", not(test)))]
use tracing::warn;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtpPayload {
    pub code: String,
    pub title: String,
    pub content: String,
    pub app_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingCallInfo {
    pub caller_name: String,
    pub phone_number: String,
    /// `"ringing"`, `"active"`, or `"ended"`.
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRelayInfo {
    pub app_name: String,
    pub title: String,
    pub url: Option<String>,
    pub package_name: String,
}

fn parse_kv_value_json(plain: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(plain).ok()?;
    let outer: Value = serde_json::from_str(text).ok()?;
    if let Some(inner_str) = outer.get("value").and_then(Value::as_str)
        && let Ok(inner) = serde_json::from_str::<Value>(inner_str)
    {
        return Some(inner);
    }
    if let Some(inner_obj) = outer.get("value").filter(|v| v.is_object()) {
        return Some(inner_obj.clone());
    }
    Some(outer)
}

/// Parses an O+ Connect `VerificationCode` DataBus message.
pub fn parse_verification_code(plain: &[u8]) -> Option<OtpPayload> {
    let v = parse_kv_value_json(plain)?;
    let code = v
        .get("verification_code")
        .or_else(|| v.get("verificationCode"))
        .or_else(|| v.get("code"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 12)?
        .to_string();
    let title = v
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Verification Code")
        .to_string();
    let content = v
        .get("content")
        .or_else(|| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let app_name = v
        .get("appName")
        .or_else(|| v.get("label"))
        .and_then(Value::as_str)
        .unwrap_or("Phone")
        .to_string();
    Some(OtpPayload {
        code,
        title,
        content,
        app_name,
    })
}

/// Extracts a 4–8 digit OTP code from an ordinary SMS/notification when OTP
/// keywords (Vietnamese, English, or Chinese) are present.
pub fn extract_otp_from_notification(title: &str, content: &str) -> Option<String> {
    let combined = format!("{title} {content}");
    let lower = combined.to_ascii_lowercase();
    let has_keyword = lower.contains("otp")
        || lower.contains("verification")
        || lower.contains("verify")
        || lower.contains("passcode")
        || lower.contains("security code")
        || lower.contains("login code")
        || lower.contains("auth code")
        || lower.contains("ma xac")
        || combined.to_lowercase().contains("mã xác")
        || combined.to_lowercase().contains("xác thực")
        || combined.to_lowercase().contains("mã bảo mật")
        || combined.to_lowercase().contains("mã otp")
        || combined.contains("验证码")
        || combined.contains("校验码");
    if !has_keyword {
        return None;
    }

    // Scan digit runs of length 4..=8 that are not part of a date (YYYY-MM-DD / DD/MM/YYYY)
    // or a phone number (prefixed by '+' or longer than 8 digits).
    let bytes = combined.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let len = i - start;
            if (4..=8).contains(&len) {
                let prev = if start > 0 { Some(bytes[start - 1]) } else { None };
                let next = bytes.get(i).copied();
                let is_date_or_phone = matches!(prev, Some(b'+') | Some(b'/') | Some(b'-'))
                    || matches!(next, Some(b'/') | Some(b'-'));
                if !is_date_or_phone {
                    return Some(combined[start..i].to_string());
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Parses an O+ Connect `incallui_info` DataBus message.
pub fn parse_incoming_call(plain: &[u8]) -> Option<IncomingCallInfo> {
    let v = parse_kv_value_json(plain)?;
    let caller_name = v
        .get("callerName")
        .or_else(|| v.get("contactName"))
        .or_else(|| v.get("name"))
        .or_else(|| v.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let phone_number = v
        .get("phoneNumber")
        .or_else(|| v.get("number"))
        .or_else(|| v.get("phone"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if caller_name.is_empty() && phone_number.is_empty() {
        return None;
    }

    let raw_state = v
        .get("callState")
        .or_else(|| v.get("state"))
        .or_else(|| v.get("status"))
        .map(|val| match val {
            Value::String(s) => s.to_ascii_lowercase(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        })
        .unwrap_or_default();

    let state = match raw_state.as_str() {
        "0" | "idle" | "ended" | "disconnected" | "hangup" => "ended",
        "2" | "active" | "offhook" | "answered" => "active",
        _ => "ringing",
    }
    .to_string();

    Some(IncomingCallInfo {
        caller_name,
        phone_number,
        state,
    })
}

/// Parses an O+ Connect `Notice_AppRelay` / `Notice_MaterialFlow` DataBus message.
pub fn parse_app_relay(plain: &[u8]) -> Option<AppRelayInfo> {
    let v = parse_kv_value_json(plain)?;
    let url = v
        .get("url")
        .or_else(|| v.get("uri"))
        .or_else(|| v.get("link"))
        .or_else(|| v.get("webUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
        .map(ToOwned::to_owned);
    let title = v
        .get("title")
        .or_else(|| v.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let app_name = v
        .get("appName")
        .or_else(|| v.get("label"))
        .and_then(Value::as_str)
        .unwrap_or("App Relay")
        .trim()
        .to_string();
    let package_name = v
        .get("packageName")
        .or_else(|| v.get("pkgName"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    if url.is_none() && title.is_empty() && package_name.is_empty() {
        return None;
    }
    Some(AppRelayInfo {
        app_name,
        title,
        url,
        package_name,
    })
}

/// Displays a D-Bus notification with a 1-click **Copy OTP** action button.
pub fn show_otp_notification(otp: &OtpPayload) {
    #[cfg(all(target_os = "linux", not(test)))]
    {
        let Ok(rt_handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let code = otp.code.clone();
        let summary = format!("OTP Code: {}", otp.code);
        let body = if !otp.content.is_empty() {
            otp.content.clone()
        } else if !otp.title.is_empty() {
            otp.title.clone()
        } else {
            format!("From {}", otp.app_name)
        };
        let _ = std::thread::Builder::new()
            .name("oplus-otp-notify".into())
            .spawn(move || {
                let mut notif = notify_rust::Notification::new();
                notif
                    .appname("OPLUS Connect")
                    .summary(&summary)
                    .body(&body)
                    .urgency(notify_rust::Urgency::Normal)
                    .timeout(notify_rust::Timeout::Milliseconds(15_000))
                    .action("copy_otp", &format!("Copy {}", code));
                match notif.show() {
                    Ok(handle) => {
                        handle.wait_for_action(|action| {
                            if action == "copy_otp" {
                                let code_arc = Arc::new(code.clone());
                                rt_handle.spawn(async move {
                                    if crate::platform::clipboard::write_text_async(
                                        Arc::clone(&code_arc),
                                    )
                                    .await
                                    {
                                        let copied = code_arc.to_string();
                                        let _ = std::thread::Builder::new()
                                            .name("oplus-otp-copied".into())
                                            .spawn(move || {
                                                let _ = notify_rust::Notification::new()
                                                    .appname("OPLUS Connect")
                                                    .summary("OTP Copied")
                                                    .body(&copied)
                                                    .timeout(notify_rust::Timeout::Milliseconds(
                                                        2_500,
                                                    ))
                                                    .show();
                                            });
                                    }
                                });
                            }
                        });
                    }
                    Err(err) => warn!("OTP desktop notification failed: {}", err),
                }
            });
    }
    #[cfg(any(not(target_os = "linux"), test))]
    {
        let _ = otp;
    }
}

/// Displays a high-urgency D-Bus notification for an incoming phone call.
pub fn show_incoming_call_notification(call: &IncomingCallInfo) {
    #[cfg(all(target_os = "linux", not(test)))]
    {
        if call.state == "ended" {
            return;
        }
        let Ok(rt_handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let summary = if call.state == "active" {
            "Call in progress".to_string()
        } else {
            "Incoming call".to_string()
        };
        let body = match (call.caller_name.is_empty(), call.phone_number.is_empty()) {
            (false, false) => format!("{} ({})", call.caller_name, call.phone_number),
            (false, true) => call.caller_name.clone(),
            (true, false) => call.phone_number.clone(),
            (true, true) => "Unknown caller".to_string(),
        };
        let number = call.phone_number.clone();
        let _ = std::thread::Builder::new()
            .name("oplus-call-notify".into())
            .spawn(move || {
                let mut notif = notify_rust::Notification::new();
                notif
                    .appname("OPLUS Connect")
                    .summary(&summary)
                    .body(&body)
                    .urgency(notify_rust::Urgency::Critical)
                    .timeout(notify_rust::Timeout::Milliseconds(20_000));
                if !number.is_empty() {
                    notif.action("copy_number", "Copy Number");
                }
                match notif.show() {
                    Ok(handle) => {
                        handle.wait_for_action(|action| {
                            if action == "copy_number" && !number.is_empty() {
                                let num_arc = Arc::new(number.clone());
                                rt_handle.spawn(async move {
                                    let _ =
                                        crate::platform::clipboard::write_text_async(num_arc).await;
                                });
                            }
                        });
                    }
                    Err(err) => warn!("Incoming call desktop notification failed: {}", err),
                }
            });
    }
    #[cfg(any(not(target_os = "linux"), test))]
    {
        let _ = call;
    }
}

/// Displays a D-Bus notification for an App Relay handoff with 1-click Open / Copy Link.
pub fn show_app_relay_notification(relay: &AppRelayInfo) {
    #[cfg(all(target_os = "linux", not(test)))]
    {
        let Ok(rt_handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let summary = format!("App Relay — {}", relay.app_name);
        let body = if !relay.title.is_empty() {
            relay.title.clone()
        } else if let Some(ref u) = relay.url {
            u.clone()
        } else {
            relay.package_name.clone()
        };
        let url = relay.url.clone();
        let _ = std::thread::Builder::new()
            .name("oplus-relay-notify".into())
            .spawn(move || {
                let mut notif = notify_rust::Notification::new();
                notif
                    .appname("OPLUS Connect")
                    .summary(&summary)
                    .body(&body)
                    .timeout(notify_rust::Timeout::Milliseconds(12_000));
                if url.is_some() {
                    notif.action("open_url", "Open");
                    notif.action("copy_url", "Copy Link");
                }
                match notif.show() {
                    Ok(handle) => {
                        handle.wait_for_action(|action| {
                            let Some(ref target_url) = url else { return };
                            match action {
                                "open_url" => {
                                    let _ = std::process::Command::new("xdg-open")
                                        .arg(target_url)
                                        .stdin(std::process::Stdio::null())
                                        .stdout(std::process::Stdio::null())
                                        .stderr(std::process::Stdio::null())
                                        .spawn();
                                }
                                "copy_url" => {
                                    let url_arc = Arc::new(target_url.clone());
                                    rt_handle.spawn(async move {
                                        let _ =
                                            crate::platform::clipboard::write_text_async(url_arc)
                                                .await;
                                    });
                                }
                                _ => {}
                            }
                        });
                    }
                    Err(err) => warn!("App Relay desktop notification failed: {}", err),
                }
            });
    }
    #[cfg(any(not(target_os = "linux"), test))]
    {
        let _ = relay;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_verification_code_and_extracts_vietnamese_english_otp() {
        let raw = br#"{"key":"VerificationCode","value":"{\"verification_code\":\"482916\",\"title\":\"Bank\",\"content\":\"Ma OTP cua ban la 482916\"}"}"#;
        let parsed = parse_verification_code(raw).unwrap();
        assert_eq!(parsed.code, "482916");
        assert_eq!(parsed.title, "Bank");

        assert_eq!(
            extract_otp_from_notification("Techcombank", "Mã xác thực OTP của quý khách là 739104. Hiệu lực 2 phút."),
            Some("739104".to_string())
        );
        assert_eq!(
            extract_otp_from_notification("Google", "Your verification code is 884210"),
            Some("884210".to_string())
        );
        assert_eq!(
            extract_otp_from_notification("Calendar", "Meeting on 2026-12-28 at 14:30"),
            None
        );
    }

    #[test]
    fn parses_incoming_call_and_app_relay() {
        let call_raw = br#"{"key":"incallui_info","value":"{\"callerName\":\"Minh Anh\",\"phoneNumber\":\"+84901234567\",\"callState\":1}"}"#;
        let call = parse_incoming_call(call_raw).unwrap();
        assert_eq!(call.caller_name, "Minh Anh");
        assert_eq!(call.phone_number, "+84901234567");
        assert_eq!(call.state, "ringing");

        let relay_raw = br#"{"key":"Notice_AppRelay","value":"{\"appName\":\"Chrome\",\"title\":\"Rust Docs\",\"url\":\"https://doc.rust-lang.org\"}"}"#;
        let relay = parse_app_relay(relay_raw).unwrap();
        assert_eq!(relay.app_name, "Chrome");
        assert_eq!(relay.url.as_deref(), Some("https://doc.rust-lang.org"));
    }
}
