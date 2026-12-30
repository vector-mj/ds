//! `Client` against a local fake server. Nothing here contacts DeepSeek.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread;

use super::*;

/// Serves the replies in order; returns the client and what it sent.
fn fake(replies: Vec<(&str, &str, String)>) -> (Client, thread::JoinHandle<Vec<String>>) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::new("test-token".into(), None);
    client.base = format!("http://{}", server.local_addr().unwrap());
    let replies: Vec<_> = replies
        .into_iter()
        .map(|(status, headers, body)| {
            format!("HTTP/1.1 {status}\r\n{headers}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len())
        })
        .collect();
    let seen = thread::spawn(move || {
        replies
            .into_iter()
            .map(|reply| {
                let (socket, _) = server.accept().unwrap();
                let mut reader = BufReader::new(socket);
                let (mut request, mut length) = (String::new(), 0);
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let line = line.to_ascii_lowercase();
                    if let Some(n) = line.strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                    if line == "\r\n" {
                        break;
                    }
                    request += &line;
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                request += &String::from_utf8(body).unwrap();
                reader.get_mut().write_all(reply.as_bytes()).unwrap();
                request
            })
            .collect()
    });
    (client, seen)
}

const JSON: &str = "content-type: application/json";

#[test]
fn sends_a_message_with_proof_of_work() {
    let challenge = include_str!("../../tests/fixtures/pow_challenge.json")
        .replace(
            &"0".repeat(64),
            "2f6af0415539575f9aec868d4aff1dd8200e0789b76b62ffd2e9e1646b57222c",
        )
        .replace("\"00000000000000000000\"", "\"c90bb24b7907f41f30c1\"")
        .replace("1800000000000", "1798533631963");
    let sse = include_str!("../../tests/fixtures/completion.sse");
    let (client, seen) = fake(vec![
        ("200 OK", JSON, challenge),
        (
            "200 OK",
            "content-type: text/event-stream; charset=utf-8",
            sse.into(),
        ),
    ]);
    let mut text = String::new();
    let message = Message {
        chat: "c1",
        parent: None,
        prompt: "hi",
        think: true,
        search: false,
        files: &[],
    };
    client
        .send_message(message, &mut |e| {
            if let Event::Text(t) = e {
                text += &t;
            }
            true
        })
        .unwrap();
    assert_eq!(text, "Hello there.");
    let seen = seen.join().unwrap();
    assert!(seen[0].starts_with("post /chat/create_pow_challenge "));
    assert!(seen[1].starts_with("post /chat/completion "));
    assert!(seen[1].contains("user-agent: mozilla/"));
    assert!(seen[1].contains("authorization: bearer test-token"));
    assert!(seen[1].contains("x-ds-pow-response: "));
    assert!(seen[1].contains(r#""parent_message_id":null"#));
}

#[test]
fn refusals_and_bad_replies_have_names() {
    let endpoint = endpoints::LIST_SESSIONS;
    let cases = [
        (
            "405 Not Allowed",
            "x-amzn-waf-action: captcha",
            "",
            Error::HumanCheck { endpoint },
        ),
        ("403 Forbidden", JSON, "", Error::Refused { endpoint }),
        (
            "429 Too Many",
            "retry-after: 7",
            "",
            Error::SlowDown {
                endpoint,
                wait: Some(7),
            },
        ),
        (
            "200 OK",
            JSON,
            r#"{"code":40003,"msg":"bad","data":null}"#,
            Error::Login { endpoint },
        ),
        (
            "200 OK",
            JSON,
            r#"{"code":0,"msg":"","data":{"biz_code":0,"biz_msg":"","biz_data":{"chat_sessions":[]}}}"#,
            Error::ApiChanged {
                endpoint,
                field: "has_more".into(),
            },
        ),
    ];
    for (status, headers, body, expected) in cases {
        let (client, seen) = fake(vec![(status, headers, body.into())]);
        assert_eq!(client.list_sessions().unwrap_err(), expected);
        seen.join().unwrap();
    }
}

#[test]
fn base64_matches_the_standard() {
    assert_eq!(base64(b""), "");
    assert_eq!(base64(b"f"), "Zg==");
    assert_eq!(base64(b"fo"), "Zm8=");
    assert_eq!(base64(b"foobar"), "Zm9vYmFy");
}
