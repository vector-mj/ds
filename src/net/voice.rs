//! Reading a reply aloud. The calls are in the recording; the messages on the
//! socket and `format=pcm` come from the website's public script, since a
//! recording does not keep them.

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Deserialize;
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message as Frame, client_tls};

use super::*;

/// One of the voices DeepSeek offers.
pub struct Voice {
    pub id: String,
    pub name: String,
    pub about: String,
    pub current: bool,
}

#[derive(Deserialize)]
struct Offered {
    voice_id: String,
    #[serde(default)]
    name_i18n: Words,
    #[serde(default)]
    description_i18n: Words,
    #[serde(default)]
    gender: String,
}

#[derive(Deserialize, Default)]
struct Words {
    #[serde(default)]
    en: String,
}

#[derive(Deserialize)]
struct Voices {
    voices: Vec<Offered>,
    #[serde(default)]
    current_voice_id: String,
}

#[derive(Deserialize)]
struct Ticket {
    ticket: String,
}

impl Client {
    pub fn voices(&self) -> Result<Vec<Voice>, Error> {
        let ep = endpoints::VOICES;
        let got: Voices = self.request(ep, Payload::Get, &[], |r| unwrap(ep, r))?;
        let current = got.current_voice_id;
        Ok(got
            .voices
            .into_iter()
            .map(|v| Voice {
                current: v.voice_id == current,
                name: v.name_i18n.en,
                about: format!("{}, {}", v.description_i18n.en, v.gender),
                id: v.voice_id,
            })
            .collect())
    }

    pub fn set_voice(&self, id: &str) -> Result<(), Error> {
        self.done(endpoints::VOICE, &json!({ "voice_id": id }))
    }

    /// Streams one message read aloud: 16-bit mono samples at `VOICE_RATE`.
    /// Setting `stop` ends it early.
    pub fn speak(
        &self,
        chat: &str,
        message: i64,
        stop: &AtomicBool,
        audio: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> Result<(), Error> {
        let ep = endpoints::TICKET;
        let body = json!({ "scope": "tts" });
        let got: Ticket = self.request(ep, Payload::Json(&body), &[], |r| unwrap(ep, r))?;
        let plain = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !plain(chat) || !plain(&got.ticket) {
            return Err(Error::ApiChanged {
                endpoint: ep,
                field: "id".into(),
            });
        }
        let url = format!(
            "{}{}?chat_session_id={chat}&message_id={message}&ticket={}&mode=manual&format=pcm",
            self.base.replacen("http", "ws", 1),
            endpoints::TTS,
            got.ticket,
        );
        listen(&url, stop, audio)
    }
}

/// The socket itself. The url carries the ticket, so it is never printed.
fn listen(
    url: &str,
    stop: &AtomicBool,
    audio: &mut dyn FnMut(&[u8]) -> io::Result<()>,
) -> Result<(), Error> {
    let ep = endpoints::TTS;
    let failed = |message: String| Error::Network {
        endpoint: ep,
        message,
    };
    let mut request = url
        .into_client_request()
        .map_err(|_| failed("bad voice address".into()))?;
    request
        .headers_mut()
        .insert("user-agent", USER_AGENT.parse().expect("plain text"));
    let secure = url.starts_with("wss:");
    let host = request.uri().host().unwrap_or_default().to_string();
    let port = request.uri().port_u16().unwrap_or(443);
    let tcp = connect(&host, port, secure).map_err(|e| failed(e.to_string()))?;
    let timeout = |t: Duration| tcp.set_read_timeout(Some(t));
    timeout(Duration::from_secs(30)).map_err(|e| failed(e.to_string()))?;
    let socket = tcp.try_clone().map_err(|e| failed(e.to_string()))?;
    let (mut ws, _) = client_tls(request, socket).map_err(|e| {
        failed(match e {
            tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r)) => {
                format!("the voice server refused: HTTP {}", r.status())
            }
            other => format!("could not open the voice stream: {other}"),
        })
    })?;
    // short, so that `stop` and the acknowledgements are not held up
    timeout(Duration::from_millis(200)).map_err(|e| failed(e.to_string()))?;

    let mut count = 0u64;
    let (mut heard, mut acked) = (Instant::now(), Instant::now());
    let say = |ws: &mut tungstenite::WebSocket<_>, value: Value| {
        // a send that fails shows up as the next read failing
        let _ = ws.send(Frame::text(value.to_string()));
    };
    loop {
        if stop.load(Ordering::Relaxed) {
            say(
                &mut ws,
                json!({ "event": "abort", "reason": "user_interrupt" }),
            );
            return Ok(());
        }
        if acked.elapsed() >= Duration::from_secs(1) && count > 0 {
            say(
                &mut ws,
                json!({ "event": "ack", "received_seq": count, "played_seq": count }),
            );
            acked = Instant::now();
        }
        match ws.read() {
            Ok(Frame::Binary(data)) => {
                // four bytes of sequence number, then samples
                if let Some(samples) = data.get(4..) {
                    audio(samples).map_err(|e| failed(format!("the player stopped: {e}")))?;
                    count += 1;
                }
                heard = Instant::now();
            }
            Ok(Frame::Text(text)) => {
                let event: Value = serde_json::from_str(&text).unwrap_or_default();
                match event["event"].as_str() {
                    Some("ready") if !matches!(event["format"].as_str(), None | Some("pcm")) => {
                        return Err(Error::ApiChanged {
                            endpoint: ep,
                            field: "format".into(),
                        });
                    }
                    Some("finish") => {
                        say(&mut ws, json!({ "event": "finish" }));
                        return match event["code"].as_i64() {
                            Some(0) => Ok(()),
                            code => Err(Error::Api {
                                endpoint: ep,
                                code: code.unwrap_or(-1),
                                message: "could not read it aloud".into(),
                            }),
                        };
                    }
                    _ => {}
                }
                heard = Instant::now();
            }
            Ok(Frame::Close(_)) => return Err(failed("the voice stream ended early".into())),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if heard.elapsed() > Duration::from_secs(30) {
                    return Err(failed("no sound for 30 seconds".into()));
                }
            }
            Err(e) => return Err(failed(e.to_string())),
        }
    }
}

