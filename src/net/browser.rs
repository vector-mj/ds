//! Real, visible Chrome with its own `ds` profile: DeepSeek's page sends the
//! message and ds reads the reply. Nothing is hidden or imitated, and the user
//! solves any human check.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Error, Event, endpoints, stream};

/// Time for the user to solve a human check in the window.
const CHECK_WAIT: Duration = Duration::from_secs(300);
const EP: &str = "browser tab";

fn failed(message: impl Into<String>) -> Error {
    Error::Network {
        endpoint: EP,
        message: message.into(),
    }
}

fn io_failed(e: io::Error) -> Error {
    failed(e.to_string())
}

fn find_chrome() -> Result<PathBuf, Error> {
    let candidates: Vec<PathBuf> = if cfg!(windows) {
        ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"]
            .iter()
            .filter_map(std::env::var_os)
            .map(|base| PathBuf::from(base).join(r"Google\Chrome\Application\chrome.exe"))
            .collect()
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
        ]
        .iter()
        .flat_map(|name| std::env::split_paths(&path).map(move |dir| dir.join(name)))
        .collect()
    };
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| failed("Chrome is not installed"))
}

fn need_desktop() -> Result<(), Error> {
    let set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    if cfg!(windows) || set("DISPLAY") || set("WAYLAND_DISPLAY") {
        return Ok(());
    }
    Err(failed(
        "no display: the browser needs a desktop. `ds login --token` works without one",
    ))
}

fn chrome(profile: &Path) -> Result<Command, Error> {
    let mut command = Command::new(find_chrome()?);
    command
        .arg(format!("--user-data-dir={}", profile.display()))
        .args(["--no-first-run", "--no-default-browser-check"])
        .stderr(Stdio::null());
    Ok(command)
}

/// The DevTools connection: NUL-ended messages on a pipe, or a websocket.
struct Tab {
    child: Child,
    send: Box<dyn Write + Send>,
    websocket: bool,
    messages: Receiver<Value>,
    events: VecDeque<Value>,
    last: u64,
    session: Option<String>,
}

impl Tab {
    fn open(profile: &Path, extra: &[&str], port: bool) -> Result<Self, Error> {
        let mut tab = if port {
            Self::by_port(profile, extra)?
        } else {
            Self::by_pipe(profile, extra)?
        };
        let target = tab.call("Target.createTarget", json!({ "url": "about:blank" }))?;
        let attach = json!({ "targetId": target["targetId"], "flatten": true });
        let session = tab.call("Target.attachToTarget", attach)?;
        tab.session = session["sessionId"].as_str().map(String::from);
        Ok(tab)
    }

    fn new(
        child: Child,
        send: Box<dyn Write + Send>,
        websocket: bool,
        messages: Receiver<Value>,
    ) -> Self {
        Tab {
            child,
            send,
            websocket,
            messages,
            events: VecDeque::new(),
            last: 0,
            session: None,
        }
    }

