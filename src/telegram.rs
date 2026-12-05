//! Telegram Bot API transport, retry rules, startup drain and the in-memory update cursor.

use rand::Rng;
use serde::{
    de::{DeserializeOwned, IgnoredAny},
    Deserialize,
};
use serde_json::{json, Value};
use std::{fmt, time::Duration};
use tracing::warn;

const API_ORIGIN: &str = "https://api.telegram.org";
pub const POLL_TIMEOUT_SECS: u64 = 50;
const POLL_DEADLINE: Duration = Duration::from_secs(65);
const REQUEST_DEADLINE: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const BACKOFF_BASE_MS: u64 = 1_000;
const BACKOFF_CAP_MS: u64 = 60_000;
const DEFAULT_RETRY_AFTER_SECS: u64 = 5;
const MAX_RETRY_AFTER_SECS: u64 = 3_600;
const MAX_AGE_SECS: i64 = 120;
const MAX_FUTURE_SECS: i64 = 30;

// ---- Public types ----

/// One update; unsupported or malformed payloads can still advance the cursor.
#[derive(Debug)]
pub struct Update {
    pub update_id: i64,
    pub message: Option<Message>,
    pub callback: Option<Callback>,
}

impl Update {
    /// Parses leniently so one odd update can never block the queue.
    pub fn from_value(value: Value) -> Option<Self> {
        let update_id = value.get("update_id")?.as_i64()?;
        let message = value
            .get("message")
            .and_then(|m| Message::deserialize(m).ok());
        let callback = value
            .get("callback_query")
            .and_then(|query| Callback::deserialize(query).ok());
        Some(Self {
            update_id,
            message,
            callback,
        })
    }
}

#[derive(Debug, Deserialize)]
pub struct Callback {
    pub id: String,
    pub from: User,
    pub message: Option<CallbackMessage>,
    pub data: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CallbackMessage {
    pub message_id: i64,
    pub date: i64,
    pub chat: Chat,
}

impl CallbackMessage {
    pub fn fresh(&self, now: i64) -> bool {
        self.date > 0
            && now
                .checked_sub(self.date)
                .is_some_and(|age| (-MAX_FUTURE_SECS..=MAX_AGE_SECS).contains(&age))
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Button {
    pub text: String,
    pub callback_data: String,
}

#[derive(Debug, Deserialize)]
pub struct Message {
    pub date: i64,
    pub chat: Chat,
    pub from: Option<User>,
    pub text: Option<String>,
    pub sender_chat: Option<IgnoredAny>,
    pub forward_origin: Option<IgnoredAny>,
    pub forward_date: Option<IgnoredAny>,
    pub is_automatic_forward: Option<bool>,
    pub edit_date: Option<IgnoredAny>,
}

impl Message {
    /// Also used for pairing, before any authorized IDs have been configured.
    pub fn original_private_text(&self, now: i64) -> Result<&str, &'static str> {
        if self.from.as_ref().is_none_or(|user| user.is_bot) {
            return Err("missing or bot sender");
        }
        if self.chat.kind != "private" {
            return Err("not a private chat");
        }
        if self.sender_chat.is_some()
            || self.forward_origin.is_some()
            || self.forward_date.is_some()
            || self.is_automatic_forward == Some(true)
            || self.edit_date.is_some()
        {
            return Err("not an original message");
        }
        let age = now.checked_sub(self.date).ok_or("stale")?;
        if !(-MAX_FUTURE_SECS..=MAX_AGE_SECS).contains(&age) {
            return Err("stale");
        }
        self.text.as_deref().ok_or("not text")
    }
}

#[derive(Debug, Deserialize)]
pub struct Chat {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Debug, Deserialize)]
pub struct User {
    pub id: i64,
    pub is_bot: bool,
}

/// Sanitized failure classes. Never carries Telegram descriptions or URLs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiError {
    Transient(&'static str),
    RetryAfter(u64),
    Conflict,
    Unauthorized,
    Rejected,
}

/// Telegram refused the bot token; the daemon cannot continue.
#[derive(Debug, PartialEq, Eq)]
pub struct InvalidToken;

pub struct BotToken(String);

impl BotToken {
    pub fn new(raw: &str) -> Result<Self, &'static str> {
        let token = raw.trim();
        let valid = |c: char| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-');
        if token.contains(':') && token.chars().all(valid) {
            Ok(Self(token.to_owned()))
        } else {
            Err("bot token is malformed")
        }
    }
}

impl fmt::Debug for BotToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BotToken(<redacted>)")
    }
}

