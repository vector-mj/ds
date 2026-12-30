//! Finds file, edit, read and command blocks in a streamed reply.
//!
//! Feed it only new RESPONSE text, never thinking or history. A block counts
//! only when complete, outside code fences and tagged with the chat's code.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Block {
    File {
        path: String,
        content: String,
    },
    Edit {
        path: String,
        old: String,
        new: String,
    },
    Read {
        path: String,
    },
    Run {
        command: String,
    },
}

#[derive(Debug, PartialEq)]
pub enum Item {
    Block(Block),
    /// Cut off or malformed: shown to the user, never acted on.
    Broken(String),
}

enum State {
    Text,
    Fence(String),
    File {
        path: String,
        lines: Vec<String>,
    },
    Run {
        lines: Vec<String>,
    },
    Edit {
        path: String,
        step: u8,
        old: Vec<String>,
        new: Vec<String>,
    },
}

pub struct Reader {
    code: String,
    pending: String,
    state: State,
    /// A command was found: the reply stops counting here.
    done: bool,
}

impl Reader {
    pub fn new(code: &str) -> Self {
        Reader {
            code: code.into(),
            pending: String::new(),
            state: State::Text,
            done: false,
        }
    }

    /// The file a block now being written belongs to.
    pub fn creating(&self) -> Option<&str> {
        match &self.state {
            State::File { path, .. } | State::Edit { path, .. } => Some(path),
            _ => None,
        }
    }

    fn in_block(&self) -> bool {
        matches!(
            self.state,
            State::File { .. } | State::Edit { .. } | State::Run { .. }
        )
    }

    /// Takes the next piece of the reply; tags may be split across pieces.
    pub fn push(&mut self, piece: &str) -> Vec<Item> {
        let mut found = Vec::new();
        self.pending += piece;
        while let Some(end) = self.pending.find('\n') {
            let line: String = self.pending.drain(..=end).collect();
            self.line(line.trim_end_matches(['\n', '\r']), &mut found);
        }
        // a command's closing tag counts before its newline arrives
        if matches!(self.state, State::Run { .. })
            && self.pending.contains(&format!("</ds-run-{}>", self.code))
        {
            let line = std::mem::take(&mut self.pending);
            self.line(&line, &mut found);
        }
        found
    }

    /// Call when the reply has ended.
    pub fn finish(&mut self) -> Vec<Item> {
        let mut found = Vec::new();
        if !self.pending.is_empty() {
            let line = std::mem::take(&mut self.pending);
            self.line(line.trim_end_matches('\r'), &mut found);
        }
        let open = match std::mem::replace(&mut self.state, State::Text) {
            State::File { path, .. } => Some(format!("the file block for {path} was cut off")),
            State::Edit { path, .. } => Some(format!("the edit block for {path} was cut off")),
            State::Run { lines } => Some(format!(
                "the command block was cut off after: {}",
                lines.join(" ").chars().take(200).collect::<String>()
            )),
            State::Text | State::Fence(_) => None,
        };
        found.extend(open.map(Item::Broken));
        found
    }

