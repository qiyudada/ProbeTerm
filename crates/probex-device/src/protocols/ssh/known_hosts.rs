//! `~/.ssh/known_hosts` verification with OpenSSH `accept-new` semantics:
//! a known key passes, an unknown host is recorded and accepted, a changed key
//! is a structured `HOST_KEY_MISMATCH` error.

use std::io::Write;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use hmac::{Hmac, KeyInit, Mac};
use probex_domain::{ErrorCode, ProbeXError, Result};
use russh::keys::{HashAlg, PublicKey};
use serde_json::json;
use sha1::Sha1;

/// How server host keys are checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostKeyPolicy {
    /// Known → ok, unknown → record and accept, changed → reject.
    #[default]
    AcceptNew,
    /// Known → ok, unknown or changed → reject.
    Strict,
    /// Accept anything and record nothing (`strictHostKeyChecking: false`,
    /// which mapped to `StrictHostKeyChecking=no` + `UserKnownHostsFile=/dev/null`).
    Off,
}

/// Result of looking a key up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyStatus {
    Known,
    Unknown,
    Changed { path: PathBuf, line: usize },
}

/// `host` or `[host]:port` as written in known_hosts.
pub fn host_pattern(host: &str, port: u16) -> String {
    if port == 22 {
        host.to_string()
    } else {
        format!("[{host}]:{port}")
    }
}

/// The user file (`~/.ssh/known_hosts`).
pub fn default_known_hosts_path() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".ssh").join("known_hosts"))
}

/// Read-only system file consulted after the user file.
pub fn global_known_hosts_path() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into()))
            .join("ssh")
            .join("ssh_known_hosts")
    } else {
        PathBuf::from("/etc/ssh/ssh_known_hosts")
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    fn inner(p: &[u8], t: &[u8]) -> bool {
        match (p.first(), t.first()) {
            (None, None) => true,
            (Some(b'*'), _) => inner(&p[1..], t) || (!t.is_empty() && inner(p, &t[1..])),
            (Some(b'?'), Some(_)) => inner(&p[1..], &t[1..]),
            (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => inner(&p[1..], &t[1..]),
            _ => false,
        }
    }
    inner(pattern.as_bytes(), text.as_bytes())
}

fn hashed_match(entry: &str, host: &str) -> bool {
    let mut parts = entry.split('|').skip(2);
    let (Some(salt), Some(hash)) = (parts.next(), parts.next()) else {
        return false;
    };
    let engine = base64::engine::general_purpose::STANDARD;
    let (Ok(salt), Ok(hash)) = (engine.decode(salt), engine.decode(hash)) else {
        return false;
    };
    let Ok(mac) = <Hmac<Sha1> as KeyInit>::new_from_slice(&salt) else {
        return false;
    };
    mac.chain_update(host.as_bytes())
        .verify_slice(&hash)
        .is_ok()
}

/// Whether a comma-separated host list matches `host_port` (negations win).
pub fn hosts_field_matches(field: &str, host_port: &str) -> bool {
    let mut matched = false;
    for entry in field.split(',') {
        if entry.starts_with("|1|") {
            if hashed_match(entry, host_port) {
                matched = true;
            }
        } else if let Some(negated) = entry.strip_prefix('!') {
            if glob_match(negated, host_port) {
                return false;
            }
        } else if glob_match(entry, host_port) {
            matched = true;
        }
    }
    matched
}

/// Looks `key` up in `path` for `host:port`.
pub fn check_file(path: &Path, host: &str, port: u16, key: &PublicKey) -> HostKeyStatus {
    let Ok(text) = std::fs::read_to_string(path) else {
        return HostKeyStatus::Unknown;
    };
    let host_port = host_pattern(host, port);
    let mut changed = None;
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('@') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let (Some(hosts), Some(algorithm), Some(blob)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if !hosts_field_matches(hosts, &host_port) {
            continue;
        }
        let Ok(recorded) = PublicKey::from_openssh(&format!("{algorithm} {blob}")) else {
            continue;
        };
        if recorded.algorithm() != key.algorithm() {
            continue;
        }
        if recorded.key_data() == key.key_data() {
            return HostKeyStatus::Known;
        }
        changed.get_or_insert(HostKeyStatus::Changed {
            path: path.to_path_buf(),
            line: index + 1,
        });
    }
    changed.unwrap_or(HostKeyStatus::Unknown)
}

/// Appends `host key` to `path`, creating `~/.ssh` as needed.
pub fn learn(path: &Path, host: &str, port: u16, key: &PublicKey) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let existing = std::fs::read(path).unwrap_or_default();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    if !existing.is_empty() && !existing.ends_with(b"\n") {
        file.write_all(b"\n")?;
    }
    let openssh = PublicKey::new(key.key_data().clone(), "")
        .to_openssh()
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    writeln!(file, "{} {}", host_pattern(host, port), openssh.trim())
}