pub trait Transport {
    /// Returns the bot username from getMe.
    async fn get_me(&self) -> Result<String, ApiError>;
    async fn get_updates(
        &self,
        offset: Option<i64>,
        timeout_secs: u64,
    ) -> Result<Vec<Update>, ApiError>;
    async fn send_message(&self, chat_id: i64, text: &str) -> Result<(), ApiError>;
    async fn send_menu(
        &self,
        chat_id: i64,
        text: &str,
        buttons: &[Button],
    ) -> Result<i64, ApiError>;
    async fn answer_callback(&self, id: &str, text: &str) -> Result<(), ApiError>;
}

// ---- HTTP transport ----

pub struct HttpTransport {
    client: reqwest::Client,
    token: BotToken,
}

impl HttpTransport {
    pub fn new(token: BotToken) -> Result<Self, &'static str> {
        let client = reqwest::Client::builder()
            .use_rustls_tls()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|_| "cannot build HTTP client")?;
        Ok(Self { client, token })
    }

    /// Errors are mapped to static classes: reqwest errors embed the token-bearing URL.
    async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        body: Value,
        deadline: Duration,
    ) -> Result<T, ApiError> {
        let url = format!("{API_ORIGIN}/bot{}/{method}", self.token.0);
        let response = self
            .client
            .post(url)
            .json(&body)
            .timeout(deadline)
            .send()
            .await
            .map_err(|_| ApiError::Transient("transport"))?;
        let status = response.status().as_u16();
        let bytes = response
            .bytes()
            .await
            .map_err(|_| ApiError::Transient("transport"))?;
        let http_ok = (200..300).contains(&status);
        match serde_json::from_slice::<Envelope<T>>(&bytes) {
            Ok(Envelope {
                ok: true,
                result: Some(result),
                ..
            }) if http_ok => Ok(result),
            Ok(Envelope {
                ok: false,
                error_code,
                parameters,
                ..
            }) => Err(classify(
                error_code.unwrap_or(status),
                parameters.and_then(|p| p.retry_after),
            )),
            _ if http_ok => Err(ApiError::Transient("invalid response")),
            _ => Err(classify(status, None)),
        }
    }
}

impl Transport for HttpTransport {
    async fn get_me(&self) -> Result<String, ApiError> {
        let me: Me = self.call("getMe", json!({}), REQUEST_DEADLINE).await?;
        me.username.ok_or(ApiError::Transient("invalid response"))
    }

    async fn get_updates(
        &self,
        offset: Option<i64>,
        timeout_secs: u64,
    ) -> Result<Vec<Update>, ApiError> {
        let mut body =
            json!({ "timeout": timeout_secs, "allowed_updates": ["message", "callback_query"] });
        if let Some(offset) = offset {
            body["offset"] = offset.into();
        }
        let deadline = if timeout_secs == 0 {
            REQUEST_DEADLINE
        } else {
            POLL_DEADLINE
        };
        let raw: Vec<Value> = self.call("getUpdates", body, deadline).await?;
        raw.into_iter()
            .map(Update::from_value)
            .collect::<Option<Vec<_>>>()
            .ok_or(ApiError::Transient("invalid response"))
    }

    async fn send_message(&self, chat_id: i64, text: &str) -> Result<(), ApiError> {
        let body = json!({ "chat_id": chat_id, "text": text });
        let _: IgnoredAny = self.call("sendMessage", body, REQUEST_DEADLINE).await?;
        Ok(())
    }

    async fn send_menu(
        &self,
        chat_id: i64,
        text: &str,
        buttons: &[Button],
    ) -> Result<i64, ApiError> {
        let rows: Vec<_> = buttons.iter().map(|button| [button]).collect();
        let body =
            json!({ "chat_id": chat_id, "text": text, "reply_markup": {"inline_keyboard": rows} });
        #[derive(Deserialize)]
        struct SentMessage {
            message_id: i64,
        }
        let message: SentMessage = self.call("sendMessage", body, REQUEST_DEADLINE).await?;
        (message.message_id > 0)
            .then_some(message.message_id)
            .ok_or(ApiError::Rejected)
    }

