mod browser;
mod endpoints;
mod hif;
mod pow;
mod stream;
mod types;

use std::fmt;
use std::io::{BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use ureq::{Body, http::Response};

pub use browser::{
    Browser, known as known_browser, login as browser_login, login_with_cookies as cookie_login,
};
pub use types::Session;

const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:132.0) Gecko/20100101 Firefox/132.0";

#[derive(Debug, PartialEq)]
pub enum Error {
    Login {
        endpoint: &'static str,
    },
    HumanCheck {
        endpoint: &'static str,
    },
    Refused {
        endpoint: &'static str,
    },
    SlowDown {
        endpoint: &'static str,
        wait: Option<u64>,
    },
    ApiChanged {
        endpoint: &'static str,
        field: String,
    },
    Api {
        endpoint: &'static str,
        code: i64,
        message: String,
    },
    Network {
        endpoint: &'static str,
        message: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Login { endpoint } => {
                write!(f, "{endpoint}: not logged in, run `ds login --token`")
            }
            Error::HumanCheck { endpoint } => {
                write!(
                    f,
                    "{endpoint}: DeepSeek asks for a human check (run again with --browser)"
                )
            }
            Error::Refused { endpoint } => {
                write!(
                    f,
                    "{endpoint}: DeepSeek refused the direct request (run again with --browser)"
                )
            }
            Error::SlowDown {
                endpoint,
                wait: Some(s),
            } => write!(f, "{endpoint}: slow down, wait {s}s"),
            Error::SlowDown {
                endpoint,
                wait: None,
            } => write!(f, "{endpoint}: slow down and try later"),
            Error::ApiChanged { endpoint, field } => {
                write!(f, "{endpoint}: the API changed, bad field {field}")
            }
            Error::Api {
                endpoint,
                code,
                message,
            } => {
                // server text: keep control sequences off the terminal
                let message: String = message.chars().filter(|c| !c.is_control()).collect();
                write!(f, "{endpoint}: error {code} {message}")
            }
            Error::Network { endpoint, message } => write!(f, "{endpoint}: network: {message}"),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Event {
    Ready {
        message_id: i64,
    },
    Searching,
    /// the reply ended early and DeepSeek can write the rest
    Incomplete,
    Think(String),
    Text(String),
    Title(String),
}

pub struct Message<'a> {
    pub chat: &'a str,
    /// The reply this message follows; `None` starts the chat.
    pub parent: Option<i64>,
    pub prompt: &'a str,
    pub think: bool,
    pub search: bool,
    /// Ids from `upload`.
    pub files: &'a [String],
}

pub struct History {
    /// The reply the next message follows.
    pub parent: Option<i64>,
    pub messages: Vec<Past>,
}

pub struct Past {
    pub user: bool,
    pub text: String,
    pub think: String,
}

/// What a request carries.
enum Payload<'a> {
    /// A plain read.
    Get,
    Query((&'a str, &'a str)),
    Json(&'a Value),
    /// Content type and bytes.
    Bytes(&'a str, &'a [u8]),
    /// The same, telling how much has gone out, in percent.
    Upload(&'a str, &'a [u8], &'a AtomicU64),
}

/// Bytes on their way out.
struct Counted<'a> {
    bytes: &'a [u8],
    at: usize,
    percent: &'a AtomicU64,
}

impl std::io::Read for Counted<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let n = std::io::Read::read(&mut &self.bytes[self.at..], out)?;
        self.at += n;
        let percent = self.at * 100 / self.bytes.len().max(1);
        self.percent.store(percent as u64, Ordering::Relaxed);
        Ok(n)
    }
}

pub struct Client {
    agent: ureq::Agent,
    base: String,
    token: String,
    /// `--debug`: where the log goes.
    log: Option<PathBuf>,
    /// `--browser`: every call is made by this browser, not by ds.
    window: Option<Browser>,
    /// The `x-hif-*` tokens, fetched on demand.
    hif: std::sync::Mutex<hif::Hif>,
}