/// A TCP connection, through the proxy the other calls would use.
fn connect(host: &str, port: u16, secure: bool) -> io::Result<TcpStream> {
    let proxy = secure.then(|| {
        ["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy"]
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
    });
    let Some(proxy) = proxy.flatten() else {
        return dial(&format!("{host}:{port}"));
    };
    // never go around a proxy that was asked for
    let address = proxy.strip_prefix("http://").unwrap_or(&proxy);
    let address = address.trim_end_matches('/');
    if address.contains("://") || address.contains('@') {
        return Err(io::Error::other(
            "voice works only through an http:// proxy without a password",
        ));
    }
    let mut stream = dial(address)?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    write!(
        stream,
        "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n"
    )?;
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") && head.len() < 8192 {
        stream.read_exact(&mut byte)?;
        head.push(byte[0]);
    }
    if head.split(|b| *b == b' ').nth(1) != Some(&b"200"[..]) {
        return Err(io::Error::other("the proxy refused the voice connection"));
    }
    Ok(stream)
}

fn dial(address: &str) -> io::Result<TcpStream> {
    let mut last = io::Error::other("no address");
    for found in address.to_socket_addrs()? {
        match TcpStream::connect_timeout(&found, Duration::from_secs(15)) {
            Ok(stream) => return Ok(stream),
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn plays_the_audio_until_finish() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let thread = std::thread::spawn(move || {
            let mut ws = tungstenite::accept(server.accept().unwrap().0).unwrap();
            for frame in [
                Frame::text(r#"{"event":"ready","audio_id":"a","format":"pcm"}"#),
                Frame::binary(vec![0, 0, 0, 1, 5, 6]),
                Frame::binary(vec![0, 0, 0, 2, 7, 8]),
                Frame::text(r#"{"event":"finish","code":0}"#),
            ] {
                ws.send(frame).unwrap();
            }
            ws.read().unwrap().into_text().unwrap().to_string()
        });
        let mut got = Vec::new();
        let url = format!("ws://127.0.0.1:{port}/tts/");
        listen(&url, &AtomicBool::new(false), &mut |b| {
            got.extend_from_slice(b);
            Ok(())
        })
        .unwrap();
        assert_eq!(got, [5, 6, 7, 8]);
        assert_eq!(thread.join().unwrap(), r#"{"event":"finish"}"#);
    }

    /// TLS must be set up, not panic, before anything is sent.
    #[test]
    fn a_dead_secure_server_is_an_error() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let thread = std::thread::spawn(move || drop(server.accept()));
        let url = format!("wss://127.0.0.1:{port}/");
        let tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
        assert!(client_tls(url.into_client_request().unwrap(), tcp).is_err());
        thread.join().unwrap();
    }
}
