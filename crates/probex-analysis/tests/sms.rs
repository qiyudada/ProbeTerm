//! Port of tests/test_sms_pdu_codec.py.

use chrono::{Datelike, Timelike};
use probex_analysis::sms::{
    decode_pdu, encode_address, encode_pdu, gsm7_pack, gsm7_unpack, is_gsm7_text,
};

#[test]
fn is_gsm7_text_ascii() {
    assert!(is_gsm7_text("Hello World"));
}

#[test]
fn is_gsm7_text_chinese() {
    assert!(!is_gsm7_text("你好"));
    assert!(!is_gsm7_text("Hello你好"));
}

#[test]
fn is_gsm7_text_gsm_special() {
    assert!(is_gsm7_text("@\u{a3}$\u{a5}"));
    for text in ["{hello}", "\\", "|", "~", "^"] {
        assert!(is_gsm7_text(text), "{text}");
    }
}

#[test]
fn gsm7_round_trip() {
    for text in [
        "Hello",
        "Hello World!",
        "Test@123",
        "hello world",
        "abc",
        "{hello}",
        "|test|",
        "~^\\{}[]",
        "The quick brown fox jumps over the lazy dog",
    ] {
        let (packed, septets, fill) = gsm7_pack(text).unwrap();
        assert_eq!(gsm7_unpack(&packed, septets, fill), text);
    }
}

