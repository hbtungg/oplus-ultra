use oplus_core_proto::databus::{DataBusEvent, DbsEnvelope, extract_smart_otp};
use oplus_core_proto::oshare::{FileMonitorEvent, live_edit_local_filename, parse_file_monitor};
use oplus_core_proto::panta::{
    ConnectionState, OafTransportHeader, is_valid_dynamic_session_id, normalize_device_id,
};
use oplus_core_proto::scp::{
    SCP_FLAG_BUSINESS, SCP_FLAG_ENCRYPTED, SCP_FLAG_RESPONSE, ScpFrameHeader,
};
use oplus_core_proto::sdp::{DeviceType, SdpMethod, SdpPacket};

#[test]
fn parse_sdp_announce_fixture_and_roundtrip() {
    let raw = include_str!("../../../fixtures/sdp_announce_phone.txt");
    let pkt = SdpPacket::parse(raw).expect("valid SDP ANNOUNCE");
    assert_eq!(pkt.method, SdpMethod::Announce);
    assert_eq!(pkt.pdid, "A1B2C3D4E5F6");
    assert_eq!(pkt.device_type, DeviceType::Phone);
    assert_eq!(pkt.device_name, "OPPO Find X8");
    assert_eq!(pkt.csp_port, 10152);
    assert_eq!(pkt.dsp_port, 10151);

    let wire = pkt.to_wire();
    let reparsed = SdpPacket::parse(&wire).expect("roundtrip SDP");
    assert_eq!(pkt, reparsed);
}

#[test]
fn scp_header_encode_decode_roundtrip() {
    let hdr = ScpFrameHeader::new(
        SCP_FLAG_BUSINESS | SCP_FLAG_ENCRYPTED | SCP_FLAG_RESPONSE,
        512,
    );
    assert!(hdr.is_business());
    assert!(hdr.is_encrypted());
    assert!(hdr.is_response());

    let encoded = hdr.encode();
    let decoded = ScpFrameHeader::decode(&encoded).expect("valid SCP header");
    assert_eq!(decoded, hdr);
}

#[test]
fn panta_oaf_header_and_state_machine() {
    // Session 140 encodes first byte as 0x02 (known EPI 0x02 demux hazard)
    let hdr = OafTransportHeader {
        version: 0,
        has_control_header: false,
        session_id: 140,
        control: 0,
    };
    let wire = hdr.encode().expect("valid session_id");
    assert_eq!(wire, [0x02, 0x30]);
    assert_eq!(OafTransportHeader::decode(wire), hdr);

    assert!(!is_valid_dynamic_session_id(31));
    assert!(is_valid_dynamic_session_id(32));
    assert!(is_valid_dynamic_session_id(1023));
    assert!(!is_valid_dynamic_session_id(1024));
    assert_eq!(normalize_device_id("a1b2c3d4e5f6"), "A1B2C3D4E5F6");

    assert!(ConnectionState::Disconnected.can_transition_to(ConnectionState::Discovering));
    assert!(ConnectionState::Handshaking.can_transition_to(ConnectionState::DbrPending));
    assert!(ConnectionState::DbrPending.can_transition_to(ConnectionState::Ready));
    assert!(!ConnectionState::Disconnected.can_transition_to(ConnectionState::Ready));
}

#[test]
fn parse_databus_clipboard_otp_call_and_relay_fixtures() {
    let clip_raw = include_str!("../../../fixtures/dbs_clipboard_text.json");
    let clip_env = DbsEnvelope::from_json_str(clip_raw).expect("valid DBS clipboard");
    assert_eq!(
        clip_env.parse_event().expect("clipboard event"),
        DataBusEvent::ClipboardText {
            content: "Hello from OPPO Find X8!".into(),
        }
    );

    let otp_raw = include_str!("../../../fixtures/dbs_notification_otp_vi.json");
    let otp_env = DbsEnvelope::from_json_str(otp_raw).expect("valid DBS notification");
    match otp_env.parse_event().expect("notification event") {
        DataBusEvent::NotificationAdd {
            title, otp_code, ..
        } => {
            assert_eq!(title, "Vietcombank");
            assert_eq!(otp_code.as_deref(), Some("482910"));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // Ensure dates and phone numbers without OTP keywords are not falsely matched
    assert_eq!(extract_smart_otp("Hen gap ngay 28/12/2026 luc 16:05"), None);
    assert_eq!(
        extract_smart_otp("Your verification code is 739204 (call +84901234567)"),
        Some("739204".into())
    );
    assert_eq!(
        extract_smart_otp("您的验证码为 881203，5分钟内有效"),
        Some("881203".into())
    );

    let call_raw = include_str!("../../../fixtures/dbs_incallui_info.json");
    let call_env = DbsEnvelope::from_json_str(call_raw).expect("valid DBS call");
    assert_eq!(
        call_env.parse_event().expect("call event"),
        DataBusEvent::IncomingCall {
            caller_name: "Anh Minh".into(),
            phone_number: "+84901234567".into(),
            call_state: 1,
        }
    );

    let relay_raw = include_str!("../../../fixtures/dbs_app_relay.json");
    let relay_env = DbsEnvelope::from_json_str(relay_raw).expect("valid DBS relay");
    assert_eq!(
        relay_env.parse_event().expect("relay event"),
        DataBusEvent::AppRelay {
            title: "GitHub - oplus-ultra".into(),
            url: "https://github.com/ruyan-lyu/oplus-ultra".into(),
            package_name: Some("com.android.chrome".into()),
        }
    );
}

#[test]
fn parse_oshare_file_monitor_pair_and_live_edit_extension() {
    let thumb_raw = include_str!("../../../fixtures/oshare_file_monitor_thumb_notify1.json");
    match parse_file_monitor(thumb_raw).expect("notify 1 thumbnail") {
        FileMonitorEvent::Thumbnail {
            file_path,
            webp_bytes,
        } => {
            assert_eq!(
                file_path,
                "/storage/emulated/0/DCIM/Camera/IMG_20261228_160501.jpg"
            );
            assert_eq!(&webp_bytes[0..4], b"RIFF");
            assert_eq!(&webp_bytes[8..12], b"WEBP");
            assert_eq!(&webp_bytes[12..16], &[0xff, 0xd8, 0x7f, 0x80]);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let meta_raw = include_str!("../../../fixtures/oshare_file_monitor_meta_notify6.json");
    match parse_file_monitor(meta_raw).expect("notify 6 metadata") {
        FileMonitorEvent::Metadata(meta) => {
            assert_eq!(meta.file_name, "IMG_20261228_160501");
            assert_eq!(meta.file_format.as_deref(), Some("jpg"));
            assert_eq!(meta.file_size, 3482910);
            assert_eq!(
                live_edit_local_filename(&meta.file_name, &meta.file_path),
                "IMG_20261228_160501.jpg"
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }

    assert_eq!(
        live_edit_local_filename("notes_2026", "/storage/emulated/0/Documents/notes_2026.md"),
        "notes_2026.md"
    );
}