impl Client {
    pub fn new(token: String, log: Option<PathBuf>) -> Self {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0) // never carry the token somewhere else
            .user_agent(USER_AGENT)
            .timeout_connect(Some(Duration::from_secs(15)))
            // ponytail: no limit on the body, a stalled reply needs Ctrl+C
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .build()
            .new_agent();
        Client {
            agent,
            base: endpoints::BASE.into(),
            token,
            log,
            window: None,
            hif: std::sync::Mutex::new(hif::Hif::default()),
        }
    }

    /// The same login, but with every call going through this browser.
    pub fn via(&self, window: Option<Browser>) -> Self {
        Client {
            agent: self.agent.clone(),
            base: self.base.clone(),
            token: self.token.clone(),
            log: self.log.clone(),
            window,
            hif: std::sync::Mutex::new(hif::Hif::default()),
        }
    }

    /// The first page only: how to ask for the next is not recorded yet.
    pub fn list_sessions(&self) -> Result<Vec<Session>, Error> {
        let ep = endpoints::LIST_SESSIONS;
        let query = Payload::Query(endpoints::LIST_SESSIONS_QUERY);
        let page: types::SessionPage = self.request(ep, query, &[], |r| unwrap(ep, r))?;
        Ok(page.chat_sessions)
    }

    pub fn create_session(&self) -> Result<String, Error> {
        let ep = endpoints::CREATE_SESSION;
        let body = json!({});
        let made: types::Created =
            self.request(ep, Payload::Json(&body), &[], |r| unwrap(ep, r))?;
        Ok(made.chat_session.id)
    }

    /// Fetches and solves a challenge: the value of the proof-of-work header.
    pub fn check_pow(&self) -> Result<String, Error> {
        self.solve_pow(endpoints::POW_TARGET)
    }

    pub fn history(&self, chat: &str) -> Result<History, Error> {
        let ep = endpoints::HISTORY;
        let query = Payload::Query((endpoints::HISTORY_QUERY, chat));
        let got: types::History = self.request(ep, query, &[], |r| unwrap(ep, r))?;
        Ok(got.into())
    }

    /// Uploads a file and waits until DeepSeek has read it. Returns its id.
    /// `percent` is what has gone out; DeepSeek reads it once that is 100.
    pub fn upload(
        &self,
        name: &str,
        mime: &str,
        bytes: &[u8],
        percent: &AtomicU64,
    ) -> Result<String, Error> {
        percent.store(0, Ordering::Relaxed);
        let ep = endpoints::UPLOAD;
        if self.window.is_some() {
            return Err(Error::Api {
                endpoint: ep,
                code: 0,
                message: "files cannot be uploaded in browser mode".into(),
            });
        }
        let pow = self.solve_pow(endpoints::UPLOAD_TARGET)?;
        let size = bytes.len().to_string();
        let (kind, body) = multipart(name, mime, bytes);
        let headers = [
            (endpoints::POW_HEADER, pow.as_str()),
            (endpoints::FILE_SIZE_HEADER, size.as_str()),
            endpoints::MODEL_TYPE,
            endpoints::UPLOAD_THINKING,
        ];
        let mut file: types::File =
            self.request(ep, Payload::Upload(&kind, &body, percent), &headers, |r| {
                unwrap(ep, r)
            })?;
        let ep = endpoints::FETCH_FILES;
        for _ in 0..60 {
            match file.status.as_str() {
                "SUCCESS" => return Ok(file.id),
                "PENDING" | "PARSING" => std::thread::sleep(Duration::from_secs(1)),
                _ => break,
            }
            let query = Payload::Query((endpoints::FETCH_FILES_QUERY, &file.id));
            let got: types::Files = self.request(ep, query, &[], |r| unwrap(ep, r))?;
            file = got.files.into_iter().next().ok_or(Error::ApiChanged {
                endpoint: ep,
                field: "files".into(),
            })?;
        }
        Err(Error::Api {
            endpoint: ep,
            code: 0,
            message: format!("{name} was not accepted: {}", file.status),
        })
    }

    fn solve_pow(&self, target: &str) -> Result<String, Error> {
        let ep = endpoints::POW_CHALLENGE;
        let body = json!({ "target_path": target });
        let data: types::PowData =
            self.request(ep, Payload::Json(&body), &[], |r| unwrap(ep, r))?;
        let c = data.challenge;
        let changed = |field: &str| Error::ApiChanged {
            endpoint: ep,
            field: field.into(),
        };
        if c.algorithm != endpoints::POW_ALGORITHM {
            return Err(changed("algorithm"));
        }
        let answer = pow::solve(&c.challenge, &c.salt, c.expire_at, c.difficulty)
            .ok_or_else(|| changed("challenge (no answer found)"))?;
        let header = types::PowAnswer {
            algorithm: &c.algorithm,
            challenge: &c.challenge,
            salt: &c.salt,
            answer,
            signature: &c.signature,
            target_path: &c.target_path,
        };
        Ok(base64(&serde_json::to_vec(&header).expect("plain strings")))
    }

    /// Asks DeepSeek to stop writing a reply.
    pub fn stop(&self, chat: &str, message: i64) -> Result<(), Error> {
        let body = json!({ "chat_session_id": chat, "message_id": message });
        self.done(endpoints::STOP, &body)
    }

    pub fn rename(&self, chat: &str, title: &str) -> Result<(), Error> {
        let body = json!({ "chat_session_id": chat, "title": title });
        self.done(endpoints::RENAME, &body)
    }

    pub fn delete(&self, chat: &str) -> Result<(), Error> {
        let body = json!({ "chat_session_ids": [chat] });
        self.done(endpoints::DELETE, &body)
    }

    pub fn pin(&self, chat: &str, pinned: bool) -> Result<(), Error> {
        let body = json!({ "chat_session_ids": [chat], "pinned": pinned });
        self.done(endpoints::PIN, &body)
    }

    /// Asks for the rest of a reply that stopped. The stream starts with all
    /// of it so far.
    pub fn resume(
        &self,
        chat: &str,
        message: i64,
        on: &mut dyn FnMut(Event) -> bool,
    ) -> Result<(), Error> {
        let ep = endpoints::CONTINUE;
        let body = json!({
            "chat_session_id": chat,
            "message_id": message,
            "fallback_to_resume": true,
        });
        self.request(ep, Payload::Json(&body), &[], |r| {
            if r.body().mime_type() == Some("text/event-stream") {
                return stream::read(BufReader::new(r.into_body().into_reader()), on);
            }
            unwrap::<Value>(ep, r)?;
            Err(Error::ApiChanged {
                endpoint: ep,
                field: "content-type".into(),
            })
        })
    }

    /// A call whose answer is only yes or an error.
    fn done(&self, ep: &'static str, body: &Value) -> Result<(), Error> {
        self.request(ep, Payload::Json(body), &[], |r| unwrap::<Value>(ep, r))?;
        Ok(())
    }

    /// Sends once. Never retries: that is the user's call. When `on` returns
    /// false the reply is left unread and the connection closed.
    pub fn send_message(&self, m: Message, on: &mut dyn FnMut(Event) -> bool) -> Result<(), Error> {
        if let Some(window) = &self.window {
            // the page picks the parent message and its own thinking and search switches
            return browser::send(window, m.chat, m.prompt, on);
        }
        let ep = endpoints::COMPLETION;
        let pow = self.check_pow()?;
        let body = serde_json::to_value(types::Completion {
            chat_session_id: m.chat,
            parent_message_id: m.parent,
            prompt: m.prompt,
            ref_file_ids: m.files,
            thinking_enabled: m.think,
            search_enabled: m.search,
        })
        .expect("plain values");
        let headers = [(endpoints::POW_HEADER, pow.as_str())];
        self.request(ep, Payload::Json(&body), &headers, |r| {
            if r.body().mime_type() == Some("text/event-stream") {
                return stream::read(BufReader::new(r.into_body().into_reader()), on);
            }
            // errors come back as the usual envelope instead of a stream
            unwrap::<Value>(ep, r)?;
            Err(Error::ApiChanged {
                endpoint: ep,
                field: "content-type".into(),
            })
        })
    }

    /// The only place a request is built, sent and logged.
    fn request<T>(
        &self,
        ep: &'static str,
        payload: Payload,
        extra: &[(&str, &str)],
        read: impl FnOnce(Response<Body>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let start = Instant::now();
        let url = format!("{}{ep}", self.base);
        let auth = format!("Bearer {}", self.token);
        let device_id = hif::device_id();
        let mut headers: Vec<(&str, &str)> = vec![
            ("authorization", auth.as_str()),
            endpoints::CLIENT_PLATFORM,
            endpoints::CLIENT_VERSION,
            endpoints::CLIENT_BUNDLE_ID,
            endpoints::CLIENT_LOCALE,
            endpoints::CLIENT_TIMEZONE_OFFSET,
            (endpoints::DEVICE_ID_HEADER, device_id.as_str()),
            endpoints::DEVICE_MODEL_HEADER,
        ];
        headers.extend_from_slice(extra);
        // The website sends these as a hint; if a host is down they are omitted.
        let hif = if self.window.is_none() {
            self.hif.lock().unwrap().headers(&self.agent)
        } else {
            Vec::new()
        };
        for (name, value) in &hif {
            headers.push((name, value.as_str()));
        }
        if self.window.is_none() && self.log.is_some() {
            eprintln!("{ep}: user-agent: {USER_AGENT}");
            for (name, value) in &headers {
                let secret = *name == "authorization"
                    || *name == endpoints::POW_HEADER
                    || *name == endpoints::HIF_LEIM_HEADER
                    || *name == endpoints::HIF_DLIQ_HEADER;
                eprintln!("{ep}: {name}: {}", if secret { "(hidden)" } else { value });
            }
        }
        let network = |e: ureq::Error| Error::Network {
            endpoint: ep,
            message: e.to_string(),
        };
        let post = |kind: &str| {
            let mut r = self.agent.post(&url).header("content-type", kind);
            for (name, value) in &headers {
                r = r.header(*name, *value);
            }
            r
        };
        let sent = match (&self.window, payload) {
            (Some(window), payload) => self.page_request(window, ep, &url, payload),
            (None, Payload::Get) => {
                let mut r = self.agent.get(&url);
                for (name, value) in &headers {
                    r = r.header(*name, *value);
                }
                r.call().map_err(network)
            }
            (None, Payload::Query((key, value))) => {
                let mut r = self.agent.get(&url).query(key, value);
                for (name, value) in &headers {
                    r = r.header(*name, *value);
                }
                r.call().map_err(network)
            }
            (None, Payload::Json(body)) => post("application/json")
                .send(body.to_string())
                .map_err(network),
            (None, Payload::Bytes(kind, bytes)) => post(kind).send(bytes).map_err(network),
            (None, Payload::Upload(kind, bytes, percent)) => {
                let mut body = Counted {
                    bytes,
                    at: 0,
                    percent,
                };
                post(kind)
                    .header("content-length", bytes.len().to_string())
                    .send(ureq::SendBody::from_reader(&mut body))
                    .map_err(network)
            }
        };
        let mut status = 0;
        let result = sent.and_then(|response| {
            status = response.status().as_u16();
            check_status(ep, &response)?;
            read(response)
        });
        if let Some(path) = &self.log {
            let time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let error = result
                .as_ref()
                .err()
                .map_or_else(|| "-".into(), Error::to_string);
            let ms = start.elapsed().as_millis();
            // a log that cannot be written must not fail the call
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(file, "{time} {ep} status={status} {ms}ms error={error}");
            }
        }
        result
    }
}

