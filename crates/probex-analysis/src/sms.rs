//! SMS PDU encode / decode per 3GPP TS 23.040 (`src/sms_pdu_codec.py`).
//!
//! Behaviour (including its quirks) follows the Python codec exactly: SCTS
//! semi-octets are read high nibble first, UDH stripping does not re-align the
//! septet stream, and `TP-UDL` is formatted with `{:02X}` even past 255.

use std::collections::HashMap;

use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use once_cell::sync::Lazy;
use serde_json::{json, Value};

/// GSM 7-bit default alphabet (3GPP TS 23.038); `None` at 0x1B (ESCAPE).
pub const GSM7_CHAR_FROM_SEPTET: [Option<char>; 128] = [
    Some('@'),
    Some('\u{a3}'),
    Some('$'),
    Some('\u{a5}'),
    Some('\u{e8}'),
    Some('\u{e9}'),
    Some('\u{f9}'),
    Some('\u{ec}'),
    Some('\u{f2}'),
    Some('\u{c7}'),
    Some('\n'),
    Some('\u{d8}'),
    Some('\u{f8}'),
    Some('\r'),
    Some('\u{c5}'),
    Some('\u{e5}'),
    Some('\u{394}'),
    Some('_'),
    Some('\u{3a6}'),
    Some('\u{393}'),
    Some('\u{39b}'),
    Some('\u{3a9}'),
    Some('\u{3a0}'),
    Some('\u{3a8}'),
    Some('\u{3a3}'),
    Some('\u{398}'),
    Some('\u{39e}'),
    None,
    Some('\u{c6}'),
    Some('\u{e6}'),
    Some('\u{df}'),
    Some('\u{c9}'),
    Some(' '),
    Some('!'),
    Some('"'),
    Some('#'),
    Some('\u{a4}'),
    Some('%'),
    Some('&'),
    Some('\''),
    Some('('),
    Some(')'),
    Some('*'),
    Some('+'),
    Some(','),
    Some('-'),
    Some('.'),
    Some('/'),
    Some('0'),
    Some('1'),
    Some('2'),
    Some('3'),
    Some('4'),
    Some('5'),
    Some('6'),
    Some('7'),
    Some('8'),
    Some('9'),
    Some(':'),
    Some(';'),
    Some('<'),
    Some('='),
    Some('>'),
    Some('?'),
    Some('\u{a1}'),
    Some('A'),
    Some('B'),
    Some('C'),
    Some('D'),
    Some('E'),
    Some('F'),
    Some('G'),
    Some('H'),
    Some('I'),
    Some('J'),
    Some('K'),
    Some('L'),
    Some('M'),
    Some('N'),
    Some('O'),
    Some('P'),
    Some('Q'),
    Some('R'),
    Some('S'),
    Some('T'),
    Some('U'),
    Some('V'),
    Some('W'),
    Some('X'),
    Some('Y'),
    Some('Z'),
    Some('\u{c4}'),
    Some('\u{d6}'),
    Some('\u{d1}'),
    Some('\u{dc}'),
    Some('\u{a7}'),
    Some('\u{bf}'),
    Some('a'),
    Some('b'),
    Some('c'),
    Some('d'),
    Some('e'),
    Some('f'),
    Some('g'),
    Some('h'),
    Some('i'),
    Some('j'),
    Some('k'),
    Some('l'),
    Some('m'),
    Some('n'),
    Some('o'),
    Some('p'),
    Some('q'),
    Some('r'),
    Some('s'),
    Some('t'),
    Some('u'),
    Some('v'),
    Some('w'),
    Some('x'),
    Some('y'),
    Some('z'),
    Some('\u{e4}'),
    Some('\u{f6}'),
    Some('\u{f1}'),
    Some('\u{fc}'),
    Some('\u{e0}'),
];

