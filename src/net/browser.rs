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

/// The browsers `--browser` accepts: name, programs on `PATH`, Windows path.
const BROWSERS: [(&str, &[&str], &str); 7] = [
    (
        "chrome",
        &["google-chrome", "google-chrome-stable"],
        r"Google\Chrome\Application\chrome.exe",
    ),
    (
        "chromium",
        &["chromium", "chromium-browser"],
        r"Chromium\Application\chrome.exe",
    ),
    (
        "edge",
        &["microsoft-edge", "microsoft-edge-stable"],
        r"Microsoft\Edge\Application\msedge.exe",
    ),
    (
        "brave",
        &["brave-browser", "brave"],
        r"BraveSoftware\Brave-Browser\Application\brave.exe",
    ),
    (
        "vivaldi",
        &["vivaldi", "vivaldi-stable"],
        r"Vivaldi\Application\vivaldi.exe",
    ),
    ("opera", &["opera"], r"Programs\Opera\opera.exe"),
    (
        "firefox",
        &["firefox", "firefox-esr"],
        r"Mozilla Firefox\firefox.exe",
    ),
];

pub fn known(name: &str) -> bool {
    BROWSERS.iter().any(|b| b.0 == name)
}

/// A browser and the `ds` profile it uses.
#[derive(Debug, Clone)]
pub struct Browser {
    pub name: String,
    pub profile: PathBuf,
    /// Extra arguments; only tests set them (headless).
    pub extra: Vec<String>,
}

impl Browser {
    pub fn new(name: &str, profile: PathBuf) -> Self {
        Browser {
            name: name.into(),
            profile,
            extra: Vec::new(),
        }
    }

    fn firefox(&self) -> bool {
        self.name == "firefox"
    }

    fn program(&self) -> Result<PathBuf, Error> {
        let (_, names, windows) = BROWSERS
            .iter()
            .find(|b| b.0 == self.name)
            .ok_or_else(|| failed(format!("unknown browser {}", self.name)))?;
        let candidates: Vec<PathBuf> = if cfg!(windows) {
            ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"]
                .iter()
                .filter_map(std::env::var_os)
                .map(|base| PathBuf::from(base).join(windows))
                .collect()
        } else {
            let path = std::env::var_os("PATH").unwrap_or_default();
            names
                .iter()
                .flat_map(|name| std::env::split_paths(&path).map(move |dir| dir.join(name)))
                .collect()
        };
        // on a Mac, browsers are apps and not on PATH
        let apps = cfg!(target_os = "macos")
            .then(|| MAC_APPS.iter().filter(|a| a.0 == self.name))
            .into_iter()
            .flatten()
            .map(|a| PathBuf::from("/Applications").join(a.1));
        candidates
            .into_iter()
            .chain(apps)
            .find(|p| p.is_file())
            .ok_or_else(|| failed(format!("{} is not installed", self.name)))
    }

    /// The program on its profile, with nothing that controls it.
    fn command(&self) -> Result<Command, Error> {
        std::fs::create_dir_all(&self.profile).map_err(io_failed)?;
        let mut command = Command::new(self.program()?);
        if self.firefox() {
            command
                .args(["--no-remote", "--new-instance", "--profile"])
                .arg(&self.profile);
        } else {
            command
                .arg(format!("--user-data-dir={}", self.profile.display()))
                .args(["--no-first-run", "--no-default-browser-check"]);
        }
        command.args(&self.extra).stderr(Stdio::null());
        Ok(command)
    }
}

