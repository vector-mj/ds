//! Every path, header and app version, and nothing else.
//! Source: a browser recording of chat.deepseek.com (2026-12-29).
//!
//! POST /chat_session/create       body `{}`
//! GET  /chat_session/fetch_page   query `lte_cursor.pinned=false`, no body
//!      (the parameter for the next page is not recorded yet)
//! POST /chat/create_pow_challenge body `{"target_path":"/api/v0/chat/completion"}`
//! POST /chat/completion           header `x-ds-pow-response`, body
//!      chat_session_id, parent_message_id, prompt, ref_file_ids,
//!      thinking_enabled, search_enabled; answers with text/event-stream.
//!      The web client also sent model_type, action, preempt, a device
//!      fingerprint and `x-hif-*` headers. We do not imitate those.
//!
//! Headers the web client sent: authorization, x-client-bundle-id,
//! x-client-platform, x-client-version, x-client-locale,
//! x-client-timezone-offset, x-device-id, x-device-model, plus cookies.
//! Which of them the API requires is untested.
//!
//! Human check: HTTP 405, text/html, header `x-amzn-waf-action: captcha`
//! (recorded on /users/login).
//!
//! Not recorded yet: history, stop, upload, logout.

pub const BASE: &str = "https://chat.deepseek.com/api/v0";
pub const CREATE_SESSION: &str = "/chat_session/create";
pub const LIST_SESSIONS: &str = "/chat_session/fetch_page";
pub const LIST_SESSIONS_QUERY: (&str, &str) = ("lte_cursor.pinned", "false");
pub const CLIENT_PLATFORM: (&str, &str) = ("x-client-platform", "web");
pub const CLIENT_VERSION: (&str, &str) = ("x-client-version", "2.10.2");
pub const POW_CHALLENGE: &str = "/chat/create_pow_challenge";
pub const COMPLETION: &str = "/chat/completion";
pub const POW_TARGET: &str = "/api/v0/chat/completion";
pub const POW_HEADER: &str = "x-ds-pow-response";
pub const POW_ALGORITHM: &str = "DeepSeekHashV1";
pub const HUMAN_CHECK_HEADER: &str = "x-amzn-waf-action";
/// Body `code` for a bad or expired login token.
pub const INVALID_TOKEN: i64 = 40003;

/// The website, for the browser tab and for signing in.
pub const SITE: &str = "https://chat.deepseek.com";
/// A chat's page is the site, this, and the chat id.
pub const CHAT_PAGE: &str = "/a/chat/s/";
/// Local storage entry holding `{"value": <login token>}`.
pub const TOKEN_KEY: &str = "userToken";
/// The message box on a chat page. Not in the recording: assumed.
pub const MESSAGE_BOX: &str = "textarea";
/// The cookies `ds login --cookies` may load.
pub const COOKIE_DOMAIN: &str = "deepseek.com";