    fn line(&mut self, line: &str, found: &mut Vec<Item>) {
        if self.done {
            return;
        }
        let c = &self.code;
        let tag = line.trim();
        match &mut self.state {
            State::Fence(fence) => {
                if tag.starts_with(fence.as_str()) && tag.trim_start_matches(&fence[..1]).is_empty()
                {
                    self.state = State::Text;
                }
            }
            State::Text => {
                let ticks = tag.len() - tag.trim_start_matches('`').len();
                let tildes = tag.len() - tag.trim_start_matches('~').len();
                if ticks.max(tildes) >= 3 {
                    self.state = State::Fence(tag[..ticks.max(tildes)].into());
                    return;
                }
                let path = |kind: &str, end: &str| {
                    let path = tag
                        .strip_prefix(&format!("<ds-{kind}-{c} path=\""))?
                        .strip_suffix(end)?;
                    (!path.is_empty() && !path.contains('"')).then(|| path.to_string())
                };
                if let Some(path) = path("file", "\">") {
                    self.state = State::File {
                        path,
                        lines: Vec::new(),
                    };
                } else if let Some(path) = path("edit", "\">") {
                    self.state = State::Edit {
                        path,
                        step: 0,
                        old: Vec::new(),
                        new: Vec::new(),
                    };
                } else if let Some(path) = path("read", &format!("\"></ds-read-{c}>")) {
                    found.push(Item::Block(Block::Read { path }));
                } else if let Some(rest) = tag.strip_prefix(&format!("<ds-run-{c}>")) {
                    let rest = rest.to_string();
                    self.state = State::Run { lines: Vec::new() };
                    if !rest.is_empty() {
                        self.line(&rest, found);
                    }
                } else if ["file", "edit", "read", "run"]
                    .iter()
                    .any(|k| tag.starts_with(&format!("<ds-{k}-{c}")))
                {
                    found.push(Item::Broken(format!("a block tag is malformed: {tag}")));
                }
            }
            State::File { path, lines } => {
                if tag == format!("</ds-file-{c}>") {
                    let content = lines.iter().map(|l| format!("{l}\n")).collect();
                    let path = std::mem::take(path);
                    found.push(Item::Block(Block::File { path, content }));
                    self.state = State::Text;
                } else {
                    lines.push(line.into());
                }
            }
            State::Run { lines } => {
                if let Some((last, _)) = line.split_once(&format!("</ds-run-{c}>")) {
                    lines.push(last.into());
                    let command = lines.join("\n").trim().to_string();
                    if command.is_empty() {
                        found.push(Item::Broken("an empty command block".into()));
                    } else {
                        found.push(Item::Block(Block::Run { command }));
                        self.done = true;
                    }
                    self.state = State::Text;
                } else {
                    lines.push(line.into());
                }
            }
            State::Edit {
                path,
                step,
                old,
                new,
            } => match *step {
                // 0 before old, 1 in old, 2 between, 3 in new, 4 before the end
                0 if tag == format!("<old-{c}>") => *step = 1,
                1 if tag == format!("</old-{c}>") => *step = 2,
                1 => old.push(line.into()),
                2 if tag == format!("<new-{c}>") => *step = 3,
                3 if tag == format!("</new-{c}>") => *step = 4,
                3 => new.push(line.into()),
                4 if tag == format!("</ds-edit-{c}>") => {
                    let block = Block::Edit {
                        path: std::mem::take(path),
                        old: old.join("\n"),
                        new: new.join("\n"),
                    };
                    found.push(Item::Block(block));
                    self.state = State::Text;
                }
                _ if tag.is_empty() => {}
                _ => {
                    found.push(Item::Broken(format!(
                        "the edit block for {path} is malformed"
                    )));
                    self.state = State::Text;
                }
            },
        }
    }
}

