//! Commands the user lets auto mode run without asking, each in one folder.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{actions, store};

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Allow {
    pub entries: Vec<Entry>,
    /// Folders where DeepSeek changed a file since the user last said yes.
    edited: Vec<PathBuf>,
    /// Places outside a folder that its commands may use: (folder, place).
    access: Vec<(PathBuf, PathBuf)>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Entry {
    pub dir: PathBuf,
    /// An exact command, or a beginning followed by ` *`.
    pub command: String,
}

impl Allow {
    pub fn file() -> Result<PathBuf, String> {
        Ok(store::dir().map_err(|e| e.to_string())?.join("allow.json"))
    }

    /// A missing or broken file allows nothing.
    pub fn load(file: &Path) -> Self {
        std::fs::read(file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, file: &Path) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        store::write_private(file, &json).map_err(|e| format!("{}: {e}", file.display()))
    }

    pub fn add(&mut self, dir: &Path, command: &str) -> Result<(), String> {
        let command = command.trim().to_string();
        if command.is_empty() || command == "*" {
            return Err("name the command to allow".into());
        }
        if !actions::dangers(&command).is_empty() {
            return Err("a command marked as dangerous is always asked".into());
        }
        let entry = Entry {
            dir: dir.into(),
            command,
        };
        if !self.entries.contains(&entry) {
            self.entries.push(entry);
        }
        Ok(())
    }

    /// `number` counts from 1, as listed.
    pub fn remove(&mut self, number: &str) -> Result<Entry, String> {
        match number.parse::<usize>() {
            Ok(n) if (1..=self.entries.len()).contains(&n) => Ok(self.entries.remove(n - 1)),
            _ => Err(format!("no entry {number}")),
        }
    }

    /// Lets commands of `dir` use `path`, given as the user typed it.
    pub fn grant(&mut self, dir: &Path, path: &str) -> Result<PathBuf, String> {
        let typed = match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
            (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
            _ => dir.join(path),
        };
        let full = typed.canonicalize().map_err(|e| format!("{path}: {e}"))?;
        let own = store::dir().and_then(|d| d.canonicalize());
        if own.is_ok_and(|own| own.starts_with(&full)) {
            return Err("that holds your ds login, so it is not given out".into());
        }
        let entry = (dir.to_path_buf(), full.clone());
        if !self.access.contains(&entry) {
            self.access.push(entry);
        }
        Ok(full)
    }

    pub fn granted(&self, dir: &Path) -> Vec<PathBuf> {
        let here = self.access.iter().filter(|(d, _)| d == dir);
        here.map(|(_, path)| path.clone()).collect()
    }

    /// `number` counts from 1 among this folder's places.
    pub fn revoke(&mut self, dir: &Path, number: &str) -> Result<(), String> {
        let n = number.parse::<usize>().ok().and_then(|n| n.checked_sub(1));
        let place = n.and_then(|n| self.granted(dir).into_iter().nth(n));
        let place = place.ok_or_else(|| format!("no entry {number}"))?;
        self.access.retain(|(d, p)| !(d == dir && *p == place));
        Ok(())
    }

    /// DeepSeek wrote a file: the next command here is asked again.
    pub fn edited(&mut self, dir: &Path) {
        if !self.edited.iter().any(|d| d == dir) {
            self.edited.push(dir.into());
        }
    }

    /// The user said yes to a command here.
    pub fn approved(&mut self, dir: &Path) {
        self.edited.retain(|d| !overlap(d, dir));
    }

    /// Whether auto mode may run this without asking.
    pub fn runs(&self, dir: &Path, command: &str) -> bool {
        actions::dangers(command).is_empty()
            && !self.edited.iter().any(|d| overlap(d, dir))
            && self
                .entries
                .iter()
                .any(|e| e.dir == dir && matches(&e.command, command))
    }
}

fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn matches(allowed: &str, command: &str) -> bool {
    if allowed == command {
        return true;
    }
    let Some(start) = allowed.strip_suffix(" *") else {
        return false;
    };
    // nothing that could chain on or redirect to something else
    command.strip_prefix(start).is_some_and(|rest| {
        (rest.is_empty() || rest.starts_with(' '))
            && !rest.contains(|c| ";|&<>$`()\n\r".contains(c))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_was_allowed_runs() {
        let (here, there) = (Path::new("/p"), Path::new("/q"));
        let mut allow = Allow::default();
        allow.add(here, "cargo test").unwrap();
        allow.add(here, "git log *").unwrap();
        assert!(allow.add(here, "*").is_err());
        assert!(allow.add(here, "sudo ls").is_err());
        assert!(allow.runs(here, "cargo test"));
        assert!(allow.runs(here, "git log -3"));
        for no in ["cargo test x", "git logs", "git log; id", "git log $(id)"] {
            assert!(!allow.runs(here, no), "{no}");
        }
        assert!(!allow.runs(there, "cargo test"));
        allow.edited(&here.join("sub"));
        assert!(!allow.runs(here, "cargo test"));
        allow.approved(here);
        assert!(allow.runs(here, "cargo test"));
        assert!(allow.remove("3").is_err());
        allow.remove("1").unwrap();
        assert!(!allow.runs(here, "cargo test"));
    }
}