const MAC_APPS: [(&str, &str); 7] = [
    ("chrome", "Google Chrome.app/Contents/MacOS/Google Chrome"),
    ("chromium", "Chromium.app/Contents/MacOS/Chromium"),
    ("edge", "Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
    ("brave", "Brave Browser.app/Contents/MacOS/Brave Browser"),
    ("vivaldi", "Vivaldi.app/Contents/MacOS/Vivaldi"),
    ("opera", "Opera.app/Contents/MacOS/Opera"),
    ("firefox", "Firefox.app/Contents/MacOS/firefox"),
];

fn need_desktop() -> Result<(), Error> {
    let set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    if cfg!(any(windows, target_os = "macos")) || set("DISPLAY") || set("WAYLAND_DISPLAY") {
        return Ok(());
    }
    Err(failed(
        "no display: the browser needs a desktop. `ds login --token` works without one",
    ))
}

/// The control connection. Chrome-family browsers speak DevTools, over
/// NUL-ended messages on a pipe or a websocket; Firefox speaks WebDriver BiDi.
struct Tab {
    child: Child,
    send: Box<dyn Write + Send>,
    websocket: bool,
    messages: Receiver<Value>,
    events: VecDeque<Value>,
    last: u64,
    /// DevTools: the attached tab. BiDi: its browsing context.
    session: Option<String>,
    bidi: bool,
    /// BiDi: keeps reply bodies so they can be asked for.
    collector: String,
}

impl Tab {
    fn open(browser: &Browser, port: bool) -> Result<Self, Error> {
        if browser.firefox() {
            return Self::firefox(browser);
        }
        let mut tab = if port {
            Self::by_port(browser)?
        } else {
            Self::by_pipe(browser)?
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
            bidi: false,
            collector: String::new(),
        }
    }

    /// Firefox picks a localhost port and announces it on stderr.
    fn firefox(browser: &Browser) -> Result<Self, Error> {
        let mut child = browser
            .command()?
            .arg("--remote-debugging-port=0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(io_failed)?;
        let stderr = BufReader::new(child.stderr.take().expect("piped"));
        let (found, port) = mpsc::channel();
        // keeps draining, so Firefox never blocks on a full pipe
        std::thread::spawn(move || {
            for line in stderr.split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line);
                if let Some(address) = line
                    .trim()
                    .strip_prefix("WebDriver BiDi listening on ws://")
                    && let Some((_, port)) = address.rsplit_once(':')
                {
                    let _ = found.send(port.to_string());
                }
            }
        });
        let port = port.recv_timeout(Duration::from_secs(60));
        let tab = port
            .map_err(|_| failed("Firefox did not open its port; is another ds window still open?"))
            .and_then(|port| Self::websocket(child, &port, "/session"));
        let mut tab = tab?;
        tab.bidi = true;
        tab.call("session.new", json!({ "capabilities": {} }))?;
        let tree = tab.call("browsingContext.getTree", json!({}))?;
        tab.session = tree["contexts"][0]["context"].as_str().map(String::from);
        Ok(tab)
    }

    /// Chrome reads commands on fd 3 and answers on fd 4; the shell puts our
    /// pipes there.
    fn by_pipe(browser: &Browser) -> Result<Self, Error> {
        let chrome = browser.command()?;
        let mut shell = Command::new("sh");
        shell
            .args(["-c", r#"exec "$0" "$@" 3<&0 4>&1 </dev/null >/dev/null"#])
            .arg(chrome.get_program())
            .args(chrome.get_args())
            .arg("--remote-debugging-pipe")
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
    fn by_port(browser: &Browser) -> Result<Self, Error> {
        let file = browser.profile.join("DevToolsActivePort");
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io_failed(e)),
            _ => {}
        }
        let child = browser
            .command()?
            .arg("--remote-debugging-port=0")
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
                return Err(failed("the browser did not open its port"));
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        Self::websocket(child, &port, &path)
    }

    fn websocket(mut child: Child, port: &str, path: &str) -> Result<Self, Error> {
        match Self::handshake(port, path) {
            Ok((socket, mut receive)) => {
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
            Err(e) => {
                let _ = child.kill();
                Err(e)
            }
        }
    }

    fn handshake(port: &str, path: &str) -> Result<(TcpStream, BufReader<TcpStream>), Error> {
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
            return Err(failed("the browser refused the connection"));
        }
        while line != "\r\n" {
            line.clear();
            if receive.read_line(&mut line).map_err(io_failed)? == 0 {
                return Err(failed("the browser closed the connection"));
            }
        }
        Ok((socket, receive))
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
        if let (false, Some(session)) = (self.bidi, &self.session) {
            message["sessionId"] = session.as_str().into();
        }
        self.write(&message)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let wait = deadline.saturating_duration_since(Instant::now());
            let mut got = self
                .messages
                .recv_timeout(wait)
                .map_err(|_| failed("the browser stopped answering"))?;
            if got["id"] == id {
                return match got.get("error") {
                    Some(e) => {
                        let why = got.get("message").unwrap_or(&e["message"]);
                        Err(failed(format!("{method}: {why}")))
                    }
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
        self.run(expression, false)
    }

    fn evaluate_async(&mut self, expression: &str) -> Result<Value, Error> {
        self.run(expression, true)
    }

    fn run(&mut self, expression: &str, wait: bool) -> Result<Value, Error> {
        if self.bidi {
            let params = json!({ "expression": expression, "awaitPromise": wait,
                "target": { "context": self.session } });
            let mut result = self.call("script.evaluate", params)?;
            return Ok(result["result"]["value"].take());
        }
        let params =
            json!({ "expression": expression, "returnByValue": true, "awaitPromise": wait });
        let mut result = self.call("Runtime.evaluate", params)?;
        Ok(result["result"]["value"].take())
    }

    fn navigate(&mut self, url: &str) -> Result<(), Error> {
        if self.bidi {
            let params = json!({ "context": self.session, "url": url, "wait": "complete" });
            self.call("browsingContext.navigate", params)?;
        } else {
            self.call("Page.navigate", json!({ "url": url }))?;
        }
        Ok(())
    }

    /// Fills the focused message box and presses Enter.
    fn type_and_send(&mut self, element: &str, text: &str) -> Result<(), Error> {
        self.evaluate(&format!("{element}.focus()"))?;
        if self.bidi {
            // typed key by key, a newline would send half the message
            let quoted = serde_json::to_string(text).expect("a string");
            self.evaluate(&format!(
                "document.execCommand('insertText', false, {quoted})"
            ))?;
            let enter = json!([{ "type": "keyDown", "value": "\u{e007}" },
                { "type": "keyUp", "value": "\u{e007}" }]);
            let keys = json!({ "context": self.session,
                "actions": [{ "type": "key", "id": "keyboard", "actions": enter }] });
            self.call("input.performActions", keys)?;
            return Ok(());
        }
        self.call("Input.insertText", json!({ "text": text }))?;
        let enter = json!({ "type": "keyDown", "key": "Enter", "code": "Enter", "text": "\r",
            "windowsVirtualKeyCode": 13 });
        self.call("Input.dispatchKeyEvent", enter)?;
        let up = json!({ "type": "keyUp", "key": "Enter", "code": "Enter" });
        self.call("Input.dispatchKeyEvent", up)?;
        Ok(())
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
        let close = if self.bidi {
            "browser.close"
        } else {
            "Browser.close"
        };
        let _ = self.write(&json!({ "id": 0, "method": close, "params": {} }));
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
    // Firefox hangs up on an all-zero mask
    // ponytail: a fixed one; masking guards proxies, and this is localhost
    let mask = [0x37, 0xfa, 0x21, 0x3d];
    out.extend(mask);
    out.extend(
        data.iter()
            .zip(mask.iter().cycle())
            .map(|(byte, key)| byte ^ key),
    );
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

/// A profile can be open only once.
// ponytail: one window at a time, whichever the browser
fn one_window() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the page got back.
pub struct Fetched {
    pub status: u16,
    pub mime: String,
    pub waf: bool,
    pub retry_after: Option<String>,
    pub body: String,
}

/// Makes a call from inside the site's page, so it carries the browser's own
/// identity, cookies and login. The token never leaves the page.
pub fn fetch(
    browser: &Browser,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> Result<Fetched, Error> {
    if browser.extra.is_empty() {
        need_desktop()?;
    }
    let _one = one_window();
    let mut tab = Tab::open(browser, cfg!(windows))?;
    let after_scheme = url.find("://").map_or(0, |i| i + 3);
    let origin = url[after_scheme..]
        .find('/')
        .map_or(url, |i| &url[..after_scheme + i]);
    tab.navigate(origin)?;
    tab.wait_for("document.readyState === 'complete'", CHECK_WAIT)?;
    let request = json!({ "url": url, "body": body, "tokenKey": endpoints::TOKEN_KEY,
        "check": endpoints::HUMAN_CHECK_HEADER,
        "headers": headers.iter().map(|(k, v)| (k.to_string(), Value::from(*v))).collect::<serde_json::Map<_, _>>() });
    // `request` is data: serde writes it as a JavaScript literal
    let script = format!(
        "(async (r) => {{ const saved = localStorage.getItem(r.tokenKey); \
         const token = saved && JSON.parse(saved).value; if (!token) return 'login'; \
         const reply = await fetch(r.url, {{ method: r.body === null ? 'GET' : 'POST', body: r.body, \
         headers: {{ ...r.headers, authorization: 'Bearer ' + token }}, redirect: 'error' }}); \
         return JSON.stringify({{ status: reply.status, mime: reply.headers.get('content-type') || '', \
         waf: reply.headers.has(r.check), retry: reply.headers.get('retry-after'), \
         body: await reply.text() }}); }})({request})"
    );
    let answer = tab.evaluate_async(&script)?;
    let answer = answer
        .as_str()
        .ok_or_else(|| failed("the page's request failed"))?;
    if answer == "login" {
        return Err(Error::Login { endpoint: EP });
    }
    let got: Value =
        serde_json::from_str(answer).map_err(|_| failed("unreadable answer from the page"))?;
    Ok(Fetched {
        status: got["status"].as_u64().unwrap_or_default() as u16,
        mime: got["mime"]
            .as_str()
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .into(),
        waf: got["waf"] == true,
        retry_after: got["retry"].as_str().map(String::from),
        body: got["body"].as_str().unwrap_or_default().into(),
    })
}

/// Types the message into the chat's page and reads what comes back.
pub fn send(
    browser: &Browser,
    chat: &str,
    prompt: &str,
    on: &mut dyn FnMut(Event) -> bool,
) -> Result<(), Error> {
    need_desktop()?;
    let _one = one_window();
    let tab = Tab::open(browser, cfg!(windows))?;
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
    if tab.bidi {
        let events = json!({ "events": ["network.responseStarted", "network.responseCompleted"] });
        tab.call("session.subscribe", events)?;
        let keep = json!({ "dataTypes": ["response"], "maxEncodedDataSize": 16 << 20 });
        let collector = tab.call("network.addDataCollector", keep)?;
        tab.collector = collector["collector"].as_str().unwrap_or_default().into();
    } else {
        tab.call("Network.enable", json!({}))?;
    }
    tab.navigate(&format!("{site}{}{chat}", endpoints::CHAT_PAGE))?;
    let element = format!("document.querySelector('{}')", endpoints::MESSAGE_BOX);
    // a human check may come first, so allow the user time
    // only ever type into this chat: a sign-in can land on another page
    let ready = format!("!!{element} && location.pathname.endsWith('/{chat}')");
    tab.wait_for(&ready, CHECK_WAIT)
        .map_err(|_| failed("the chat page did not open; sign in with `ds login` first"))?;
    tab.type_and_send(&element, prompt)?;

    if tab.bidi {
        return read_bidi(&mut tab, on);
    }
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

/// Firefox hands over the reply's body only once it is complete.
// ponytail: so the text appears all at once; tee the page's fetch to stream it.
fn read_bidi(tab: &mut Tab, on: &mut dyn FnMut(Event) -> bool) -> Result<(), Error> {
    let deadline = Instant::now() + CHECK_WAIT;
    let mut checked = false;
    let request = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let Some(event) = tab.event(left) else {
            return Err(match checked {
                true => Error::HumanCheck { endpoint: EP },
                false => failed("the page did not send the message"),
            });
        };
        let (request, response) = (&event["params"]["request"], &event["params"]["response"]);
        let url = request["url"].as_str().unwrap_or_default();
        if !url.ends_with(endpoints::COMPLETION) || request["method"] != "POST" {
            continue;
        }
        if response["mimeType"] != "text/event-stream" {
            let headers = response["headers"].as_array();
            let waf = headers.is_some_and(|h| {
                h.iter().any(|h| {
                    h["name"]
                        .as_str()
                        .is_some_and(|n| n.eq_ignore_ascii_case(endpoints::HUMAN_CHECK_HEADER))
                })
            });
            if !waf {
                return Err(Error::Api {
                    endpoint: EP,
                    code: response["status"].as_i64().unwrap_or_default(),
                    message: "the page's request was not answered with a reply".into(),
                });
            }
            checked = true;
        } else if event["method"] == "network.responseCompleted" {
            break request["request"].clone();
        }
    };
    let ask = json!({ "dataType": "response", "collector": tab.collector, "request": request });
    let data = tab.call("network.getData", ask)?;
    let text = data["bytes"]["value"].as_str().unwrap_or_default();
    let body = match data["bytes"]["type"] == "base64" {
        true => base64_decode(text),
        false => text.as_bytes().to_vec(),
    };
    stream::read(body.as_slice(), on)
}

/// The raw `userToken` entry of the signed-in profile, if any.
fn read_token(tab: &mut Tab, site: &str) -> Result<Option<String>, Error> {
    tab.navigate(site)?;
    tab.wait_for("document.readyState === 'complete'", CHECK_WAIT)?;
    let value = tab.evaluate(&format!("localStorage.getItem('{}')", endpoints::TOKEN_KEY))?;
    Ok(value.as_str().map(String::from))
}

/// Gmail and other sign-ins: the ordinary browser with nothing attached, then
/// a short second look to read the token. Returns the raw local storage entry.
pub fn login(browser: &Browser) -> Result<String, Error> {
    need_desktop()?;
    eprintln!("Sign in to DeepSeek in the window that opens, then close the window.");
    let status = browser
        .command()?
        .arg(endpoints::SITE)
        .stdout(Stdio::null())
        .status();
    status.map_err(io_failed)?;
    let mut tab = Tab::open(browser, cfg!(windows))?;
    read_token(&mut tab, endpoints::SITE)?.ok_or_else(|| failed("no login found: did you sign in?"))
}

/// Loads DeepSeek cookies (`cookies.txt` or a JSON export) into the profile.
pub fn login_with_cookies(browser: &Browser, file: &Path) -> Result<String, Error> {
    need_desktop()?;
    let text = std::fs::read_to_string(file).map_err(io_failed)?;
    let cookies = parse_cookies(&text);
    if cookies.is_empty() {
        return Err(failed("no DeepSeek cookies in that file"));
    }
    let mut tab = Tab::open(browser, cfg!(windows))?;
    if tab.bidi {
        for mut cookie in cookies {
            cookie["value"] = json!({ "type": "string", "value": cookie["value"] });
            tab.call("storage.setCookie", json!({ "cookie": cookie }))?;
        }
    } else {
        tab.call("Network.setCookies", json!({ "cookies": cookies }))?;
    }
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
    use std::sync::{Arc, Mutex};

    #[test]
    fn frames_and_base64() {
        let mut wire = vec![0x01, 2, b'a', b'b', 0x89, 0, 0x80, 1, b'c'];
        assert_eq!(read_frames(&mut wire.as_slice()).unwrap(), b"abc");
        wire = vec![0x81, 126, 0x01, 0x00];
        wire.extend([b'x'; 256]);
        assert_eq!(read_frames(&mut wire.as_slice()).unwrap().len(), 256);
        assert_eq!(
            frame(b"hi"),
            [0x81, 0x82, 0x37, 0xfa, 0x21, 0x3d, b'h' ^ 0x37, b'i' ^ 0xfa]
        );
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
    /// Every request's `User-Agent` is recorded.
    fn fake_site() -> (String, Arc<Mutex<Vec<String>>>) {
        let agents = Arc::new(Mutex::new(Vec::new()));
        let seen = agents.clone();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let site = format!("http://{}", server.local_addr().unwrap());
        std::thread::spawn(move || {
            for socket in server.incoming() {
                let seen = seen.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(socket.unwrap());
                    let (mut first, mut line, mut length) = (String::new(), String::new(), 0);
                    reader.read_line(&mut first).ok()?;
                    while line != "\r\n" {
                        line.clear();
                        if reader.read_line(&mut line).ok()? == 0 {
                            return None;
                        }
                        if line.to_ascii_lowercase().starts_with("user-agent:") {
                            seen.lock().unwrap().push(line.trim().to_string());
                        }
                        if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            length = n.trim().parse().ok()?;
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).ok()?;
                    let typed = String::from_utf8(body).ok()?;
                    let (kind, content) = if first.contains("/chat_session/create") {
                        let made = include_str!("../../tests/fixtures/create_session.json");
                        ("application/json", made.to_string())
                    } else if first.starts_with("POST") {
                        let sse = include_str!("../../tests/fixtures/completion.sse");
                        (
                            "text/event-stream",
                            sse.replace("there.", &typed.replace('\n', "\\n")),
                        )
                    } else {
                        // the page "signs in" the profile
                        let login = "<script>localStorage.setItem('userToken', JSON.stringify({value:'page-token'}))</script>";
                        ("text/html", format!("{login}{PAGE}"))
                    };
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{content}",
                        content.len()
                    );
                    reader.get_mut().write_all(reply.as_bytes()).ok()
                });
            }
        });
        (site, agents)
    }

    /// Needs the browsers installed, so run by hand: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn sends_through_real_browsers() {
        let chrome: &[&str] = &["--headless=new", "--no-sandbox"];
        for (name, extra, port) in [
            ("chrome", chrome, false),
            ("chrome", chrome, true),
            ("firefox", &["--headless"], true),
        ] {
            let profile =
                std::env::temp_dir().join(format!("ds-{name}-{}-{port}", std::process::id()));
            let mut browser = Browser::new(name, profile.clone());
            browser.extra = extra.iter().map(|a| a.to_string()).collect();
            let (site, agents) = fake_site();

            // an ordinary call, made through `Client`
            let mut client =
                crate::net::Client::new("not-used".into(), None).via(Some(browser.clone()));
            client.base = format!("{site}/api/v0");
            assert_eq!(
                client.create_session().unwrap(),
                "00000000-0000-4000-8000-000000000001",
                "{name}"
            );

            // and a message, typed into the page
            let tab = Tab::open(&browser, port).unwrap();
            let mut text = String::new();
            send_in(tab, &site, "abc-1", "typed\nwords", &mut |e| {
                if let Event::Text(t) = e {
                    text += &t;
                }
                true
            })
            .unwrap();
            assert_eq!(text, "Hello typed\nwords", "{name}, port: {port}");

            let agents = agents.lock().unwrap();
            assert!(agents.len() >= 4, "{agents:?}");
            for agent in agents.iter() {
                assert!(
                    agent.contains("Mozilla/5.0") && !agent.contains("Mozilla/"),
                    "{name}: {agent}"
                );
            }
            let _ = std::fs::remove_dir_all(profile);
        }
    }
}
