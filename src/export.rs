//! One chat as a Markdown file.

use std::path::{Path, PathBuf};

use crate::daemon::{Chat, Who};
use crate::{clean, voice};

pub fn markdown(chat: &Chat) -> String {
    let mut out = format!("# {}\n", clean(&chat.title).replace('\n', " "));
    for m in &chat.messages {
        let text = clean(&m.text);
        let text = text.trim();
        out += &match m.who {
            Who::You => format!("\n## You\n\n{text}\n"),
            Who::Reply => format!("\n## DeepSeek\n\n{text}\n"),
            // what ds did in between: commands run, files changed
            Who::Note => {
                let quoted: Vec<String> = text.lines().map(|l| format!("> {l}")).collect();
                format!("\n{}\n", quoted.join("\n"))
            }
        };
    }
    out
}

/// Saves it in `dir`, named after its title unless `name` is given. An
/// existing file is never replaced.
pub fn save(chat: &Chat, dir: &Path, name: Option<&str>) -> Result<PathBuf, String> {
    if chat.messages.is_empty() {
        return Err("this chat's messages could not be loaded, so there is nothing to save".into());
    }
    let path = match name {
        Some(name) => dir.join(name),
        None => {
            let stem = file_name(&chat.title).unwrap_or_else(|| format!("chat-{}", chat.code));
            (1..)
                .map(|n| match n {
                    1 => dir.join(format!("{stem}.md")),
                    n => dir.join(format!("{stem}-{n}.md")),
                })
                .find(|p| p.symlink_metadata().is_err())
                .expect("numbers do not run out")
        }
    };
    voice::write_new(&path, markdown(chat).as_bytes())?;
    Ok(path)
}

/// Letters and digits of any script, the rest as single dashes.
fn file_name(title: &str) -> Option<String> {
    let plain: String = title
        .chars()
        .take(60)
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let words: Vec<&str> = plain.split_whitespace().collect();
    (!words.is_empty()).then(|| words.join("-"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::Msg;

    #[test]
    fn a_chat_becomes_a_new_file() {
        let say = |who, text: &str| Msg {
            who,
            text: text.into(),
            think: "secret".into(),
        };
        let mut chat = Chat::default();
        chat.title = "../Rust: what's new?".into();
        chat.messages = vec![
            say(Who::You, "Hi"),
            say(Who::Note, "Ran `ls`\nok"),
            say(Who::Reply, "**Hello**\n"),
        ];
        let text = "# ../Rust: what's new?\n\n## You\n\nHi\n\n> Ran `ls`\n> ok\n\n## DeepSeek\n\n**Hello**\n";
        assert_eq!(markdown(&chat), text);
        let dir = std::env::temp_dir().join(format!("ds-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = save(&chat, &dir, None).unwrap();
        assert_eq!(first, dir.join("Rust-what-s-new.md"));
        assert_eq!(
            save(&chat, &dir, None).unwrap(),
            dir.join("Rust-what-s-new-2.md")
        );
        assert!(save(&chat, &dir, Some("Rust-what-s-new.md")).is_err());
        assert!(save(&Chat::default(), &dir, None).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(file_name("سلام دنیا").as_deref(), Some("سلام-دنیا"));
        assert_eq!(file_name("?!"), None);
    }
}
