//! Parser for the streamed reply: `data:` lines holding a snapshot, then
//! patches `{p, o, v}`; a line with only `v` continues the previous path.

use std::collections::HashSet;
use std::io::BufRead;

use serde_json::Value;

use super::{Error, Event};

const EP: &str = super::endpoints::COMPLETION;

#[derive(Default)]
struct Parser {
    event: String,
    path: String,
    /// ids of the fragments already shown: the server resends the whole list
    seen: HashSet<u64>,
    thinking: bool,
    finished: bool,
}

fn changed(field: &str) -> Error {
    Error::ApiChanged {
        endpoint: EP,
        field: field.into(),
    }
}

impl Parser {
    fn text(&self, text: &str, on: &mut dyn FnMut(Event)) {
        on(if self.thinking {
            Event::Think(text.into())
        } else {
            Event::Text(text.into())
        });
    }

    fn fragments(&mut self, list: &Value, on: &mut dyn FnMut(Event)) -> Result<(), Error> {
        for f in list.as_array().ok_or_else(|| changed("fragments"))? {
            let id = f["id"].as_u64().ok_or_else(|| changed("fragments.id"))?;
            let kind = f["type"]
                .as_str()
                .ok_or_else(|| changed("fragments.type"))?;
            if self.seen.insert(id) {
                self.thinking = kind != "RESPONSE";
                // other fragment types (search results) may carry no text
                match f["content"].as_str() {
                    Some(c) => self.text(c, on),
                    None if kind == "RESPONSE" || kind == "THINK" => {
                        return Err(changed("fragments.content"));
                    }
                    None => {}
                }
            }
        }
        Ok(())
    }

    fn line(&mut self, line: &str, on: &mut dyn FnMut(Event)) -> Result<(), Error> {
        if let Some(name) = line.strip_prefix("event:") {
            self.event = name.trim().into();
            return Ok(());
        }
        let Some(data) = line.strip_prefix("data:") else {
            return Ok(()); // blank lines and `:` heartbeats
        };
        let data: Value = serde_json::from_str(data.trim_start()).map_err(|_| changed("data"))?;
        match std::mem::take(&mut self.event).as_str() {
            "" => {}
            "ready" => {
                let id = data["response_message_id"]
                    .as_i64()
                    .ok_or_else(|| changed("response_message_id"))?;
                on(Event::Ready { message_id: id });
                return Ok(());
            }
            "title" => {
                let title = data["content"]
                    .as_str()
                    .ok_or_else(|| changed("title.content"))?;
                on(Event::Title(title.into()));
                return Ok(());
            }
            _ => return Ok(()),
        }
        if let Some(p) = data["p"].as_str() {
            self.path = p.into();
        }
        let Some(v) = data.get("v") else {
            return Ok(());
        };
        if let Some(response) = v.get("response") {
            return self.fragments(&response["fragments"], on);
        }
        match self.path.as_str() {
            "response/fragments" => self.fragments(v, on)?,
            "response/fragments/-1/content" => {
                self.text(v.as_str().ok_or_else(|| changed("content"))?, on)
            }
            "response/status" => self.finished = v == "FINISHED",
            _ => {}
        }
        Ok(())
    }
}

/// Reads one reply to its end. A reply that stops early is an error.
pub fn read(reply: impl BufRead, on: &mut dyn FnMut(Event)) -> Result<(), Error> {
    let mut parser = Parser::default();
    for line in reply.lines() {
        let line = line.map_err(|e| Error::Network {
            endpoint: EP,
            message: e.to_string(),
        })?;
        parser.line(&line, on)?;
    }
    if parser.finished {
        Ok(())
    } else {
        Err(Error::Network {
            endpoint: EP,
            message: "the reply ended before it was finished".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SSE: &str = include_str!("../../tests/fixtures/completion.sse");

    fn run(sse: &str) -> (Result<(), Error>, String, String, Vec<Event>) {
        let (mut think, mut text, mut rest) = (String::new(), String::new(), Vec::new());
        let result = read(sse.as_bytes(), &mut |e| match e {
            Event::Think(t) => think += &t,
            Event::Text(t) => text += &t,
            other => rest.push(other),
        });
        (result, think, text, rest)
    }

    #[test]
    fn fixture_parses() {
        let (result, think, text, rest) = run(SSE);
        result.unwrap();
        assert_eq!(think, "Let me think.");
        assert_eq!(text, "Hello there.");
        assert_eq!(
            rest,
            [
                Event::Ready { message_id: 2 },
                Event::Title("Greeting".into())
            ]
        );
    }

    #[test]
    fn cut_off_reply_is_an_error() {
        let cut = SSE.split("data: {\"p\":\"response\",").next().unwrap();
        assert!(matches!(run(cut).0, Err(Error::Network { .. })));
    }

    #[test]
    fn renamed_field_is_named() {
        let broken = SSE.replace("\"type\":\"THINK\"", "\"kind\":\"THINK\"");
        assert_eq!(run(&broken).0, Err(changed("fragments.type")));
    }
}
