//! Every path, header and app version, and nothing else.
//! Source: a browser recording of chat.deepseek.com (2026-12-29).
//!
//! POST /chat_session/create       body `{}`, content-type application/json
//! GET  /chat_session/fetch_page   query `lte_cursor.pinned=false`, no body
//!      (the parameter for the next page is not recorded yet)
//!
//! Headers the web client sent on both: authorization, x-client-bundle-id,
//! x-client-platform, x-client-version, x-client-locale,
//! x-client-timezone-offset, x-device-id, x-device-model, plus cookies.
//! Which of them the API requires is untested.
//!
//! Human check: HTTP 405, text/html, header `x-amzn-waf-action: captcha`
//! (recorded on /users/login).
//!
//! Not recorded yet: completion, pow challenge, history, stop, upload, logout.

pub const BASE: &str = "https://chat.deepseek.com/api/v0";
pub const CREATE_SESSION: &str = "/chat_session/create";
pub const LIST_SESSIONS: &str = "/chat_session/fetch_page";
pub const LIST_SESSIONS_QUERY: (&str, &str) = ("lte_cursor.pinned", "false");
pub const CLIENT_PLATFORM: (&str, &str) = ("x-client-platform", "web");
pub const CLIENT_VERSION: (&str, &str) = ("x-client-version", "2.10.2");
