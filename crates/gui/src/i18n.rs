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
            "diagnostics.client.daemon_unreachable" => "Không thể kết nối dịch vụ nền",
            "diagnostics.client.daemon_socket_missing" => "Socket dịch vụ nền chưa sẵn sàng",
            "diagnostics.client.runtime_dir_unavailable" => "Không xác định được thư mục runtime",
            "diagnostics.client.socket_connect_failed" => "Không thể kết nối tới socket dịch vụ nền",
            "diagnostics.client.devices_data_missing" => "Thiếu dữ liệu danh sách thiết bị",
            "diagnostics.client.status_data_missing" => "Thiếu dữ liệu trạng thái dịch vụ nền",
            "diagnostics.client.cast_receive_invalid" => "Phản hồi chiếu màn hình không hợp lệ",
            "diagnostics.client.cast_status_invalid" => "Trạng thái chiếu màn hình không hợp lệ",
            "diagnostics.client.expand_receive_invalid" => "Phản hồi mở rộng màn hình không hợp lệ",
            "diagnostics.client.expand_status_invalid" => "Trạng thái mở rộng màn hình không hợp lệ",
            "diagnostics.client.expand_status_data_missing" => "Thiếu dữ liệu mở rộng màn hình",
            "diagnostics.client.expand_status_payload_invalid" => "Dữ liệu mở rộng màn hình không hợp lệ",
            "diagnostics.client.kms_status_data_missing" => "Thiếu dữ liệu trạng thái KMS",
            "diagnostics.client.kms_status_invalid" => "Trạng thái KMS không hợp lệ",
            "diagnostics.client.kms_receive_data_missing" => "Thiếu dữ liệu phản hồi KMS",
            "diagnostics.client.kms_return_invalid" => "Kết quả trả về KMS không hợp lệ",
            "diagnostics.client.response_too_large" => "Phản hồi từ dịch vụ nền quá lớn",
            "diagnostics.client.response_invalid" => "Phản hồi từ dịch vụ nền không hợp lệ",
            "diagnostics.client.result_code_missing" => "Thiếu mã kết quả từ dịch vụ nền",
            "diagnostics.client.request_timeout" => "Hết thời gian chờ phản hồi từ dịch vụ nền",
            "diagnostics.client.ack_invalid" => "Phản hồi xác nhận không hợp lệ",
            "diagnostics.reverse.busy" => "Đang có kết nối khác đang tiến hành",
            "diagnostics.reverse.already_connected" => "Thiết bị đã được kết nối",
            "diagnostics.reverse.dial_timeout" => "Hết thời gian kết nối tới điện thoại",
            "diagnostics.reverse.dial_failed" => "Không thể kết nối tới điện thoại: %{detail}",
            "diagnostics.reverse.approval_timeout" => "Hết thời gian chờ xác nhận trên điện thoại",
            "diagnostics.reverse.ukey2_response_invalid" => "Phản hồi bắt tay UKEY2 không hợp lệ",
            "diagnostics.reverse.connection_rejected" => "Điện thoại đã từ chối kết nối",
            "diagnostics.reverse.ukey2_negotiation_failed" => "Bắt tay mã hóa UKEY2 thất bại",
            "diagnostics.reverse.ukey2_secret_missing" => "Thiếu khóa phiên UKEY2",
            "diagnostics.reverse.ksc_unavailable" => "Chưa có chứng chỉ KSC để xác thực",
            "diagnostics.reverse.secure_sync_unencrypted" => "Gói đồng bộ không được mã hóa",
            "diagnostics.reverse.secure_sync_invalid" => "Gói đồng bộ mã hóa không hợp lệ",
            "diagnostics.reverse.secure_sync_rejected" => "Xác thực đồng bộ bị từ chối",
            "diagnostics.reverse.sync_response_invalid" => "Phản hồi đồng bộ không hợp lệ",
            "diagnostics.reverse.sync_not_returned" => "Điện thoại không trả về dữ liệu đồng bộ",
            "diagnostics.reverse.sync_data_invalid" => "Dữ liệu đồng bộ không hợp lệ",
            "diagnostics.reverse.scp_response_invalid" => "Phản hồi SCP không hợp lệ",
            "diagnostics.reverse.scp_message_unexpected" => "Nhận gói SCP ngoài dự kiến",
            "diagnostics.reverse.send_failed" => "Gửi dữ liệu tới điện thoại thất bại",
            "diagnostics.reverse.response_timeout" => "Điện thoại không phản hồi kịp thời",
            "diagnostics.reverse.read_failed" => "Đọc dữ liệu từ điện thoại thất bại",
            "diagnostics.reverse.frame_too_long" => "Khung dữ liệu vượt quá kích thước cho phép",
            "diagnostics.cast.stopped" => "Phiên chiếu màn hình đã dừng: %{detail}",
            "diagnostics.cast.probe_thread_failed" => "Không thể kiểm tra bộ giải mã phần cứng",
            "diagnostics.cast.start_rejected" => "Điện thoại từ chối bắt đầu chiếu màn hình",
            "diagnostics.cast.listener_start_failed" => "Không thể mở cổng nhận luồng chiếu",
            "diagnostics.cast.stop_request_failed" => "Gửi yêu cầu dừng chiếu thất bại",
            "diagnostics.cast.input_queue_unavailable" => "Hàng đợi điều khiển chưa sẵn sàng",
            "diagnostics.cast.input_channel_closed" => "Kênh điều khiển đã đóng",
            "diagnostics.cast.connection_timeout" => "Hết thời gian chờ kết nối chiếu màn hình",
            "diagnostics.cast.listener_closed" => "Cổng nhận luồng chiếu đã đóng",
            "diagnostics.cast.connection_closed" => "Kết nối chiếu màn hình đã đóng",
            "diagnostics.cast.input_connection_closed" => "Kênh điều khiển đã ngắt kết nối",
            "diagnostics.cast.input_send_failed" => "Gửi tín hiệu điều khiển thất bại",
            "diagnostics.cast.sdp_missing" => "Thiếu dữ liệu SDP trong tín hiệu WebRTC",
            "diagnostics.cast.ice_mline_missing" => "Thiếu chỉ số mline trong ứng viên ICE",
            "diagnostics.cast.ice_mline_invalid" => "Chỉ số mline ICE không hợp lệ",
            "diagnostics.cast.ice_candidate_missing" => "Thiếu thông tin ứng viên ICE",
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