#[test]
fn encode_pdu_gsm7() {
    let result = encode_pdu("8613800138000", "Hello", "", 0, None).unwrap();
    assert_eq!(result.tp_dcs, 0x00);
    assert_eq!(result.tp_dcs_label, "GSM 7-bit default alphabet");
    assert_eq!(result.tp_mr, 0);
    assert_eq!(result.smsc_hex, "00");
    assert_eq!(result.pdu.len() % 2, 0);
    assert!(result.pdu.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn encode_pdu_ucs2() {
    let result = encode_pdu("8613800138000", "你好", "", 0, None).unwrap();
    assert_eq!(result.tp_dcs, 0x08);
    assert_eq!(result.tp_dcs_label, "UCS-2 (16-bit)");
    assert_eq!(result.pdu.len() % 2, 0);
}

#[test]
fn encode_pdu_with_smsc() {
    let result = encode_pdu("8613800138000", "Hello", "+8613012345000", 0, None).unwrap();
    assert_ne!(result.smsc_hex, "00");
    assert!(result.smsc_hex.len() >= 2);
}

#[test]
fn encode_pdu_force_dcs() {
    let result = encode_pdu("8613800138000", "Hello", "", 0, Some(0x08)).unwrap();
    assert_eq!(result.tp_dcs, 0x08);
    assert_eq!(result.tp_dcs_label, "UCS-2 (16-bit)");
}

#[test]
fn encode_pdu_with_plus_sign_and_spaces() {
    let result = encode_pdu("+8613800138000", "Test", "", 0, None).unwrap();
    assert_eq!(result.tp_dcs, 0x00);
    assert_eq!(result.pdu.len() % 2, 0);
    assert_eq!(
        encode_pdu("+86 138 0013 8000", "Test", "", 0, None)
            .unwrap()
            .tp_dcs,
        0
    );
}

#[test]
fn encode_address_international() {
    let result = encode_address("8613800138000", 0x91).unwrap();
    assert_eq!(result[0] as usize, "8613800138000".len());
    assert_eq!(result[1], 0x91);
    assert_eq!(encode_address("+8613800138000", 0x91).unwrap()[0], 13);
}

const SMSC: &str = "0D91683110325400F0";
const OA: &str = "0D91683108108300F0";
const SCTS: &str = "26071014300040";

fn build_deliver(text: &str, dcs: &str, scts: &str) -> String {
    let (ud_hex, udl) = if dcs == "08" {
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        (hex::encode_upper(&bytes), bytes.len())
    } else {
        let (packed, septets, _) = gsm7_pack(text).unwrap();
        (hex::encode_upper(packed), septets)
    };
    format!("{SMSC}00{OA}00{dcs}{scts}{udl:02X}{ud_hex}")
}

#[test]
fn decode_gsm7() {
    let result = decode_pdu(&build_deliver("Hello", "00", SCTS)).unwrap();
    assert_eq!(result.text, "Hello");
    assert_eq!(result.sender, "+8613800138000");
    assert_eq!(result.smsc, "+8613012345000");
    assert_eq!(result.tp_dcs, 0);
    assert_eq!(result.tp_dcs_label, "GSM 7-bit default alphabet");
    assert_eq!(
        decode_pdu(&build_deliver("{hello}", "00", SCTS))
            .unwrap()
            .text,
        "{hello}"
    );
    assert_eq!(
        decode_pdu(&build_deliver("@123", "00", SCTS)).unwrap().text,
        "@123"
    );
}

#[test]
fn scts_is_utc() {
    let result = decode_pdu(&build_deliver("Hi", "00", SCTS)).unwrap();
    assert_eq!(
        (
            result.scts.year(),
            result.scts.month(),
            result.scts.day(),
            result.scts.hour(),
            result.scts.minute()
        ),
        (2026, 7, 10, 6, 30)
    );
    assert_eq!(result.to_json()["scts"], "2026-07-10T06:30:00+00:00");
}

#[test]
fn decode_ucs2() {
    let result = decode_pdu(&build_deliver("你好", "08", SCTS)).unwrap();
    assert_eq!(result.text, "你好");
    assert_eq!(result.tp_dcs, 0x08);
    assert_eq!(result.tp_dcs_label, "UCS-2 (16-bit)");
    assert_eq!(
        decode_pdu(&build_deliver("ABC123", "08", SCTS))
            .unwrap()
            .text,
        "ABC123"
    );
}

#[test]
fn decode_strips_at_prefixes() {
    let hello = build_deliver("Hello", "00", SCTS);
    let result = decode_pdu(&format!("+CMGL: 1,1,,26\r\n{hello}")).unwrap();
    assert_eq!(result.text, "Hello");
    assert_eq!(result.sender, "+8613800138000");
    let hi = build_deliver("Hi", "00", SCTS);
    assert_eq!(
        decode_pdu(&format!("+CMGL: 1,1,\"REC READ\",26\r\n{hi}"))
            .unwrap()
            .text,
        "Hi"
    );
    let test = build_deliver("Test", "00", SCTS);
    assert_eq!(
        decode_pdu(&format!("+CMGR: 1,,26\r\n{test}")).unwrap().text,
        "Test"
    );
    let x = build_deliver("X", "00", SCTS);
    assert_eq!(
        decode_pdu(&format!("+CMGL: 1,1,,26\n{x}")).unwrap().text,
        "X"
    );
}

#[test]
fn scts_timezones() {
    for (scts, hour) in [
        ("26071014300040", 6),
        ("26071014300048", 22),
        ("26071014300000", 14),
        ("26071014300020", 10),
        ("26071014300004", 13),
    ] {
        let result = decode_pdu(&build_deliver("Hi", "00", scts)).unwrap();
        assert_eq!(result.scts.hour(), hour, "{scts}");
        assert_eq!(result.scts.minute(), 30);
    }
}

#[test]
fn udh_skip_basic() {
    let udh = "050003010201";
    let (packed, septets, _) = gsm7_pack("Hi").unwrap();
    let udl = (6 * 8_usize).div_ceil(7) + septets;
    let pdu = format!(
        "{SMSC}40{OA}0000{SCTS}{udl:02X}{udh}{}",
        hex::encode_upper(packed)
    );
    assert_eq!(decode_pdu(&pdu).unwrap().text, "Hi");
}

#[test]
fn decode_errors() {
    assert!(decode_pdu("").is_err());
    assert!(decode_pdu("ZZZZ").is_err());
    assert!(decode_pdu("079").is_err());
    let encoded = encode_pdu("8613800138000", "Hello", "+8613012345000", 0, None).unwrap();
    let err = decode_pdu(&encoded.pdu).unwrap_err();
    assert!(err.message.contains("SMS-SUBMIT"));
}

#[test]
fn encode_edge_cases() {
    assert_eq!(
        encode_pdu("8613800138000", "中\x00test", "", 0, None)
            .unwrap()
            .tp_dcs,
        0x08
    );
    assert_eq!(
        encode_pdu("8613800138000", &"A".repeat(160), "", 0, None)
            .unwrap()
            .tp_udl,
        160
    );
    assert_eq!(
        encode_pdu("8613800138000", "{", "", 0, None)
            .unwrap()
            .tp_udl,
        2
    );
}
