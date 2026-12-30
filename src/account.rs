//! `ds devices`, `training`, `export`, `delete --all` and `logout --all`.

use std::fs::{self, OpenOptions};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::net::Client;
use crate::{clean, confirm, daemon, store};

pub fn devices(api: &Client) -> Result<(), String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    for d in api.devices().map_err(|e| e.to_string())? {
        let days = now.saturating_sub(d.created_at as u64) / 86_400;
        let this = if d.is_current { "  (this login)" } else { "" };
        println!(
            "{} on {} ({}), signed in {days} days ago{this}",
            clean(&d.device_name),
            clean(&d.os),
            clean(&d.client_platform),
        );
    }
    Ok(())
}

pub fn training(api: &Client, set: Option<bool>) -> Result<(), String> {
    if let Some(on) = set {
        api.set_training(on).map_err(|e| e.to_string())?;
    }
    let on = set.map_or_else(|| api.training(), Ok);
    let on = if on.map_err(|e| e.to_string())? {
        "on"
    } else {
        "off"
    };
    println!("training on your chats: {on}");
    Ok(())
}

/// Saves the last export. Its start call is not recorded, so it is asked for
/// on the website.
pub fn export(api: &Client, path: &str) -> Result<(), String> {
    let export = api.export().map_err(|e| e.to_string())?;
    let (Some("FINISHED"), Some(url)) = (export.status.as_deref(), export.history_download_url)
    else {
        return Err(
            "no export is ready: ask for one on the website (Settings > Data), then run this again"
                .into(),
        );
    };
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path).map_err(|e| format!("{path}: {e}"))?;
    if let Err(error) = api.download(&url, &mut file) {
        let _ = fs::remove_file(path); // half a file is no use
        return Err(error.to_string());
    }
    println!("saved {path}: it holds all the chats in the export");
    Ok(())
}

pub fn delete_all(api: &Client) -> Result<(), String> {
    if !confirm("Delete EVERY chat on DeepSeek? This cannot be undone.") {
        return Err("nothing was deleted".into());
    }
    api.delete_all().map_err(|e| e.to_string())?;
    let _ = daemon::call(daemon::Request::Quit); // none running is fine
    let chats = store::dir().map_err(|e| e.to_string())?.join("chats.json");
    match fs::remove_file(&chats) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("deleted on DeepSeek, but {}: {e}", chats.display()))
        }
        _ => {
            println!("deleted every chat");
            Ok(())
        }
    }
}

/// True when DeepSeek ended the sessions, so the local login can go too.
pub fn logout_all(api: &Client) -> Result<(), String> {
    if !confirm("Sign out of DeepSeek everywhere, browsers and apps included?") {
        return Err("still signed in".into());
    }
    api.logout_all().map_err(|e| e.to_string())
}
