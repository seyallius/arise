//! Pairs the operator's Telegram account during first setup.

use super::*;

pub(super) async fn pair<T: Transport>(transport: &T) -> Result<(i64, i64), String> {
    let bot = transport.get_me().await.map_err(pair_error)?;
    if bot.is_empty()
        || bot.len() > 32
        || !bot.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return Err("Telegram returned an invalid bot username".into());
    }
    let challenge: String = OsRng
        .sample_iter(Alphanumeric)
        .take(24)
        .map(char::from)
        .collect();
    let challenge = format!("/pair {challenge}");
    let issued = unix_now();
    println!("Open the private chat with @{bot} and send this exact message within two minutes:\n{challenge}");
    wait_for_pairing(transport, &challenge, issued).await
}

pub(super) async fn wait_for_pairing<T: Transport>(
    transport: &T,
    challenge: &str,
    issued: i64,
) -> Result<(i64, i64), String> {
    let mut offset = None;
    loop {
        let updates = transport
            .get_updates(offset, 10)
            .await
            .map_err(pair_error)?;
        for update in updates {
            let next = update.update_id.saturating_add(1);
            offset = Some(offset.map_or(next, |old: i64| old.max(next)));
            if let Some(ids) = pairing_ids(&update, challenge, issued, unix_now()) {
                return Ok(ids);
            }
        }
    }
}

fn pairing_ids(update: &Update, challenge: &str, issued: i64, now: i64) -> Option<(i64, i64)> {
    let message = update.message.as_ref()?;
    if message.date < issued || message.original_private_text(now).ok()? != challenge {
        return None;
    }
    Some((message.from.as_ref()?.id, message.chat.id))
}

pub(super) fn pair_error(error: ApiError) -> String {
    match error {
        ApiError::Unauthorized => "Telegram rejected the token",
        ApiError::Conflict => "pairing requires a bot without a webhook or another polling client",
        ApiError::RetryAfter(_) => "Telegram rate-limited pairing; wait before trying again",
        _ => "could not pair with Telegram; check outbound HTTPS and retry",
    }
    .into()
}