/// A reply for showing: each block becomes one line.
pub fn fold(text: &str, code: &str) -> String {
    let mut reader = Reader::new(code);
    let mut out = String::new();
    let show = |items: Vec<Item>, out: &mut String| {
        for item in items {
            *out += &match item {
                Item::Block(Block::File { path, content }) => {
                    format!("▪ File {path} ({} lines)\n", content.lines().count())
                }
                Item::Block(Block::Edit { path, .. }) => format!("▪ Edit {path}\n"),
                Item::Block(Block::Read { path }) => format!("▪ Read {path}\n"),
                Item::Block(Block::Run { command }) => format!("▪ Run {command}\n"),
                Item::Broken(why) => format!("⚠ {why}\n"),
            };
        }
    };
    for line in text.lines() {
        let was = reader.in_block();
        let items = reader.push(&format!("{line}\n"));
        if !was && !reader.in_block() && items.is_empty() {
            out += line;
            out += "\n";
        }
        show(items, &mut out);
    }
    show(reader.finish(), &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_tag_may_share_its_line() {
        for reply in [
            "<ds-run-k3x9>ls -la</ds-run-k3x9>",
            "<ds-run-k3x9>\nls -la</ds-run-k3x9> done\n",
            "<ds-run-k3x9>ls -la\n</ds-run-k3x9>",
        ] {
            let mut reader = Reader::new("k3x9");
            let mut found = reader.push(reply);
            found.extend(reader.finish());
            let command = "ls -la".into();
            assert_eq!(found, [Item::Block(Block::Run { command })], "{reply}");
        }
    }

    fn read(reply: &str, piece: usize) -> Vec<Item> {
        let mut reader = Reader::new("k3x9");
        let chars: Vec<char> = reply.chars().collect();
        let mut found: Vec<Item> = chars
            .chunks(piece)
            .flat_map(|p| reader.push(&p.iter().collect::<String>()))
            .collect();
        found.extend(reader.finish());
        found
    }

    fn run(command: &str) -> Item {
        Item::Block(Block::Run {
            command: command.into(),
        })
    }

    const ALL: &str = "<ds-file-k3x9 path=\"a.txt\">\n```\nhi\n</ds-file-k3x9>\n<ds-edit-k3x9 path=\"b.rs\">\n<old-k3x9>\nlet a;\n</old-k3x9>\n<new-k3x9>\nlet b;\n</new-k3x9>\n</ds-edit-k3x9>\n<ds-read-k3x9 path=\"c.rs\"></ds-read-k3x9>\n<ds-run-k3x9>\ncargo test\n</ds-run-k3x9>";

    #[test]
    fn folding() {
        let reply = "Done:\n<ds-file-k3x9 path=\"a\">\n1\n2\n</ds-file-k3x9>\nbye";
        assert_eq!(fold(reply, "k3x9"), "Done:\n▪ File a (2 lines)\nbye\n");
    }

    #[test]
    fn split_tags() {
        let expected = vec![
            Item::Block(Block::File {
                path: "a.txt".into(),
                content: "```\nhi\n".into(),
            }),
            Item::Block(Block::Edit {
                path: "b.rs".into(),
                old: "let a;".into(),
                new: "let b;".into(),
            }),
            Item::Block(Block::Read {
                path: "c.rs".into(),
            }),
            run("cargo test"),
        ];
        for piece in [1, 3, 7, ALL.len()] {
            assert_eq!(read(ALL, piece), expected, "piece size {piece}");
        }
    }

    #[test]
    fn cut_off_block_does_nothing() {
        for cut in [
            "<ds-file-k3x9 path=\"a\">\nhalf",
            "<ds-run-k3x9>\nrm -rf x\n",
            "<ds-edit-k3x9 path=\"a\">\n<old-k3x9>\n",
        ] {
            assert!(matches!(read(cut, 4)[..], [Item::Broken(_)]), "{cut}");
        }
    }

    #[test]
    fn wrong_code_is_text() {
        assert_eq!(
            read(
                "<ds-run-0000>\nls\n</ds-run-0000>\n<ds-run>\nls\n</ds-run>",
                5
            ),
            []
        );
    }

    #[test]
    fn thinking_and_code_fences_are_not_read() {
        // thinking never reaches the reader: the caller feeds it RESPONSE text only
        assert_eq!(read("```\n<ds-run-k3x9>\nls\n</ds-run-k3x9>\n```\n", 5), []);
        assert_eq!(
            read("~~~~\n```\n<ds-run-k3x9>\nls\n</ds-run-k3x9>\n~~~~\n", 5),
            []
        );
    }

    #[test]
    fn only_the_first_command_counts() {
        let two = "<ds-run-k3x9>\nfirst\n</ds-run-k3x9>\n<ds-run-k3x9>\nsecond\n</ds-run-k3x9>\n";
        assert_eq!(read(two, 6), [run("first")]);
    }
}
