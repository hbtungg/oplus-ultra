use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Locale {
    #[default]
    Vietnamese,
    English,
}

impl Locale {
    pub fn text(self, key: &str) -> &'static str {
        if matches!(self, Locale::English) {
            return match key {
                "diagnostics.cause_separator" => ": ",
                "diagnostics.combined_separator" => "; ",
                "diagnostics.client.request_rejected" => "Device rejected the request",
                "diagnostics.reverse.dial_failed" => "Could not connect to the device: %{detail}",
                "device.connection_failed" => "Connection failed: %{detail}",
                _ => leak_key(key),
            };
        }
        match key {
            "diagnostics.cause_separator" => ": ",
            "diagnostics.combined_separator" => "; ",
            "diagnostics.client.request_rejected" => "Thiết bị đã từ chối yêu cầu",
            "diagnostics.client.daemon_unreachable" => "Không thể kết nối daemon nền",
            "diagnostics.client.daemon_socket_missing" => "Socket daemon chưa sẵn sàng",
            "diagnostics.reverse.busy" => "Đang có kết nối khác đang tiến hành",
            "diagnostics.reverse.already_connected" => "Thiết bị đã được kết nối",
            "diagnostics.reverse.dial_timeout" => "Hết thời gian kết nối tới điện thoại",
            "diagnostics.reverse.dial_failed" => "Không thể kết nối tới điện thoại: %{detail}",
            "diagnostics.reverse.approval_timeout" => "Hết thời gian chờ xác nhận trên điện thoại",
            "diagnostics.reverse.connection_rejected" => "Điện thoại đã từ chối kết nối",
            "diagnostics.reverse.ukey2_negotiation_failed" => "Bắt tay mã hóa UKEY2 thất bại",
            "diagnostics.reverse.secure_sync_rejected" => "Xác thực đồng bộ bị từ chối",
            "diagnostics.reverse.response_timeout" => "Điện thoại không phản hồi kịp thời",
            "device.connection_failed" => "Kết nối thất bại: %{detail}",
            "session.cast.idle" => "Sẵn sàng chiếu màn hình",
            "session.cast.probing" => "Đang kiểm tra bộ giải mã VA-API & PipeWire...",
            "session.cast.starting" => "Đang gửi yêu cầu chiếu màn hình tới điện thoại...",
            "session.cast.waiting" => "Đang chờ điện thoại xác nhận chiếu màn hình...",
            "session.cast.negotiating" => "Đang thiết lập luồng WebRTC H.264/H.265 & Audio...",
            "session.cast.displaying" => "Đang chiếu màn hình trực tiếp",
            "session.cast.stopping" => "Đang dừng chiếu màn hình...",
            "session.cast.failed" => "Chiếu màn hình thất bại",
            _ => leak_key(key),
        }
    }
}

fn leak_key(key: &str) -> &'static str {
    // Fallback for any untranslated diagnostic keys so error messages remain readable.
    let clean = key.rsplit('.').next().unwrap_or(key).replace('_', " ");
    Box::leak(clean.into_boxed_str())
}

#[derive(Debug, Clone)]
pub enum Message {
    Key(&'static str),
    Text(String),
    Diagnostic(Arc<anyhow::Error>),
}

impl From<&'static str> for Message {
    fn from(key: &'static str) -> Self {
        Self::Key(key)
    }
}

impl From<String> for Message {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl Message {
    pub fn render(&self, locale: Locale) -> String {
        match self {
            Self::Key(k) => locale.text(k).to_string(),
            Self::Text(t) => t.clone(),
            Self::Diagnostic(err) => crate::diagnostic::render(err, locale),
        }
    }
}