    async fn answer_callback(&self, id: &str, text: &str) -> Result<(), ApiError> {
        let body = json!({ "callback_query_id": id, "text": text });
        let _: IgnoredAny = self
            .call("answerCallbackQuery", body, REQUEST_DEADLINE)
            .await?;
        Ok(())
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    ok: bool,
    result: Option<T>,
    error_code: Option<u16>,
    parameters: Option<ResponseParameters>,
}

#[derive(Deserialize)]
struct ResponseParameters {
    retry_after: Option<u64>,
}

#[derive(Deserialize)]
struct Me {
    username: Option<String>,
}

fn classify(status: u16, retry_after: Option<u64>) -> ApiError {
    match status {
        401 | 404 => ApiError::Unauthorized,
        409 => ApiError::Conflict,
        429 => ApiError::RetryAfter(
            retry_after
                .unwrap_or(DEFAULT_RETRY_AFTER_SECS)
                .min(MAX_RETRY_AFTER_SECS),
        ),
        500..=599 => ApiError::Transient("server error"),
        _ => ApiError::Rejected,
    }
}

// ---- Retry rules ----

/// Capped exponential backoff with jitter; reset after any successful call.
#[derive(Debug, Default)]
pub struct Backoff {
    failures: u32,
}

impl Backoff {
    pub fn reset(&mut self) {
        self.failures = 0;
    }

    fn next_delay(&mut self) -> Duration {
        let capped = (BACKOFF_BASE_MS << self.failures.min(6)).min(BACKOFF_CAP_MS);
        self.failures = self.failures.saturating_add(1);
        let half = capped / 2;
        Duration::from_millis(half + rand::thread_rng().gen_range(0..=half))
    }
}

/// Sleeps as the error requires, or stops on an invalid token.
pub async fn wait_after(error: ApiError, backoff: &mut Backoff) -> Result<(), InvalidToken> {
    let delay = match error {
        ApiError::Unauthorized => return Err(InvalidToken),
        ApiError::RetryAfter(secs) => {
            warn!(retry_after = secs, "telegram rate limit; waiting");
            Duration::from_secs(secs)
        }
        ApiError::Conflict => {
            warn!("telegram conflict: a webhook is set or another process polls this token; investigate");
            backoff.next_delay()
        }
        ApiError::Transient(reason) => {
            warn!(reason, "telegram request failed; retrying");
            backoff.next_delay()
        }
        ApiError::Rejected => {
            warn!("telegram rejected the request; retrying");
            backoff.next_delay()
        }
    };
    tokio::time::sleep(delay).await;
    Ok(())
}

pub async fn bot_username<T: Transport>(
    transport: &T,
    backoff: &mut Backoff,
) -> Result<String, InvalidToken> {
    loop {
        match transport.get_me().await {
            Ok(name) => {
                backoff.reset();
                return Ok(name);
            }
            Err(e) => wait_after(e, backoff).await?,
        }
    }
}

// ---- Cursor, drain and polling ----

/// Next offset plus the high-water mark used to skip duplicates.
#[derive(Debug, Default)]
pub struct Cursor {
    offset: Option<i64>,
    high_water: Option<i64>,
}

impl Cursor {
    /// Sorts, drops duplicates, and advances the offset past every fresh update before it is dispatched.
    fn accept(&mut self, mut updates: Vec<Update>) -> Vec<Update> {
        updates.sort_by_key(|u| u.update_id);
        let mut fresh = Vec::with_capacity(updates.len());
        for update in updates {
            if self.high_water.is_some_and(|h| update.update_id <= h) {
                continue;
            }
            self.high_water = Some(update.update_id);
            self.offset = Some(update.update_id.saturating_add(1));
            fresh.push(update);
        }
        fresh
    }

