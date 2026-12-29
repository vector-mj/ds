//! Response shapes. Unknown fields are ignored; missing ones fail to parse.
//!
//! Every response: `{code, msg, data: {biz_code, biz_msg, biz_data}}`.
//! Only `code: 0` has been recorded; that `data` and `biz_data` can be null
//! on an error is an assumption.

use serde::Deserialize;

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
pub struct SessionPage {
    pub chat_sessions: Vec<Session>,
    pub has_more: bool,
}

/// Also sends title_type and model_type.
#[derive(Debug, Deserialize)]
pub struct Session {
    pub id: String,
    pub title: Option<String>,
    pub pinned: bool,
    pub updated_at: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    const CREATE: &str = include_str!("../../tests/fixtures/create_session.json");
    const LIST: &str = include_str!("../../tests/fixtures/list_sessions.json");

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
    fn missing_field_is_an_error() {
        let broken = LIST.replace("\"has_more\"", "\"renamed\"");
        let err = serde_json::from_str::<Envelope<SessionPage>>(&broken).unwrap_err();
        assert!(err.to_string().contains("has_more"));
    }
}
