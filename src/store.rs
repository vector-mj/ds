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
        "allow.json",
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

/// One `NAME.md` file per skill, written by the user.
pub fn skills_dir() -> io::Result<PathBuf> {
    Ok(dir()?.join("skills"))
}

/// The names of the skills, sorted.
pub fn skills(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let name = e.ok()?.file_name().into_string().ok()?;
            name.strip_suffix(".md").map(String::from)
        })
        .collect();
    names.sort();
    names
}

/// What goes above a message for the picked skills; nothing for none.
pub fn skill_text(dir: &Path, names: &[String]) -> Result<String, String> {
    if names.is_empty() {
        return Ok(String::new());
    }
    let known = skills(dir);
    let mut out = String::from("Follow these instructions for the rest of this chat.\n");
    for name in names {
        // only a listed name is read, so a name cannot reach another folder
        if !known.contains(name) {
            return Err(format!("no skill named {name:?}, see `ds skills`"));
        }
        let text = fs::read_to_string(dir.join(format!("{name}.md")))
            .map_err(|e| format!("skill {name}: {e}"))?;
        out += &format!("<skill name=\"{name}\">\n{}\n</skill>\n", text.trim());
    }
    Ok(out + "\n")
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
    fn only_picked_skills_are_read() {
        let dir = std::env::temp_dir().join(format!("ds-skills-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("review.md"), "Be strict.\n").unwrap();
        fs::write(dir.join("rust.md"), "No unwrap.").unwrap();
        assert_eq!(skills(&dir), ["review", "rust"]);
        let text = skill_text(&dir, &["rust".into()]).unwrap();
        assert!(text.contains("No unwrap.") && !text.contains("strict"));
        assert_eq!(skill_text(&dir, &[]).unwrap(), "");
        assert!(skill_text(&dir, &["../token".into()]).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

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