/// Extension table, reached through the ESCAPE prefix.
pub const GSM7_EXT: [(u8, char); 10] = [
    (0x0A, '\u{0c}'),
    (0x14, '^'),
    (0x28, '{'),
    (0x29, '}'),
    (0x2F, '\\'),
    (0x3C, '['),
    (0x3D, '~'),
    (0x3E, ']'),
    (0x40, '|'),
    (0x65, '\u{20ac}'),
];

static CHAR_TO_SEPTET: Lazy<HashMap<char, u8>> = Lazy::new(|| {
    GSM7_CHAR_FROM_SEPTET
        .iter()
        .enumerate()
        .filter_map(|(index, ch)| ch.map(|c| (c, index as u8)))
        .collect()
});
static EXT_ENCODE: Lazy<HashMap<char, u8>> =
    Lazy::new(|| GSM7_EXT.iter().map(|(code, ch)| (*ch, *code)).collect());
static EXT_DECODE: Lazy<HashMap<u8, char>> = Lazy::new(|| GSM7_EXT.iter().copied().collect());

/// Codec failure; `message` mirrors the Python exception text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct SmsError {
    pub message: String,
    /// `ValueError` (reported cleanly by the CLI) or `IndexError`/other
    /// (a traceback upstream).
    pub kind: &'static str,
}

impl SmsError {
    fn value(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: "ValueError",
        }
    }

    fn index() -> Self {
        Self {
            message: "index out of range".into(),
            kind: "IndexError",
        }
    }
}

/// Whether `text` fits entirely in the GSM 7-bit default alphabet.
pub fn is_gsm7_text(text: &str) -> bool {
    text.chars()
        .all(|ch| CHAR_TO_SEPTET.contains_key(&ch) || EXT_ENCODE.contains_key(&ch))
}

/// Pack `text` into GSM 7-bit octets: `(bytes, septet_count, fill_bits)`.
pub fn gsm7_pack(text: &str) -> Result<(Vec<u8>, usize, usize), SmsError> {
    let mut septets = Vec::new();
    for ch in text.chars() {
        if let Some(code) = EXT_ENCODE.get(&ch) {
            septets.push(0x1B);
            septets.push(*code);
        } else if let Some(code) = CHAR_TO_SEPTET.get(&ch) {
            septets.push(*code);
        } else {
            return Err(SmsError::value(format!(
                "Character {} is not in the GSM 7-bit default alphabet",
                crate::util::py_repr_str(&ch.to_string())
            )));
        }
    }
    let count = septets.len();
    let fill_bits = (8 - (count * 7) % 8) % 8;
    let mut result = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for septet in septets {
        buffer |= u32::from(septet & 0x7F) << bits;
        bits += 7;
        while bits >= 8 {
            result.push((buffer & 0xFF) as u8);
            buffer >>= 8;
            bits -= 8;
        }
    }
    if bits > 0 {
        result.push((buffer & 0xFF) as u8);
    }
    Ok((result, count, fill_bits))
}

/// Unpack `septet_count` septets; `fill_bits` is accepted for API symmetry.
pub fn gsm7_unpack(data: &[u8], septet_count: usize, _fill_bits: usize) -> String {
    let mut result = String::new();
    let mut buffer: u32 = 0;
    let mut bits = 0;
    let mut byte_index = 0;
    let mut read = 0;
    let mut escaped = false;
    while read < septet_count {
        while bits < 7 && byte_index < data.len() {
            buffer |= u32::from(data[byte_index]) << bits;
            bits += 8;
            byte_index += 1;
        }
        if bits < 7 {
            break;
        }
        let septet = (buffer & 0x7F) as u8;
        buffer >>= 7;
        bits -= 7;
        read += 1;
        if escaped {
            result.push(EXT_DECODE.get(&septet).copied().unwrap_or('?'));
            escaped = false;
        } else if septet == 0x1B {
            escaped = true;
        } else {
            result.push(GSM7_CHAR_FROM_SEPTET[septet as usize].unwrap_or('?'));
        }
    }
    result
}

fn ascii_digits(number: &str) -> String {
    number.chars().filter(char::is_ascii_digit).collect()
}

