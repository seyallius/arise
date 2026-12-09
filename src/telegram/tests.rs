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
fn endpoint_uses_default_or_configured_origin() {
    let default = HttpTransport::new(BotToken::new("123:abc").unwrap(), None).unwrap();
    assert_eq!(
        default.endpoint("getMe"),
        "https://api.telegram.org/bot123:abc/getMe"
    );
    let configured = HttpTransport::new(
        BotToken::new("123:abc").unwrap(),
        Some("https://tg.example.com/api/"),
    )
    .unwrap();
    assert_eq!(
        configured.endpoint("getMe"),
        "https://tg.example.com/api/bot123:abc/getMe"
    );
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
    let u =
        Update::from_value(json!({ "update_id": 9, "message": { "unexpected": true } })).unwrap();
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

#[test]
fn code_entities_mark_spans_in_utf16_units() {
    let (text, e) = code_entities("⏳ Restarting `x.service`…");
    assert_eq!(text, "⏳ Restarting x.service…");
    assert_eq!(e, [json!({"type": "code", "offset": 13, "length": 9})]);

    let (text, e) = code_entities("🟩 `a`");
    assert_eq!(text, "🟩 a");
    assert_eq!(e, [json!({"type": "code", "offset": 3, "length": 1})]);

    let (text, e) = code_entities("`a` and `bc`");
    assert_eq!(text, "a and bc");
    assert_eq!(
        e,
        [
            json!({"type": "code", "offset": 0, "length": 1}),
            json!({"type": "code", "offset": 6, "length": 2}),
        ]
    );

    let (text, e) = code_entities("`a` then `b");
    assert_eq!(text, "a then `b");
    assert_eq!(e, [json!({"type": "code", "offset": 0, "length": 1})]);

    let (text, e) = code_entities("empty `` pair");
    assert_eq!(text, "empty  pair");
    assert!(e.is_empty());

    let (text, e) = code_entities("plain text");
    assert_eq!(text, "plain text");
    assert!(e.is_empty());
}