    /// An empty response with an offset means Telegram acknowledged everything before it.
    fn acknowledged(&mut self) {
        *self = Self::default();
    }
}

/// Discards everything queued while the daemon was down. Returns how many updates were dropped.
pub async fn drain<T: Transport>(
    transport: &T,
    cursor: &mut Cursor,
    backoff: &mut Backoff,
) -> Result<usize, InvalidToken> {
    let mut dropped = 0;
    loop {
        match transport.get_updates(cursor.offset, 0).await {
            Ok(updates) if updates.is_empty() => {
                backoff.reset();
                cursor.acknowledged();
                return Ok(dropped);
            }
            Ok(updates) => {
                backoff.reset();
                dropped += cursor.accept(updates).len();
            }
            Err(e) => wait_after(e, backoff).await?,
        }
    }
}

/// One long poll. Returns fresh updates in increasing ID order; transient errors keep the cursor.
pub async fn poll<T: Transport>(
    transport: &T,
    cursor: &mut Cursor,
    backoff: &mut Backoff,
) -> Result<Vec<Update>, InvalidToken> {
    match transport
        .get_updates(cursor.offset, POLL_TIMEOUT_SECS)
        .await
    {
        Ok(updates) => {
            backoff.reset();
            if updates.is_empty() {
                cursor.acknowledged();
            }
            Ok(cursor.accept(updates))
        }
        Err(e) => {
            wait_after(e, backoff).await?;
            Ok(Vec::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeTelegram;

    fn bare(id: i64) -> Update {
        Update::from_value(json!({ "update_id": id })).unwrap()
    }

    fn ids(updates: &[Update]) -> Vec<i64> {
        updates.iter().map(|u| u.update_id).collect()
    }

    #[test]
    fn classifies_http_failures() {
        assert_eq!(classify(401, None), ApiError::Unauthorized);
        assert_eq!(classify(409, None), ApiError::Conflict);
        assert_eq!(classify(429, Some(7)), ApiError::RetryAfter(7));
        assert_eq!(
            classify(429, None),
            ApiError::RetryAfter(DEFAULT_RETRY_AFTER_SECS)
        );
        assert_eq!(classify(502, None), ApiError::Transient("server error"));
        assert_eq!(classify(400, None), ApiError::Rejected);
    }

    #[test]
    fn token_is_redacted_and_validated() {
        let token = BotToken::new(" 123456:ABC-def_g\n").unwrap();
        assert_eq!(format!("{token:?}"), "BotToken(<redacted>)");
        assert!(BotToken::new("").is_err());
        assert!(BotToken::new("123 456:abc").is_err());
    }

    #[test]
    fn backoff_is_capped_with_jitter() {
        let mut b = Backoff::default();
        let first = b.next_delay();
        assert!(first >= Duration::from_millis(500) && first <= Duration::from_secs(1));
        for _ in 0..20 {
            assert!(b.next_delay() <= Duration::from_millis(BACKOFF_CAP_MS));
        }
    }

    #[test]
    fn cursor_sorts_dedups_and_clears() {
        let mut c = Cursor::default();
        assert_eq!(ids(&c.accept(vec![bare(5), bare(3), bare(3)])), [3, 5]);
        assert_eq!(c.offset, Some(6));
        assert_eq!(ids(&c.accept(vec![bare(4), bare(5), bare(6)])), [6]);
        c.acknowledged();
        assert_eq!(c.offset, None);
        // After acknowledgement a restarted ID sequence is accepted again.
        assert_eq!(ids(&c.accept(vec![bare(1)])), [1]);
    }

    #[test]
    fn odd_updates_parse_without_message() {
        let u = Update::from_value(json!({ "update_id": 9, "message": { "unexpected": true } }))
            .unwrap();
        assert!(u.message.is_none());
        assert!(Update::from_value(json!({ "message": {} })).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn drain_discards_until_empty_and_retries() {
        let t = FakeTelegram::default();
        t.push(Ok(vec![bare(1), bare(2)]));
        t.push(Err(ApiError::Transient("transport")));
        t.push(Err(ApiError::RetryAfter(3)));
        t.push(Ok(vec![bare(3)]));
        t.push(Ok(vec![]));
        let mut cursor = Cursor::default();
        let dropped = drain(&t, &mut cursor, &mut Backoff::default())
            .await
            .unwrap();
        assert_eq!(dropped, 3);
        assert_eq!(
            t.calls(),
            [
                (None, 0),
                (Some(3), 0),
                (Some(3), 0),
                (Some(3), 0),
                (Some(4), 0)
            ]
        );
        assert_eq!(cursor.offset, None);
    }

    #[tokio::test(start_paused = true)]
    async fn poll_keeps_cursor_on_errors_and_stops_on_bad_token() {
        let t = FakeTelegram::default();
        t.push(Ok(vec![bare(10)]));
        t.push(Err(ApiError::Conflict));
        t.push(Err(ApiError::Transient("server error")));
        t.push(Ok(vec![bare(10), bare(11)]));
        t.push(Err(ApiError::Unauthorized));
        let (mut c, mut b) = (Cursor::default(), Backoff::default());
        assert_eq!(ids(&poll(&t, &mut c, &mut b).await.unwrap()), [10]);
        assert!(poll(&t, &mut c, &mut b).await.unwrap().is_empty());
        assert!(poll(&t, &mut c, &mut b).await.unwrap().is_empty());
        assert_eq!(ids(&poll(&t, &mut c, &mut b).await.unwrap()), [11]);
        assert_eq!(poll(&t, &mut c, &mut b).await.unwrap_err(), InvalidToken);
        let offsets: Vec<_> = t.calls().into_iter().map(|(o, _)| o).collect();
        assert_eq!(offsets, [None, Some(11), Some(11), Some(11), Some(12)]);
    }
}