fn encode_bcd_number(number: &str) -> Vec<u8> {
    let mut digits: Vec<u8> = ascii_digits(number).bytes().map(|b| b - b'0').collect();
    if digits.is_empty() {
        return vec![0];
    }
    if digits.len() % 2 == 1 {
        digits.push(0xF);
    }
    digits
        .chunks(2)
        .map(|pair| (pair[1] << 4) | pair[0])
        .collect()
}

fn decode_bcd_number(data: &[u8], offset: usize, length: usize) -> Result<String, SmsError> {
    let mut digits = String::new();
    for i in 0..length {
        let byte = *data.get(offset + i).ok_or_else(SmsError::index)?;
        digits.push_str(&(byte & 0x0F).to_string());
        let high = (byte >> 4) & 0x0F;
        if high != 0x0F {
            digits.push_str(&high.to_string());
        }
    }
    Ok(digits)
}

/// Address field: digit count + TON/NPI + BCD digits.
pub fn encode_address(number: &str, ton_npi: u8) -> Result<Vec<u8>, SmsError> {
    let cleaned = ascii_digits(number);
    if cleaned.is_empty() {
        return Err(SmsError::value("Phone number contains no digits"));
    }
    if cleaned.len() > 255 {
        return Err(SmsError::value("bytes must be in range(0, 256)"));
    }
    let mut out = vec![cleaned.len() as u8, ton_npi];
    out.extend(encode_bcd_number(&cleaned));
    Ok(out)
}

/// Decode an address field: `(number, ton_npi, new_offset)`.
pub fn decode_address(data: &[u8], offset: usize) -> Result<(String, u8, usize), SmsError> {
    let length = *data.get(offset).ok_or_else(SmsError::index)? as usize;
    if length == 0 {
        return Ok((String::new(), 0x91, offset + 1));
    }
    let ton_npi = *data.get(offset + 1).ok_or_else(SmsError::index)?;
    let count = length.div_ceil(2);
    let mut digits = decode_bcd_number(data, offset + 2, count)?;
    if ton_npi == 0x91 {
        digits.insert(0, '+');
    }
    Ok((digits, ton_npi, offset + 2 + count))
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    next.and_then(|n| n.pred_opt())
        .map(|d| chrono::Datelike::day(&d))
        .unwrap_or(31)
}

/// Decode a Service Centre Time Stamp into UTC: `(datetime, new_offset)`.
pub fn decode_scts(data: &[u8], offset: usize) -> Result<(DateTime<Utc>, usize), SmsError> {
    let bcd = |index: usize| -> Result<i64, SmsError> {
        let byte = *data.get(offset + index).ok_or_else(SmsError::index)?;
        Ok(format!("{}{}", (byte >> 4) & 0x0F, byte & 0x0F)
            .parse()
            .unwrap_or(0))
    };
    let year = bcd(0)?;
    let month = bcd(1)?;
    let day = bcd(2)?;
    let hour = bcd(3)?;
    let minute = bcd(4)?;
    let second = bcd(5)?;
    let tz = *data.get(offset + 6).ok_or_else(SmsError::index)?;
    let sign = if tz & 0x08 != 0 { -1 } else { 1 };
    let quarters = i64::from((tz >> 4) & 0x0F) * 8 + i64::from(tz & 0x07);
    let offset_minutes = sign * quarters * 15;
    if offset_minutes.abs() >= 24 * 60 {
        let total = offset_minutes * 60;
        let days = total.div_euclid(86_400);
        let seconds = total.rem_euclid(86_400);
        let repr = if seconds == 0 {
            format!("datetime.timedelta(days={days})")
        } else {
            format!("datetime.timedelta(days={days}, seconds={seconds})")
        };
        return Err(SmsError::value(format!(
            "offset must be a timedelta strictly between -timedelta(hours=24) and timedelta(hours=24), not {repr}."
        )));
    }
    let full_year = if year < 70 { 2000 + year } else { 1900 + year } as i32;
    if !(1..=12).contains(&month) {
        return Err(SmsError::value("month must be in 1..12"));
    }
    if day < 1 || day as u32 > days_in_month(full_year, month as u32) {
        return Err(SmsError::value("day is out of range for month"));
    }
    if !(0..=23).contains(&hour) {
        return Err(SmsError::value("hour must be in 0..23"));
    }
    if !(0..=59).contains(&minute) {
        return Err(SmsError::value("minute must be in 0..59"));
    }
    if !(0..=59).contains(&second) {
        return Err(SmsError::value("second must be in 0..59"));
    }
    let zone = FixedOffset::east_opt((offset_minutes * 60) as i32)
        .ok_or_else(|| SmsError::value("invalid offset"))?;
    let local = NaiveDate::from_ymd_opt(full_year, month as u32, day as u32)
        .and_then(|d| d.and_hms_opt(hour as u32, minute as u32, second as u32))
        .ok_or_else(|| SmsError::value("invalid date"))?;
    let moment = local
        .and_local_timezone(zone)
        .single()
        .ok_or_else(|| SmsError::value("invalid date"))?;
    Ok((moment.with_timezone(&Utc), offset + 7))
}

