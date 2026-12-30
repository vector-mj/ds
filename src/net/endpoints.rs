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
//! GET  /chat/history_messages    query `chat_session_id`
//! POST /file/upload_file         multipart field `file`, with a proof of work
//!      for its own path and headers x-file-size, x-model-type,
//!      x-thinking-enabled
//! GET  /file/fetch_files         query `file_ids`; status PENDING, then SUCCESS
//!
//! GET  /users/auth_token/list, /users/settings, /download_export_history
//! POST /users/update_settings        body `{"training_allowed":bool}`
//! POST /chat_session/delete_all, /users/logout_all_sessions    no body
//!
//! Not recorded yet: ending one session only, asking for an export, the next
//! page of the list.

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
pub const HISTORY: &str = "/chat/history_messages";
pub const HISTORY_QUERY: &str = "chat_session_id";
pub const UPLOAD: &str = "/file/upload_file";
pub const UPLOAD_TARGET: &str = "/api/v0/file/upload_file";
pub const FETCH_FILES: &str = "/file/fetch_files";
pub const FETCH_FILES_QUERY: &str = "file_ids";
pub const FILE_SIZE_HEADER: &str = "x-file-size";
pub const MODEL_TYPE: (&str, &str) = ("x-model-type", "default");
pub const UPLOAD_THINKING: (&str, &str) = ("x-thinking-enabled", "0");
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

pub const STOP: &str = "/chat/stop_stream";
pub const CONTINUE: &str = "/chat/continue";
pub const RENAME: &str = "/chat_session/update_title";
pub const DELETE: &str = "/chat_session/delete";
pub const PIN: &str = "/chat_session/batch_update_pinned";
pub const DEVICES: &str = "/users/auth_token/list";
pub const SETTINGS: &str = "/users/settings";
pub const UPDATE_SETTINGS: &str = "/users/update_settings";
pub const EXPORT: &str = "/download_export_history";
pub const DELETE_ALL: &str = "/chat_session/delete_all";
pub const LOGOUT_ALL: &str = "/users/logout_all_sessions";
pub const TICKET: &str = "/auth/ticket";
/// A websocket. See `voice.rs`.
pub const TTS: &str = "/chat/tts/";
pub const VOICES: &str = "/chat/tts/voices";
pub const VOICE: &str = "/chat/tts/voice";
/// Samples a second of `format=pcm`, from the website's public script.
pub const VOICE_RATE: u32 = 24_000;