/// `SHA256:...` fingerprint as OpenSSH prints it.
pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// Applies `policy` to a presented server key.
pub fn verify(
    policy: HostKeyPolicy,
    user_file: Option<&Path>,
    host: &str,
    port: u16,
    key: &PublicKey,
) -> Result<()> {
    if policy == HostKeyPolicy::Off {
        return Ok(());
    }
    let global = global_known_hosts_path();
    let mut status = user_file
        .map(|path| check_file(path, host, port, key))
        .unwrap_or(HostKeyStatus::Unknown);
    if status == HostKeyStatus::Unknown {
        status = check_file(&global, host, port, key);
    }
    let details = |extra: serde_json::Value| {
        let mut base = json!({
            "host": host,
            "port": port,
            "algorithm": key.algorithm().as_str(),
            "fingerprint": fingerprint(key),
            "knownHostsPath": user_file.map(|p| p.display().to_string()),
        });
        if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
            base.extend(extra.clone());
        }
        base
    };
    match status {
        HostKeyStatus::Known => Ok(()),
        HostKeyStatus::Changed { path, line } => Err(ProbeXError::new(
            ErrorCode::HostKeyMismatch,
            format!(
                "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! The {} host key for {} does not match {}:{}. Remove the stale entry (ssh-keygen -R \"{}\") if the change is expected.",
                key.algorithm().as_str(),
                host_pattern(host, port),
                path.display(),
                line,
                host_pattern(host, port),
            ),
        )
        .with_details(details(json!({ "reason": "changed", "line": line, "path": path.display().to_string() })))),
        HostKeyStatus::Unknown if policy == HostKeyPolicy::Strict => Err(ProbeXError::new(
            ErrorCode::HostKeyMismatch,
            format!(
                "No {} host key is known for {} and strict host key checking is enabled. Host key verification failed.",
                key.algorithm().as_str(),
                host_pattern(host, port)
            ),
        )
        .with_details(details(json!({ "reason": "unknown" })))),
        HostKeyStatus::Unknown => {
            if let Some(path) = user_file {
                if let Err(err) = learn(path, host, port, key) {
                    tracing::warn!("could not record host key in {}: {err}", path.display());
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::ssh_key::private::Ed25519Keypair;
    use russh::keys::PrivateKey;

    fn key(seed: u8) -> PublicKey {
        PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
            .public_key()
            .clone()
    }

    fn scratch() -> tempfile::TempDir {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
        std::fs::create_dir_all(&root).unwrap();
        tempfile::Builder::new()
            .prefix("probex-kh-")
            .tempdir_in(root)
            .unwrap()
    }

    #[test]
    fn accept_new_records_then_detects_change() {
        let dir = scratch();
        let path = dir.path().join("ssh/known_hosts");
        verify(
            HostKeyPolicy::AcceptNew,
            Some(&path),
            "10.0.0.1",
            2222,
            &key(1),
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("[10.0.0.1]:2222 ssh-ed25519 "));
        verify(
            HostKeyPolicy::Strict,
            Some(&path),
            "10.0.0.1",
            2222,
            &key(1),
        )
        .unwrap();
        let err = verify(
            HostKeyPolicy::AcceptNew,
            Some(&path),
            "10.0.0.1",
            2222,
            &key(2),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::HostKeyMismatch);
        assert_eq!(err.details.as_ref().unwrap()["line"], 1);
        verify(HostKeyPolicy::Off, Some(&path), "10.0.0.1", 2222, &key(2)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn strict_rejects_unknown_hosts() {
        let dir = scratch();
        let path = dir.path().join("known_hosts");
        let err = verify(HostKeyPolicy::Strict, Some(&path), "h", 22, &key(3)).unwrap_err();
        assert_eq!(err.code, ErrorCode::HostKeyMismatch);
        assert_eq!(err.details.unwrap()["reason"], "unknown");
        assert!(!path.exists());
    }

    #[test]
    fn hashed_and_pattern_entries_match() {
        let engine = base64::engine::general_purpose::STANDARD;
        let salt = [7u8; 20];
        let mac = <Hmac<Sha1> as KeyInit>::new_from_slice(&salt)
            .unwrap()
            .chain_update(b"[dut]:2222")
            .finalize()
            .into_bytes();
        let hashed = format!("|1|{}|{}", engine.encode(salt), engine.encode(mac));
        assert!(hosts_field_matches(&hashed, "[dut]:2222"));
        assert!(!hosts_field_matches(&hashed, "dut"));
        assert!(hosts_field_matches("a.example,*.lab", "dut.lab"));
        assert!(!hosts_field_matches("*.lab,!dut.lab", "dut.lab"));
        assert!(hosts_field_matches("[h]:2222", &host_pattern("h", 2222)));
    }

    #[test]
    fn unparsable_lines_are_ignored() {
        let dir = scratch();
        let path = dir.path().join("known_hosts");
        let good = PublicKey::new(key(4).key_data().clone(), "")
            .to_openssh()
            .unwrap();
        std::fs::write(
            &path,
            format!("# comment\nh ssh-unknown AAAA\n@cert-authority * {good}\nh {good}\n"),
        )
        .unwrap();
        assert_eq!(check_file(&path, "h", 22, &key(4)), HostKeyStatus::Known);
        assert_eq!(
            check_file(&path, "other", 22, &key(4)),
            HostKeyStatus::Unknown
        );
    }
}
