//! Identifier formats shared with the legacy app (`sess_<ms36>_<hex6>`, ...),
//! so logs, MCP configs and UI state written by either build read the same.

use rand::RngCore;

fn base36(mut value: u128) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while value > 0 {
        out.push(DIGITS[(value % 36) as usize]);
        value /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}

pub fn new_id(prefix: &str) -> String {
    let millis = chrono::Utc::now().timestamp_millis().max(0) as u128;
    let mut tail = [0u8; 3];
    rand::thread_rng().fill_bytes(&mut tail);
    format!("{prefix}_{}_{}", base36(millis), hex(&tail))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    #[test]
    fn id_shape() {
        let id = super::new_id("sess");
        let parts: Vec<_> = id.split('_').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], "sess");
        assert_eq!(parts[2].len(), 6);
        assert_eq!(super::base36(35), "z");
        assert_eq!(super::base36(36), "10");
    }
}