/// Result of encoding an SMS-SUBMIT PDU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmsSubmit {
    pub pdu: String,
    pub tp_mr: i64,
    pub tp_dcs: i64,
    pub tp_dcs_label: String,
    pub tp_udl: i64,
    pub tp_ud_hex: String,
    pub smsc_hex: String,
}

impl SmsSubmit {
    /// `asdict(result)` as printed by `probex sms pdu encode --json`.
    pub fn to_json(&self) -> Value {
        json!({
            "pdu": self.pdu,
            "tp_mr": self.tp_mr,
            "tp_dcs": self.tp_dcs,
            "tp_dcs_label": self.tp_dcs_label,
            "tp_udl": self.tp_udl,
            "tp_ud_hex": self.tp_ud_hex,
            "smsc_hex": self.smsc_hex,
        })
    }
}

/// Result of decoding an SMS-DELIVER PDU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmsDeliver {
    pub smsc: String,
    pub sender: String,
    pub sender_ton_npi: u8,
    pub scts: DateTime<Utc>,
    pub tp_dcs: u8,
    pub tp_dcs_label: String,
    pub text: String,
    pub raw_hex: String,
}

impl SmsDeliver {
    /// Python `datetime.isoformat()` of the UTC timestamp.
    pub fn scts_iso(&self) -> String {
        self.scts.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
    }

    /// The payload printed by `probex sms pdu decode --json`.
    pub fn to_json(&self) -> Value {
        json!({
            "smsc": self.smsc,
            "sender": self.sender,
            "sender_ton_npi": self.sender_ton_npi,
            "scts": self.scts_iso(),
            "tp_dcs": self.tp_dcs,
            "tp_dcs_label": self.tp_dcs_label,
            "text": self.text,
            "raw_hex": self.raw_hex,
        })
    }
}

/// Python `f"{value:02X}"` (sign kept in front for negatives).
fn hex2(value: i64) -> String {
    if value < 0 {
        format!("-{:X}", value.unsigned_abs())
    } else {
        format!("{value:02X}")
    }
}

pub fn dcs_label(dcs: i64) -> String {
    match dcs {
        0x00 => "GSM 7-bit default alphabet".into(),
        0x08 => "UCS-2 (16-bit)".into(),
        0x04 => "8-bit data".into(),
        0x10 => "GSM 7-bit (Class 0 - Flash)".into(),
        0x18 => "UCS-2 (Class 0 - Flash)".into(),
        0xF0 => "GSM 7-bit (Class 0)".into(),
        other => format!("Unknown DCS 0x{}", hex2(other)),
    }
}

fn detect_dcs(text: &str) -> i64 {
    if is_gsm7_text(text) {
        0x00
    } else {
        0x08
    }
}