/// One file as a form upload: the content type and the body.
fn multipart(name: &str, mime: &str, bytes: &[u8]) -> (String, Vec<u8>) {
    let edge = format!(
        "----ds{:x}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let name: String = name
        .chars()
        .filter(|c| !c.is_control() && *c != '"')
        .collect();
    let mut body = format!(
        "--{edge}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\
         Content-Type: {mime}\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{edge}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={edge}"), body)
}

impl Client {
    /// A call made by the browser, as an ordinary response. The page supplies
    /// its own `authorization`.
    fn page_request(
        &self,
        window: &Browser,
        ep: &'static str,
        url: &str,
        payload: Payload<'_>,
    ) -> Result<Response<Body>, Error> {
        let (url, body) = match payload {
            Payload::Get => (url.to_string(), None),
            Payload::Query((key, value)) => (format!("{url}?{key}={value}"), None),
            Payload::Json(body) => (url.to_string(), Some(body)),
            // `upload` refuses browser mode before this
            Payload::Bytes(..) | Payload::Upload(..) => (url.to_string(), None),
        };
        let mut headers = vec![endpoints::CLIENT_PLATFORM, endpoints::CLIENT_VERSION];
        if body.is_some() {
            headers.push(("content-type", "application/json"));
        }
        let text = body.map(Value::to_string);
        let got = browser::fetch(window, &url, &headers, text.as_deref())?;
        let mut response = Response::builder().status(got.status);
        if got.waf {
            response = response.header(endpoints::HUMAN_CHECK_HEADER, "1");
        }
        if let Some(wait) = got.retry_after {
            response = response.header("retry-after", wait);
        }
        let body = Body::builder()
            .mime_type(got.mime)
            .data(got.body.into_bytes());
        response.body(body).map_err(|e| Error::Network {
            endpoint: ep,
            message: e.to_string(),
        })
    }
}

