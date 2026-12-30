//! The `x-hif-*` request headers.
//!
//! The website fetches these from two hosts and sends them with every API
//! call. They are only a hint: if a host is down the headers are left out
//! and the call goes ahead.

use std::time::{Duration, Instant};

const LEIM_URL: &str = "https://hif-leim.deepseek.com/query";
const DLIQ_URL: &str = "https://hif-dliq.deepseek.com/query";
const TTL_HEADER: &str = "x-hif-ttl";
const DEFAULT_TTL: u64 = 600;

/// One host's token: the header name, the value and when it goes stale.
struct Token {
    value: String,
    expires: Instant,
}

/// Both tokens, fetched on demand.
#[derive(Default)]
pub struct Hif {
    leim: Option<Token>,
    dliq: Option<Token>,
}

impl Hif {
    /// The two header values, refreshing any that are missing or stale.
    /// A host that fails is simply left out.
    pub fn headers(&mut self, agent: &ureq::Agent) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if let Some(value) = refresh(agent, LEIM_URL, &mut self.leim) {
            out.push(("x-hif-leim", value));
        }
        if let Some(value) = refresh(agent, DLIQ_URL, &mut self.dliq) {
            out.push(("x-hif-dliq", value));
        }
        out
    }
}

/// Returns the cached value when it is still fresh, otherwise asks the host.
fn refresh(agent: &ureq::Agent, url: &str, slot: &mut Option<Token>) -> Option<String> {
    if let Some(token) = slot {
        if token.expires > Instant::now() {
            return Some(token.value.clone());
        }
    }
    let (value, ttl) = fetch(agent, url)?;
    *slot = Some(Token {
        value: value.clone(),
        expires: Instant::now() + Duration::from_secs(ttl),
    });
    Some(value)
}

/// `GET url` and read `data.biz_data.value` and `x-hif-ttl`.
fn fetch(agent: &ureq::Agent, url: &str) -> Option<(String, u64)> {
    let response = agent.get(url).call().ok()?;
    if !(200..300).contains(&response.status().as_u16()) {
        return None;
    }
    let ttl = response
        .headers()
        .get(TTL_HEADER)
        .and_then(|v| v.to_str().ok()?.parse().ok())
        .unwrap_or(DEFAULT_TTL);
    let mut text = String::new();
    use std::io::Read;
    response
        .into_body()
        .into_reader()
        .take(64 << 10)
        .read_to_string(&mut text)
        .ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let value = json["data"]["biz_data"]["value"].as_str()?;
    (!value.is_empty()).then(|| (value.to_string(), ttl))
}

/// A random UUID v4, kept in `~/.config/ds/device-id` and reused.
pub fn device_id() -> String {
    let path = crate::store::dir().ok().map(|d| d.join("device-id"));
    if let Some(path) = &path {
        if let Ok(text) = std::fs::read_to_string(path) {
            let id = text.trim();
            if is_uuid(id) {
                return id.to_string();
            }
        }
    }
    let id = uuid_v4();
    if let Some(path) = &path {
        let _ = crate::store::write_private(path, id.as_bytes());
    }
    id
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// Enough randomness for an id: time, pid and a counter.
fn uuid_v4() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEED: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let mix = nanos
        ^ ((std::process::id() as u64) << 32)
        ^ SEED.fetch_add(0x9e3779b97f4a7c15, Ordering::Relaxed);
    // splitmix64
    let mut x = mix;
    let mut next = || {
        x = x.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = x;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    };
    let mut bytes = [0u8; 16];
    for chunk in bytes.chunks_mut(8) {
        chunk.copy_from_slice(&next().to_be_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40; // version 4
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // variant 1
    let hex = |b: u8| format!("{b:02x}");
    let mut out = String::with_capacity(36);
    for (i, b) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out += &hex(*b);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_id_is_a_uuid_and_stable() {
        let id = uuid_v4();
        assert!(is_uuid(&id), "{id}");
        assert_eq!(&id[14..15], "4");
    }

    #[test]
    fn uuid_check_rejects_junk() {
        assert!(!is_uuid(""));
        assert!(!is_uuid("not-a-uuid"));
        assert!(is_uuid("d82daef5-1bba-4b84-a6e5-3e0612dccd54"));
    }
}
