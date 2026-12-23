//! The local API token (`api-token`) and MCP attachment identifiers.

use std::path::Path;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use probex_domain::Result;
use rand::RngCore;

use crate::js::trim;

pub const API_TOKEN_FILE: &str = "api-token";
pub const API_TOKEN_ENV: &str = "PROBEX_API_TOKEN";

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes
}

/// 32 random bytes, base64url without padding (`crypto.randomBytes(32).toString('base64url')`).
pub fn mint_token() -> String {
    URL_SAFE_NO_PAD.encode(random_bytes::<32>())
}

/// `resolveApiToken`: explicit value, then `PROBEX_API_TOKEN`, then the saved
/// file, else mint and persist a new one (mode 0600). Persisted rather than
/// regenerated per boot so an orchestrator holding it is not locked out.
pub fn resolve_api_token(explicit: Option<&str>, user_data_dir: &Path) -> Result<String> {
    let from_env = std::env::var(API_TOKEN_ENV).ok();
    resolve_api_token_with(explicit, from_env.as_deref(), user_data_dir)
}

/// [`resolve_api_token`] with the environment value passed in.
pub fn resolve_api_token_with(
    explicit: Option<&str>,
    env_value: Option<&str>,
    user_data_dir: &Path,
) -> Result<String> {
    if let Some(explicit) = explicit.filter(|s| !s.is_empty()) {
        return Ok(explicit.to_string());
    }
    if let Some(from_env) = env_value.map(trim).filter(|s| !s.is_empty()) {
        return Ok(from_env.to_string());
    }
    let token_path = user_data_dir.join(API_TOKEN_FILE);
    if let Ok(bytes) = std::fs::read(&token_path) {
        let saved = String::from_utf8_lossy(&bytes);
        let saved = trim(&saved);
        if !saved.is_empty() {
            return Ok(saved.to_string());
        }
    }
    let minted = mint_token();
    std::fs::create_dir_all(user_data_dir)?;
    write_private(&token_path, format!("{minted}\n").as_bytes())?;
    Ok(minted)
}

fn write_private(path: &Path, contents: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    drop(file);
    restrict_permissions(path)
}

/// chmod 0600 on unix (no-op elsewhere).
pub fn restrict_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// `tokenMatches`: constant-time for equal lengths; the length is not secret.
pub fn token_matches(expected: &str, presented: Option<&str>) -> bool {
    let Some(presented) = presented.filter(|p| !p.is_empty()) else {
        return false;
    };
    let (a, b) = (expected.as_bytes(), presented.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn to_base36(mut n: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// `atc_<ms since epoch, base36>_<6 hex>`.
pub fn new_attachment_id() -> String {
    let ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    format!("atc_{}_{}", to_base36(ms), hex::encode(random_bytes::<3>()))
}

/// `atk_<32 random bytes, base64url>`.
pub fn new_attachment_token() -> String {
    format!("atk_{}", mint_token())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_dir;

    #[test]
    fn explicit_then_env_then_file_then_minted() {
        let dir = test_dir();
        let data = dir.path().join("data");
        assert_eq!(
            resolve_api_token_with(Some("x"), Some("env"), &data).unwrap(),
            "x"
        );
        assert_eq!(
            resolve_api_token_with(None, Some("  env \n"), &data).unwrap(),
            "env"
        );
        assert!(!data.join(API_TOKEN_FILE).exists());

        let minted = resolve_api_token_with(Some(""), Some("   "), &data).unwrap();
        assert_eq!(minted.len(), 43);
        assert!(minted
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        let saved = std::fs::read_to_string(data.join(API_TOKEN_FILE)).unwrap();
        assert_eq!(saved, format!("{minted}\n"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(data.join(API_TOKEN_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Persisted, not regenerated.
        assert_eq!(resolve_api_token_with(None, None, &data).unwrap(), minted);

        std::fs::write(data.join(API_TOKEN_FILE), " \n").unwrap();
        let reminted = resolve_api_token_with(None, None, &data).unwrap();
        assert_ne!(reminted, minted);
    }

    #[test]
    fn token_matching() {
        assert!(token_matches("abc", Some("abc")));
        assert!(!token_matches("abc", Some("abd")));
        assert!(!token_matches("abc", Some("abcd")));
        assert!(!token_matches("abc", Some("")));
        assert!(!token_matches("abc", None));
        assert!(!token_matches("", Some("")));
    }

    #[test]
    fn attachment_identifiers() {
        let id = new_attachment_id();
        let re = regex::Regex::new(r"^atc_[0-9a-z]+_[0-9a-f]{6}$").unwrap();
        assert!(re.is_match(&id), "{id}");
        let token = new_attachment_token();
        assert!(token.starts_with("atk_"));
        assert_eq!(token.len(), 4 + 43);
        assert_ne!(new_attachment_token(), token);
        assert_eq!(to_base36(35), "z");
        assert_eq!(to_base36(36), "10");
    }
}