fn check_status(endpoint: &'static str, r: &Response<Body>) -> Result<(), Error> {
    if r.headers().contains_key(endpoints::HUMAN_CHECK_HEADER) {
        return Err(Error::HumanCheck { endpoint });
    }
    match r.status().as_u16() {
        200..=299 => Ok(()),
        401 => Err(Error::Login { endpoint }),
        403 => Err(Error::Refused { endpoint }),
        429 => {
            let wait = r
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()?.parse().ok());
            Err(Error::SlowDown { endpoint, wait })
        }
        code => Err(Error::Api {
            endpoint,
            code: code.into(),
            message: "HTTP error".into(),
        }),
    }
}

/// `{code, msg, data: {biz_code, biz_msg, biz_data}}` to `biz_data`.
fn unwrap<T: DeserializeOwned>(endpoint: &'static str, r: Response<Body>) -> Result<T, Error> {
    let mut text = String::new();
    r.into_body()
        .into_reader()
        .take(16 << 20)
        .read_to_string(&mut text)
        .map_err(|e| Error::Network {
            endpoint,
            message: e.to_string(),
        })?;
    let changed = |e: serde_json::Error| {
        // only the field name: serde's other messages can quote the data
        let message = e.to_string();
        let field = match message.split_once("missing field `") {
            Some((_, rest)) => rest.split('`').next().unwrap_or_default().to_string(),
            None => format!("near column {}", e.column()),
        };
        Error::ApiChanged { endpoint, field }
    };
    // error replies may have null data, so look at the codes first
    let raw: types::Envelope<Value> = serde_json::from_str(&text).map_err(changed)?;
    let failed = |code, message| match code {
        endpoints::INVALID_TOKEN => Error::Login { endpoint },
        _ => Error::Api {
            endpoint,
            code,
            message,
        },
    };
    if raw.code != 0 {
        return Err(failed(raw.code, raw.msg));
    }
    let missing = |field: &str| Error::ApiChanged {
        endpoint,
        field: field.into(),
    };
    let data = raw.data.ok_or_else(|| missing("data"))?;
    if data.biz_code != 0 {
        return Err(failed(data.biz_code, data.biz_msg));
    }
    // null for calls that only say yes; a struct still refuses it below
    let biz = data.biz_data.unwrap_or_default();
    serde_json::from_value(biz).map_err(changed)
}

pub fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let mut n = [0u8; 4];
        n[1..=chunk.len()].copy_from_slice(chunk);
        let n = u32::from_be_bytes(n);
        for i in 0..4 {
            let used = i <= chunk.len();
            out.push(if used {
                ABC[(n >> (18 - 6 * i)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    out
}

mod account;
mod voice;
pub use endpoints::VOICE_RATE;
#[cfg(test)]
mod tests;