    /// Chrome reads commands on fd 3 and answers on fd 4; the shell puts our
    /// pipes there.
    fn by_pipe(profile: &Path, extra: &[&str]) -> Result<Self, Error> {
        let chrome = chrome(profile)?;
        let mut shell = Command::new("sh");
        shell
            .args(["-c", r#"exec "$0" "$@" 3<&0 4>&1 </dev/null >/dev/null"#])
            .arg(chrome.get_program())
            .args(chrome.get_args())
            .arg("--remote-debugging-pipe")
            .args(extra)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = shell.spawn().map_err(io_failed)?;
        let send = Box::new(child.stdin.take().expect("piped"));
        let receive = BufReader::new(child.stdout.take().expect("piped"));
        let (tx, messages) = mpsc::channel();
        std::thread::spawn(move || {
            for message in receive.split(0) {
                let Ok(Ok(value)) = message.map(|m| serde_json::from_slice(&m)) else {
                    break;
                };
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        Ok(Self::new(child, send, false, messages))
    }

    /// Chrome picks a localhost port and writes it into the profile.
    fn by_port(profile: &Path, extra: &[&str]) -> Result<Self, Error> {
        let file = profile.join("DevToolsActivePort");
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io_failed(e)),
            _ => {}
        }
        let child = chrome(profile)?
            .arg("--remote-debugging-port=0")
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .map_err(io_failed)?;
        let start = Instant::now();
        let (port, path) = loop {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            if let Some((port, path)) = text.split_once('\n') {
                break (port.to_string(), path.trim().to_string());
            }
            if start.elapsed() > Duration::from_secs(30) {
                return Err(failed("Chrome did not open its port"));
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let mut socket = TcpStream::connect(format!("127.0.0.1:{port}")).map_err(io_failed)?;
        let hello = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: ZHMtY2hyb21lLWRldnRvb2w=\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        socket.write_all(hello.as_bytes()).map_err(io_failed)?;
        let mut receive = BufReader::new(socket.try_clone().map_err(io_failed)?);
        let mut line = String::new();
        receive.read_line(&mut line).map_err(io_failed)?;
        if !line.contains(" 101 ") {
            return Err(failed("Chrome refused the connection"));
        }
        while line != "\r\n" {
            line.clear();
            if receive.read_line(&mut line).map_err(io_failed)? == 0 {
                return Err(failed("Chrome closed the connection"));
            }
        }
        let (tx, messages) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(message) = read_frames(&mut receive) {
                let Ok(value) = serde_json::from_slice(&message) else {
                    break;
                };
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        Ok(Self::new(child, Box::new(socket), true, messages))
    }

    fn write(&mut self, message: &Value) -> Result<(), Error> {
        let mut bytes = serde_json::to_vec(message).expect("plain values");
        if self.websocket {
            bytes = frame(&bytes);
        } else {
            bytes.push(0);
        }
        self.send
            .write_all(&bytes)
            .and_then(|()| self.send.flush())
            .map_err(io_failed)
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        self.last += 1;
        let id = self.last;
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = &self.session {
            message["sessionId"] = session.as_str().into();
        }
        self.write(&message)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let wait = deadline.saturating_duration_since(Instant::now());
            let mut got = self
                .messages
                .recv_timeout(wait)
                .map_err(|_| failed("Chrome stopped answering"))?;
            if got["id"] == id {
                return match got.get("error") {
                    Some(e) => Err(failed(format!("{method}: {}", e["message"]))),
                    None => Ok(got["result"].take()),
                };
            }
            if got.get("method").is_some() {
                self.events.push_back(got);
            }
        }
    }

    fn event(&mut self, wait: Duration) -> Option<Value> {
        if let Some(event) = self.events.pop_front() {
            return Some(event);
        }
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let got = self.messages.recv_timeout(left).ok()?;
            if got.get("method").is_some() {
                return Some(got);
            }
        }
    }

    fn evaluate(&mut self, expression: &str) -> Result<Value, Error> {
        let params = json!({ "expression": expression, "returnByValue": true });
        let mut result = self.call("Runtime.evaluate", params)?;
        Ok(result["result"]["value"].take())
    }

    /// Polls until the expression is true.
    fn wait_for(&mut self, expression: &str, wait: Duration) -> Result<(), Error> {
        let deadline = Instant::now() + wait;
        while self.evaluate(expression)? != true {
            if Instant::now() > deadline {
                return Err(failed("the page did not become ready"));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }
}

impl Drop for Tab {
    /// Asks Chrome to close, so it saves its profile; kills it if it will not.
    fn drop(&mut self) {
        self.session = None;
        let _ = self.write(&json!({ "id": 0, "method": "Browser.close" }));
        let deadline = Instant::now() + Duration::from_secs(5);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One masked text frame, as a websocket client must send it.
fn frame(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x81];
    match data.len() {
        n @ 0..126 => out.push(0x80 | n as u8),
        n @ 126..65536 => {
            out.push(0x80 | 126);
            out.extend((n as u16).to_be_bytes());
        }
        n => {
            out.push(0x80 | 127);
            out.extend((n as u64).to_be_bytes());
        }
    }
    // ponytail: a zero mask; masking guards proxies, and this is localhost
    out.extend([0; 4]);
    out.extend_from_slice(data);
    out
}

/// One whole message from the server, which may come in several frames.
fn read_frames(from: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut message = Vec::new();
    loop {
        let mut head = [0; 2];
        from.read_exact(&mut head)?;
        let length = match head[1] & 0x7f {
            126 => {
                let mut n = [0; 2];
                from.read_exact(&mut n)?;
                u16::from_be_bytes(n).into()
            }
            127 => {
                let mut n = [0; 8];
                from.read_exact(&mut n)?;
                u64::from_be_bytes(n)
            }
            n => n.into(),
        };
        if length > 64 << 20 || head[1] & 0x80 != 0 {
            return Err(io::Error::other("unexpected frame"));
        }
        let mut data = vec![0; length as usize];
        from.read_exact(&mut data)?;
        match head[0] & 0x0f {
            0x0..=0x2 => message.extend(data),
            0x8 => return Err(io::Error::other("closed")),
            _ => continue, // ping and pong
        }
        if head[0] & 0x80 != 0 {
            return Ok(message);
        }
    }
}

fn base64_decode(text: &str) -> Vec<u8> {
    let (mut out, mut bits, mut count) = (Vec::new(), 0u32, 0);
    for c in text.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    out
}

/// The body of the reply as the page receives it.
struct Body<'a> {
    tab: &'a mut Tab,
    request: String,
    ready: VecDeque<u8>,
    ended: bool,
}

impl Read for Body<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.ready.is_empty() && !self.ended {
            let Some(event) = self.tab.event(Duration::from_secs(120)) else {
                return Err(io::Error::other("the reply stalled"));
            };
            let params = &event["params"];
            if params["requestId"] != self.request.as_str() {
                continue;
            }
            match event["method"].as_str() {
                Some("Network.dataReceived") => {
                    self.ready
                        .extend(base64_decode(params["data"].as_str().unwrap_or_default()));
                }
                Some("Network.loadingFinished" | "Network.loadingFailed") => self.ended = true,
                _ => {}
            }
        }
        self.ready.read(buffer)
    }
}

/// Types the message into the chat's page and reads what comes back.
pub fn send(
    profile: &Path,
    chat: &str,
    prompt: &str,
    on: &mut dyn FnMut(Event) -> bool,
) -> Result<(), Error> {
    need_desktop()?;
    // ponytail: one profile means one window at a time
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let tab = Tab::open(profile, &[], cfg!(windows))?;
    send_in(tab, endpoints::SITE, chat, prompt, on)
}

fn send_in(
    mut tab: Tab,
    site: &str,
    chat: &str,
    prompt: &str,
    on: &mut dyn FnMut(Event) -> bool,
) -> Result<(), Error> {
    // the id goes into a URL
    if !chat.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(failed("unusable chat id"));
    }
    tab.call("Network.enable", json!({}))?;
    let url = format!("{site}{}{chat}", endpoints::CHAT_PAGE);
    tab.call("Page.navigate", json!({ "url": url }))?;
    let element = format!("document.querySelector('{}')", endpoints::MESSAGE_BOX);
    // a human check may come first, so allow the user time
    // only ever type into this chat: a sign-in can land on another page
    let ready = format!("!!{element} && location.pathname.endsWith('/{chat}')");
    tab.wait_for(&ready, CHECK_WAIT)
        .map_err(|_| failed("the chat page did not open; sign in with `ds login` first"))?;
    tab.evaluate(&format!("{element}.focus()"))?;
    tab.call("Input.insertText", json!({ "text": prompt }))?;
    let enter = json!({ "type": "keyDown", "key": "Enter", "code": "Enter", "text": "\r",
        "windowsVirtualKeyCode": 13 });
    tab.call("Input.dispatchKeyEvent", enter)?;
    tab.call(
        "Input.dispatchKeyEvent",
        json!({ "type": "keyUp", "key": "Enter", "code": "Enter" }),
    )?;

    // find the page's own completion request; ds never resends it
    let deadline = Instant::now() + CHECK_WAIT;
    let (mut request, mut checked) = (String::new(), false);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let Some(event) = tab.event(left) else {
            return Err(match checked {
                true => Error::HumanCheck { endpoint: EP },
                false => failed("the page did not send the message"),
            });
        };
        let params = &event["params"];
        let id = params["requestId"].as_str().unwrap_or_default();
        match event["method"].as_str() {
            Some("Network.requestWillBeSent") => {
                let request_of = &params["request"];
                let url = request_of["url"].as_str().unwrap_or_default();
                if url.ends_with(endpoints::COMPLETION) && request_of["method"] == "POST" {
                    request = id.into();
                }
            }
            Some("Network.responseReceived") if id == request && !request.is_empty() => {
                let response = &params["response"];
                if response["mimeType"] == "text/event-stream" {
                    break;
                }
                let headers = response["headers"].as_object();
                let waf = headers.is_some_and(|h| {
                    h.keys()
                        .any(|k| k.eq_ignore_ascii_case(endpoints::HUMAN_CHECK_HEADER))
                });
                if !waf {
                    let status = response["status"].as_i64().unwrap_or_default();
                    return Err(Error::Api {
                        endpoint: EP,
                        code: status,
                        message: "the page's request was not answered with a reply".into(),
                    });
                }
                checked = true; // wait for the user, then for the page to send
            }
            _ => {}
        }
    }
    let started = tab.call(
        "Network.streamResourceContent",
        json!({ "requestId": request }),
    )?;
    let body = Body {
        ready: base64_decode(started["bufferedData"].as_str().unwrap_or_default()).into(),
        tab: &mut tab,
        request,
        ended: false,
    };
    stream::read(BufReader::new(body), on)
}

/// The raw `userToken` entry of the signed-in profile, if any.
fn read_token(tab: &mut Tab, site: &str) -> Result<Option<String>, Error> {
    tab.call("Page.navigate", json!({ "url": site }))?;
    tab.wait_for("document.readyState === 'complete'", CHECK_WAIT)?;
    let value = tab.evaluate(&format!("localStorage.getItem('{}')", endpoints::TOKEN_KEY))?;
    Ok(value.as_str().map(String::from))
}

/// Gmail and other sign-ins: ordinary Chrome with nothing attached, then a
/// short second look to read the token. Returns the raw local storage entry.
pub fn login(profile: &Path) -> Result<String, Error> {
    need_desktop()?;
    eprintln!("Sign in to DeepSeek in the window that opens, then close the window.");
    let status = chrome(profile)?
        .arg(endpoints::SITE)
        .stdout(Stdio::null())
        .status();
    status.map_err(io_failed)?;
    let mut tab = Tab::open(profile, &[], cfg!(windows))?;
    read_token(&mut tab, endpoints::SITE)?.ok_or_else(|| failed("no login found: did you sign in?"))
}

/// Loads DeepSeek cookies (`cookies.txt` or a JSON export) into the profile.
pub fn login_with_cookies(profile: &Path, file: &Path) -> Result<String, Error> {
    need_desktop()?;
    let text = std::fs::read_to_string(file).map_err(io_failed)?;
    let cookies = parse_cookies(&text);
    if cookies.is_empty() {
        return Err(failed("no DeepSeek cookies in that file"));
    }
    let mut tab = Tab::open(profile, &[], cfg!(windows))?;
    tab.call("Network.setCookies", json!({ "cookies": cookies }))?;
    read_token(&mut tab, endpoints::SITE)?
        .ok_or_else(|| failed("the cookies did not sign in; use `ds login --token`"))
}

/// Netscape `cookies.txt`, or an array of `{name, value, domain, path}`.
fn parse_cookies(text: &str) -> Vec<Value> {
    let all: Vec<[String; 4]> = match serde_json::from_str::<Vec<Value>>(text) {
        Ok(list) => list
            .iter()
            .filter_map(|c| {
                let get = |k: &str| c[k].as_str().map(String::from);
                Some([
                    get("name")?,
                    get("value")?,
                    get("domain")?,
                    get("path").unwrap_or("/".into()),
                ])
            })
            .collect(),
        Err(_) => text
            .lines()
            .map(|l| l.strip_prefix("#HttpOnly_").unwrap_or(l))
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                let [domain, _, path, _, _, name, value] = f[..] else {
                    return None;
                };
                Some([name.into(), value.into(), domain.into(), path.into()])
            })
            .collect(),
    };
    all.into_iter()
        .filter(|[_, _, domain, _]| {
            let domain = domain.trim_start_matches('.');
            domain == endpoints::COOKIE_DOMAIN
                || domain.ends_with(&format!(".{}", endpoints::COOKIE_DOMAIN))
        })
        .map(|[name, value, domain, path]| {
            json!({ "name": name, "value": value, "domain": domain, "path": path, "secure": true })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_and_base64() {
        let mut wire = vec![0x01, 2, b'a', b'b', 0x89, 0, 0x80, 1, b'c'];
        assert_eq!(read_frames(&mut wire.as_slice()).unwrap(), b"abc");
        wire = vec![0x81, 126, 0x01, 0x00];
        wire.extend([b'x'; 256]);
        assert_eq!(read_frames(&mut wire.as_slice()).unwrap().len(), 256);
        assert_eq!(frame(b"hi"), [0x81, 0x82, 0, 0, 0, 0, b'h', b'i']);
        assert_eq!(frame(&[0; 200])[1..4], [0x80 | 126, 0, 200]);
        assert_eq!(base64_decode("Zm9vYmE="), b"fooba");
    }

    #[test]
    fn only_deepseek_cookies_are_loaded() {
        let txt = "# comment\n.deepseek.com\tTRUE\t/\tTRUE\t0\ta\t1\n#HttpOnly_chat.deepseek.com\tFALSE\t/\tTRUE\t0\tb\t2\n.evildeepseek.com\tTRUE\t/\tTRUE\t0\tc\t3\n";
        assert_eq!(parse_cookies(txt).len(), 2);
        let json = r#"[{"name":"a","value":"1","domain":".deepseek.com"},{"name":"b","value":"2","domain":"example.com"}]"#;
        assert_eq!(parse_cookies(json).len(), 1);
    }

    const PAGE: &str = r#"<textarea></textarea><script>
document.querySelector('textarea').addEventListener('keydown', e => {
  if (e.key === 'Enter') fetch('/chat/completion', { method: 'POST', body: e.target.value });
});</script>"#;

    /// A page like DeepSeek's, served locally. The reply quotes what was typed.
    fn fake_site() -> String {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let site = format!("http://{}", server.local_addr().unwrap());
        std::thread::spawn(move || {
            for socket in server.incoming() {
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(socket.unwrap());
                    let (mut first, mut line, mut length) = (String::new(), String::new(), 0);
                    reader.read_line(&mut first).ok()?;
                    while line != "\r\n" {
                        line.clear();
                        if reader.read_line(&mut line).ok()? == 0 {
                            return None;
                        }
                        if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            length = n.trim().parse().ok()?;
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).ok()?;
                    let typed = String::from_utf8(body).ok()?;
                    let (kind, content) = if first.starts_with("POST") {
                        let sse = include_str!("../../tests/fixtures/completion.sse");
                        ("text/event-stream", sse.replace("there.", &typed))
                    } else {
                        ("text/html", PAGE.to_string())
                    };
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{content}",
                        content.len()
                    );
                    reader.get_mut().write_all(reply.as_bytes()).ok()
                });
            }
        });
        site
    }

    /// Needs Chrome, so run by hand: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn sends_through_a_real_chrome() {
        for port in [false, true] {
            let profile =
                std::env::temp_dir().join(format!("ds-chrome-{}-{port}", std::process::id()));
            let extra = ["--headless=new", "--no-sandbox"];
            let tab = Tab::open(&profile, &extra, port).unwrap();
            let mut text = String::new();
            send_in(tab, &fake_site(), "abc-1", "typed words", &mut |e| {
                if let Event::Text(t) = e {
                    text += &t;
                }
                true
            })
            .unwrap();
            assert_eq!(text, "Hello typed words", "port: {port}");
            let _ = std::fs::remove_dir_all(profile);
        }
    }
}
