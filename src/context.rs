//! What goes along with a question: named files, folders and piped text.

use std::path::Path;

/// Characters in one message, from the website's model settings.
pub const LIMIT: usize = 2_621_440;

/// Pasted or piped text from this many bytes on goes as a file, as on the website.
// ponytail: the website's own threshold is not known; change it here if it matters
const LONG: usize = 10_000;

pub fn is_long(text: &str) -> bool {
    text.len() >= LONG
}

#[derive(Debug)]
pub struct Part {
    pub name: String,
    pub text: String,
}

/// A file, or every text file of a folder that `.gitignore` does not exclude.
/// The second list names what was left out of a folder.
pub fn gather(path: &Path) -> Result<(Vec<Part>, Vec<String>), String> {
    let name = path.display().to_string();
    let meta = std::fs::metadata(path).map_err(|e| format!("{name}: {e}"))?;
    if !meta.is_dir() {
        return match read(path, &name, LIMIT)? {
            Some(text) => Ok((vec![Part { name, text }], Vec::new())),
            None => Err(format!(
                "{name}: not a text file; images and PDFs go with `ds -f` only"
            )),
        };
    }
    let (mut parts, mut skipped, mut total) = (Vec::new(), Vec::new(), 0);
    let walk = ignore::WalkBuilder::new(path)
        .require_git(false)
        .sort_by_file_path(Path::cmp)
        .build();
    for entry in walk {
        let entry = entry.map_err(|e| format!("{name}: {e}"))?;
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let file = entry.path().display().to_string();
        match read(entry.path(), &file, LIMIT - total)? {
            Some(text) => {
                total += text.len();
                parts.push(Part { name: file, text });
            }
            None => skipped.push(file),
        }
    }
    Ok((parts, skipped))
}

/// The content type of a file that is uploaded instead of pasted in.
pub fn upload_type(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "pdf" => Some("application/pdf"),
        _ => None,
    }
}

/// `None` if it is not text. Too large is an error: nothing is ever cut.
fn read(path: &Path, name: &str, room: usize) -> Result<Option<String>, String> {
    let size = std::fs::metadata(path)
        .map_err(|e| format!("{name}: {e}"))?
        .len();
    if size > room as u64 {
        return Err(format!(
            "{name}: too large, one message holds {LIMIT} characters"
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{name}: {e}"))?;
    Ok(String::from_utf8(bytes).ok().filter(|t| !t.contains('\0')))
}

/// A guess from the name and content, good enough to warn.
pub fn looks_secret(part: &Part) -> bool {
    let file = Path::new(&part.name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    file.starts_with(".env")
        || file.starts_with("id_rsa")
        || file.starts_with("id_ed25519")
        || [".pem", ".key", ".p12", ".pfx"]
            .iter()
            .any(|e| file.ends_with(e))
        || (part.text.contains("-----BEGIN") && part.text.contains("PRIVATE KEY-----"))
}

/// The attachments, then the question.
pub fn prompt(parts: &[Part], question: &str) -> String {
    let mut out = String::new();
    for p in parts {
        let end = if p.text.ends_with('\n') { "" } else { "\n" };
        out += &format!("<file path=\"{}\">\n{}{end}</file>\n\n", p.name, p.text);
    }
    out + question
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_follows_gitignore() {
        let dir = std::env::temp_dir().join(format!("ds-context-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, text) in [
            (".gitignore", "no.txt\n"),
            ("yes.txt", "y"),
            ("no.txt", "n"),
            ("bin", "\0"),
        ] {
            std::fs::write(dir.join(name), text).unwrap();
        }
        let (parts, skipped) = gather(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(parts.len(), 1);
        assert!(parts[0].name.ends_with("yes.txt"));
        assert_eq!(skipped.len(), 1);
    }

    #[test]
    fn secrets_and_prompt() {
        let part = |name: &str, text: &str| Part {
            name: name.into(),
            text: text.into(),
        };
        assert!(looks_secret(&part("x/.env.local", "")));
        assert!(looks_secret(&part(
            "a.txt",
            "-----BEGIN RSA PRIVATE KEY-----"
        )));
        assert!(!looks_secret(&part("main.rs", "fn main() {}")));
        assert_eq!(
            prompt(&[part("a", "1")], "why?"),
            "<file path=\"a\">\n1\n</file>\n\nwhy?"
        );
    }
}
