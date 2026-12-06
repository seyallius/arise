//! Plain-text formatting for replies.

use super::*;

pub(super) fn bounded(text: &str) -> String {
    if text.chars().count() <= MAX_REPLY_CHARS {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(MAX_REPLY_CHARS - 1).collect();
    cut.push('…');
    cut
}

pub(super) fn fmt_duration(d: Duration) -> String {
    let s = d.as_secs();
    let (days, hours, mins, secs) = (s / 86_400, s / 3_600 % 24, s / 60 % 60, s % 60);
    match (days, hours) {
        (0, 0) => format!("{mins}m {secs}s"),
        (0, _) => format!("{hours}h {mins}m {secs}s"),
        _ => format!("{days}d {hours}h {mins}m"),
    }
}

/// Unix seconds to `YYYY-MM-DD HH:MM:SS UTC` (Howard Hinnant's civil-from-days).
pub(super) fn fmt_utc(unix: i64) -> String {
    let (days, secs) = (unix.div_euclid(86_400), unix.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        secs / 3_600,
        secs / 60 % 60,
        secs % 60
    )
}

/// One frame of an indeterminate loader: the bar fills one cell per frame, then starts over.
pub(super) fn loader_frame(progress: &str, frame: usize) -> String {
    let filled = frame % (LOADER_CELLS + 1);
    let bar = "🟩".repeat(filled) + &"⬜".repeat(LOADER_CELLS - filled);
    format!("⏳ {progress}\n{bar}")
}