/// Encode an SMS-SUBMIT PDU. `dcs: None` auto-detects GSM 7-bit vs UCS-2.
pub fn encode_pdu(
    da: &str,
    text: &str,
    smsc: &str,
    tp_mr: i64,
    dcs: Option<i64>,
) -> Result<SmsSubmit, SmsError> {
    let dcs = dcs.unwrap_or_else(|| detect_dcs(text));
    let smsc_hex = if smsc.is_empty() {
        "00".to_string()
    } else {
        hex::encode_upper(encode_address(smsc, 0x91)?)
    };
    let da_enc = encode_address(da, 0x91)?;
    let da_digit_count = ascii_digits(da).chars().count();

    let (ud_hex, udl) = if dcs == 0x00 {
        let (packed, septets, _) = gsm7_pack(text)?;
        (hex::encode_upper(packed), septets as i64)
    } else {
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        (hex::encode_upper(&bytes), bytes.len() as i64)
    };

    let tp_da_hex = format!(
        "{}{}",
        hex2(da_digit_count as i64),
        hex::encode_upper(&da_enc[1..])
    );
    let submit = format!(
        "{}{}{}{}{}{}{}",
        hex2(0x01),
        hex2(tp_mr),
        tp_da_hex,
        "00",
        hex2(dcs),
        hex2(udl),
        ud_hex
    );
    Ok(SmsSubmit {
        pdu: format!("{smsc_hex}{submit}"),
        tp_mr,
        tp_dcs: dcs,
        tp_dcs_label: dcs_label(dcs),
        tp_udl: udl,
        tp_ud_hex: ud_hex,
        smsc_hex,
    })
}

fn udh_septet_count(udhl: usize) -> usize {
    ((udhl + 1) * 8).div_ceil(7)
}

fn decode_ucs2(data: &[u8]) -> String {
    let units = data
        .chunks(2)
        .filter(|c| c.len() == 2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]));
    let mut text: String = char::decode_utf16(units)
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    if data.len() % 2 == 1 {
        text.push(char::REPLACEMENT_CHARACTER);
    }
    text
}

/// Decode an SMS-DELIVER PDU. Accepts a bare hex string or a `+CMGL:` /
/// `+CMGR:` response whose last line is the PDU.
pub fn decode_pdu(pdu_hex: &str) -> Result<SmsDeliver, SmsError> {
    let mut cleaned = pdu_hex.trim().to_uppercase();
    if cleaned.starts_with("+CMGL:") || cleaned.starts_with("+CMGR:") {
        if let Some((_, tail)) = cleaned.rsplit_once("\r\n") {
            cleaned = tail.to_string();
        } else if let Some((_, tail)) = cleaned.rsplit_once('\n') {
            cleaned = tail.to_string();
        } else if let Some(index) = cleaned.rfind(',') {
            cleaned = cleaned[index + 1..].to_string();
        }
    }
    let cleaned: String = cleaned
        .chars()
        .filter(|c| c.is_ascii_digit() || ('A'..='F').contains(c))
        .collect();
    if cleaned.is_empty() {
        return Err(SmsError::value("PDU hex string is empty after cleaning"));
    }
    if cleaned.len() % 2 == 1 {
        return Err(SmsError::value("PDU hex string has odd length"));
    }
    let data = hex::decode(&cleaned).map_err(|e| SmsError::value(e.to_string()))?;
    let at = |index: usize| data.get(index).copied().ok_or_else(SmsError::index);

    let mut offset = 0;
    let smsc_length = at(offset)? as usize;
    offset += 1;
    let smsc = if smsc_length > 0 {
        let ton = at(offset)?;
        let count = smsc_length.div_ceil(2);
        let digits = decode_bcd_number(&data, offset + 1, count)?;
        offset += 1 + count;
        if ton == 0x91 {
            format!("+{digits}")
        } else {
            digits
        }
    } else {
        String::new()
    };

    let first_octet = at(offset)?;
    offset += 1;
    let mti = first_octet & 0x03;
    if mti != 0 {
        let name = match mti {
            1 => "SMS-SUBMIT",
            2 => "SMS-STATUS-REPORT",
            _ => "Reserved",
        };
        return Err(SmsError::value(format!(
            "Expected SMS-DELIVER (MTI=0) but got {name} (MTI={mti}). decode_pdu only supports decoding SMS-DELIVER PDUs. Use encode_pdu to generate SMS-SUBMIT PDUs."
        )));
    }

    let oa_length = at(offset)? as usize;
    offset += 1;
    let (sender, oa_ton_npi) = if oa_length > 0 {
        let ton = at(offset)?;
        let count = oa_length.div_ceil(2);
        let digits = decode_bcd_number(&data, offset + 1, count)?;
        offset += 1 + count;
        (
            if ton == 0x91 {
                format!("+{digits}")
            } else {
                digits
            },
            ton,
        )
    } else {
        (String::new(), 0)
    };

    let _tp_pid = at(offset)?;
    offset += 1;
    let tp_dcs = at(offset)?;
    offset += 1;
    let (scts, next) = decode_scts(&data, offset)?;
    offset = next;
    let tp_udl = at(offset)? as usize;
    offset += 1;

    let has_udh = first_octet & 0x40 != 0;
    let mut udhl = 0;
    let ud_data: &[u8] = if has_udh {
        udhl = at(offset)? as usize;
        data.get(offset + udhl + 1..).unwrap_or(&[])
    } else {
        data.get(offset..).unwrap_or(&[])
    };

    let text = match tp_dcs {
        0x00 | 0x10 | 0xF0 => {
            let septets = if has_udh {
                tp_udl.saturating_sub(udh_septet_count(udhl))
            } else {
                tp_udl
            };
            gsm7_unpack(ud_data, septets, 0)
        }
        0x08 | 0x18 => decode_ucs2(ud_data),
        0x04 => hex::encode_upper(ud_data),
        _ => gsm7_unpack(ud_data, tp_udl, 0),
    };

    Ok(SmsDeliver {
        smsc,
        sender,
        sender_ton_npi: oa_ton_npi,
        scts,
        tp_dcs,
        tp_dcs_label: dcs_label(i64::from(tp_dcs)),
        text,
        raw_hex: cleaned,
    })
}

