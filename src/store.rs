//! The saved login, in a folder only this user can read.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// `~/.config/ds` (mode 700), or `%APPDATA%\ds` on Windows.
pub fn dir() -> io::Result<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let base = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"));
    let dir = base
        .ok_or_else(|| io::Error::other("no home folder set"))?
        .join("ds");
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

pub fn save_token(token: &str) -> io::Result<()> {
    write_private(&dir()?.join("token"), token.as_bytes())
}

/// Writes a file only this user can read, by temp file and rename.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    // start fresh, so an old file cannot keep looser permissions
    match fs::remove_file(&temp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&temp)?.write_all(bytes)?;
    fs::rename(temp, path)
}

pub fn token() -> Option<String> {
    let token = fs::read_to_string(dir().ok()?.join("token")).ok()?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_string())
}

/// The profile `ds` uses with a browser. Only known names reach here.
pub fn profile(browser: &str) -> io::Result<PathBuf> {
    Ok(dir()?.join(format!("profile-{browser}")))
}

/// Removes the login, profile and saved chats; names what would not go.
pub fn forget() -> Vec<String> {
    let Ok(dir) = dir() else {
        return vec!["the ds folder".into()];
    };
    let mut failed = Vec::new();
    for name in [
        "token",
        "chats.json",
        "daemon",
        "ds.sock",
        "debug.log",
        "chrome",
    ] {
        let path = dir.join(name);
        let removed = match path.symlink_metadata() {
            Ok(m) if m.is_dir() => fs::remove_dir_all(&path),
            Ok(_) => fs::remove_file(&path),
            Err(e) => Err(e),
        };
        if removed.is_err_and(|e| e.kind() != io::ErrorKind::NotFound) {
            failed.push(path.display().to_string());
        }
    }
    failed
}

/// The user's own instructions, `system.md`.
pub fn system_prompt() -> Option<String> {
    let text = fs::read_to_string(dir().ok()?.join("system.md")).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Accepts the bare token, or the site's `userToken` entry: `{"value": ...}`.
pub fn clean_token(input: &str) -> Option<String> {
    let input = input.trim();
    let value = match serde_json::from_str::<serde_json::Value>(input) {
        Ok(json) if json.is_object() => json["value"].as_str()?.to_string(),
        _ => input.trim_matches('"').to_string(),
    };
    (!value.is_empty() && value.chars().all(|c| c.is_ascii_graphic())).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_forms() {
        assert_eq!(clean_token(" abc+/= \n").as_deref(), Some("abc+/="));
        assert_eq!(
            clean_token(r#"{"value":"abc","__version":"0"}"#).as_deref(),
            Some("abc")
        );
        assert_eq!(clean_token(r#""abc""#).as_deref(), Some("abc"));
        assert_eq!(clean_token(r#"{"value":null}"#), None);
        assert_eq!(clean_token("two words"), None);
        assert_eq!(clean_token(""), None);
    }
}
