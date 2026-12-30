//! Keeps a command DeepSeek asked for inside its folder. The kernel enforces it
//! (Landlock, Linux), so it does not depend on reading the command. It limits
//! files only, not the network or local sockets.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};

/// Programs and settings any command needs: read and run only.
const SYSTEM: [&str; 11] = [
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/etc",
    "/proc",
    "/dev/urandom",
    "/dev/zero",
    "/run/systemd/resolve",
];
/// Read and write as well.
const SCRATCH: [&str; 3] = ["/tmp", "/dev/null", "/dev/tty"];

pub const ENFORCED: bool = cfg!(target_os = "linux");

/// Starts the command able to write only in `dirs` and scratch space.
#[cfg(target_os = "linux")]
pub fn spawn(command: &mut Command, dirs: &[PathBuf]) -> Result<Child, String> {
    use landlock::{
        ABI, Access, AccessFs, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus,
        path_beneath_rules,
    };
    let confine = || -> Result<(), landlock::RulesetError> {
        let abi = ABI::V3;
        let status = Ruleset::default()
            .handle_access(AccessFs::from_all(abi))?
            .create()?
            .add_rules(path_beneath_rules(SYSTEM, AccessFs::from_read(abi)))?
            .add_rules(path_beneath_rules(SCRATCH, AccessFs::from_all(abi)))?
            .add_rules(path_beneath_rules(dirs, AccessFs::from_all(abi)))?
            .restrict_self()?;
        assert!(status.ruleset != RulesetStatus::NotEnforced, "not enforced");
        Ok(())
    };
    // the limit holds for this thread and what it starts, not for ds
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                confine().map_err(|e| format!("cannot limit the command: {e}"))?;
                command
                    .spawn()
                    .map_err(|e| format!("could not start the command: {e}"))
            })
            .join()
            .unwrap_or_else(|_| Err("this system cannot limit commands, so none was run".into()))
    })
}

#[cfg(not(target_os = "linux"))]
pub fn spawn(command: &mut Command, _dirs: &[PathBuf]) -> Result<Child, String> {
    command
        .spawn()
        .map_err(|e| format!("could not start the command: {e}"))
}

/// Existing paths the command names that it will not be able to reach.
pub fn outside(command: &str, root: &Path, granted: &[PathBuf]) -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut found: Vec<PathBuf> = command
        .split(|c: char| c.is_whitespace() || ";|&()<>`'\"=".contains(c))
        .filter_map(|word| {
            let path = match (word.strip_prefix('~'), &home) {
                (Some(rest), Some(home)) => home.join(rest.trim_start_matches('/')),
                _ if word.starts_with('/') || word.split('/').any(|p| p == "..") => root.join(word),
                _ => return None,
            };
            path.canonicalize().ok()
        })
        .filter(|path| {
            let inside = |dir: &Path| dir.canonicalize().is_ok_and(|d| path.starts_with(d));
            !inside(root)
                && !granted.iter().any(|g| inside(g))
                && !SYSTEM.iter().chain(&SCRATCH).any(|s| path.starts_with(s))
        })
        .collect();
    found.sort();
    found.dedup();
    found
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_command_stays_in_its_folder() {
        // not under /tmp, which every command may use
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!(".sandbox-test-{}", std::process::id()));
        let (inside, other) = (base.join("in"), base.join("other"));
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("f"), "x").unwrap();
        let run = |script: &str, dirs: &[PathBuf]| {
            let mut shell = Command::new("sh");
            shell.args(["-c", script]).current_dir(&inside);
            spawn(&mut shell, dirs).unwrap().wait().unwrap().success()
        };
        let only = [inside.clone()];
        assert!(run("echo hi > made && cat made", &only));
        assert!(!run("cat ../other/f", &only));
        assert!(!run("echo y > ../other/f", &only));
        assert!(run("cat ../other/f", &[inside.clone(), other.clone()]));
        let named = outside("cat ../other/f made /etc/hostname", &inside, &[]);
        assert_eq!(named, [other.join("f").canonicalize().unwrap()]);
        assert!(outside("cat ../other/f", &inside, std::slice::from_ref(&other)).is_empty());
        std::fs::remove_dir_all(&base).unwrap();
    }
}