/// Python `int(value, 0)` as used by `_parse_optional_int` for `--dcs`.
pub fn parse_int_base0(value: &str) -> Option<i64> {
    let text = value.trim();
    let (negative, rest) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let lower = rest.to_ascii_lowercase();
    let (radix, digits) = if let Some(d) = lower.strip_prefix("0x") {
        (16, d.strip_prefix('_').unwrap_or(d))
    } else if let Some(d) = lower.strip_prefix("0o") {
        (8, d.strip_prefix('_').unwrap_or(d))
    } else if let Some(d) = lower.strip_prefix("0b") {
        (2, d.strip_prefix('_').unwrap_or(d))
    } else {
        (10, lower.as_str())
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    let plain: String = digits.chars().filter(|c| *c != '_').collect();
    if radix == 10 && plain.len() > 1 && plain.starts_with('0') && plain.chars().any(|c| c != '0') {
        return None;
    }
    let parsed = i64::from_str_radix(&plain, radix).ok()?;
    Some(if negative { -parsed } else { parsed })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base0_parsing_matches_python() {
        assert_eq!(parse_int_base0("0x08"), Some(8));
        assert_eq!(parse_int_base0("8"), Some(8));
        assert_eq!(parse_int_base0(" 0 "), Some(0));
        assert_eq!(parse_int_base0("00"), Some(0));
        assert_eq!(parse_int_base0("08"), None);
        assert_eq!(parse_int_base0("0b1000"), Some(8));
        assert_eq!(parse_int_base0("1_0"), Some(10));
        assert_eq!(parse_int_base0("x"), None);
        assert_eq!(parse_int_base0("-1"), Some(-1));
    }

    #[test]
    fn hex2_matches_python_format() {
        assert_eq!(hex2(8), "08");
        assert_eq!(hex2(300), "12C");
        assert_eq!(hex2(-1), "-1");
        assert_eq!(hex2(-26), "-1A");
    }
}
