//! Response shapes. Unknown fields are ignored; missing ones fail to parse.
//!
//! Every response: `{code, msg, data: {biz_code, biz_msg, biz_data}}`.
//! Only `code: 0` has been recorded; that `data` and `biz_data` can be null
//! on an error is an assumption.

use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
pub struct Envelope<T> {
    pub code: i64,
    pub msg: String,
    pub data: Option<Data<T>>,
}

#[derive(Debug, Deserialize)]
pub struct Data<T> {
    pub biz_code: i64,
    pub biz_msg: String,
    pub biz_data: Option<T>,
}

/// `chat_session/create`. Also sends title (null), title_type, model_type,
/// pinned, updated_at, inserted_at, seq_id, agent, version, is_empty,
/// current_message_id (null) and ttl_seconds.
#[derive(Debug, Deserialize)]
pub struct Created {
    pub chat_session: NewSession,
}

#[derive(Debug, Deserialize)]
pub struct NewSession {
    pub id: String,
}

/// `chat_session/fetch_page`.
#[derive(Debug, Deserialize)]
// ponytail: read by `ds agents` (Stage 4)
#[allow(dead_code)]
pub struct SessionPage {
    pub chat_sessions: Vec<Session>,
    pub has_more: bool,
}

/// Also sends title_type and model_type.
#[derive(Debug, Deserialize)]
#[allow(dead_code)] // same
pub struct Session {
    pub id: String,
    pub title: Option<String>,
    pub pinned: bool,
    pub updated_at: f64,
}

/// `chat/create_pow_challenge`.
#[derive(Debug, Deserialize)]
pub struct PowData {
    pub challenge: Challenge,
}

/// Also sends expire_after.
#[derive(Debug, Deserialize)]
pub struct Challenge {
    pub algorithm: String,
    pub challenge: String,
    pub salt: String,
    pub signature: String,
    pub difficulty: u64,
    pub expire_at: u64,
    pub target_path: String,
}

/// What goes, as base64 JSON, in the proof-of-work header.
#[derive(Serialize)]
pub struct PowAnswer<'a> {
    pub algorithm: &'a str,
    pub challenge: &'a str,
    pub salt: &'a str,
    pub answer: u64,
    pub signature: &'a str,
    pub target_path: &'a str,
}

#[derive(Serialize)]
pub struct Completion<'a> {
    pub chat_session_id: &'a str,
    pub parent_message_id: Option<i64>,
    pub prompt: &'a str,
    pub ref_file_ids: &'a [String],
    pub thinking_enabled: bool,
    pub search_enabled: bool,
}

#[derive(Deserialize)]
pub struct History {
    chat_session: Current,
    chat_messages: Vec<Past>,
}

#[derive(Deserialize)]
struct Current {
    current_message_id: Option<i64>,
}

#[derive(Deserialize)]
struct Past {
    role: String,
    fragments: Vec<Fragment>,
}

#[derive(Deserialize)]
struct Fragment {
    r#type: String,
    content: Option<String>,
}

impl From<History> for super::History {
    fn from(h: History) -> Self {
        let messages = h.chat_messages.into_iter().map(|m| {
            let of = |kind: &str| -> String {
                m.fragments
                    .iter()
                    .filter(|f| f.r#type == kind)
                    .filter_map(|f| f.content.as_deref())
                    .collect()
            };
            let user = m.role == "USER";
            super::Past {
                user,
                text: of(if user { "REQUEST" } else { "RESPONSE" }),
                think: of("THINK"),
            }
        });
        super::History {
            parent: h.chat_session.current_message_id,
            messages: messages.collect(),
        }
    }
}

#[derive(Deserialize)]
pub struct File {
    pub id: String,
    pub status: String,
}

#[derive(Deserialize)]
pub struct Files {
    pub files: Vec<File>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const CREATE: &str = include_str!("../../tests/fixtures/create_session.json");
    const LIST: &str = include_str!("../../tests/fixtures/list_sessions.json");

    #[test]
    fn pow_fixture_parses() {
        let p: PowData = biz(include_str!("../../tests/fixtures/pow_challenge.json"));
        assert_eq!(p.challenge.difficulty, 144000);
    }

    fn biz<T: serde::de::DeserializeOwned>(json: &str) -> T {
        let e: Envelope<T> = serde_json::from_str(json).unwrap();
        assert_eq!(e.code, 0);
        e.data.unwrap().biz_data.unwrap()
    }

    #[test]
    fn create_session_fixture_parses() {
        let c: Created = biz(CREATE);
        assert_eq!(c.chat_session.id, "00000000-0000-4000-8000-000000000001");
    }

    #[test]
    fn list_sessions_fixture_parses() {
        let p: SessionPage = biz(LIST);
        assert_eq!(p.chat_sessions.len(), 2);
        assert!(p.chat_sessions[0].pinned);
        assert!(!p.has_more);
    }

    #[test]
    fn history_gives_the_parent_and_the_texts() {
        let h: History = serde_json::from_str(
            r#"{"chat_session":{"current_message_id":2},"chat_messages":[
            {"role":"USER","fragments":[{"type":"REQUEST","content":"hi"}]},
            {"role":"ASSISTANT","fragments":[{"type":"THINK","content":"hm"},
            {"type":"RESPONSE","content":"hello"}]}]}"#,
        )
        .unwrap();
        let h = crate::net::History::from(h);
        assert_eq!(h.parent, Some(2));
        assert_eq!(
            (h.messages[0].user, h.messages[0].text.as_str()),
            (true, "hi")
        );
        assert_eq!(h.messages[1].text, "hello");
        assert_eq!(h.messages[1].think, "hm");
    }

    #[test]
    fn missing_field_is_an_error() {
        let broken = LIST.replace("\"has_more\"", "\"renamed\"");
        let err = serde_json::from_str::<Envelope<SessionPage>>(&broken).unwrap_err();
        assert!(err.to_string().contains("has_more"));
    }
}
