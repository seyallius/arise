//! Authorization first, then command parsing, replies, and the single pending reboot.

use crate::{
    config::{Config, ServiceUnit},
    ops::{self, HostOps, OpError},
    telegram::{Button, Callback, Transport, Update},
};
use rand::{rngs::OsRng, Rng};
use std::time::Duration;
use tokio::time::Instant;
use tracing::{info, warn};

const VERSION: &str = env!("CARGO_PKG_VERSION");
// Fits ten maximum-length unit names and their bounded states in /status.
const MAX_REPLY_CHARS: usize = 3_600;
const CODE_LEN: usize = 8;
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const FAILURE_LOG_WINDOW: Duration = Duration::from_secs(60);
const FAILURE_LOGS_PER_WINDOW: u32 = 10;
const MENU_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    Status,
    Uptime,
    RestartService,
    Lock,
    App,
    Restart,
    Confirm(String),
    Cancel,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    Command(Command),
    Usage(&'static str),
    Unknown,
    OtherBot,
}

/// Exact commands and arity. An `@suffix` must name this bot (case-insensitive).
pub fn parse(text: &str, bot_username: &str) -> Parsed {
    let mut words = text.split_whitespace();
    let Some(head) = words.next() else {
        return Parsed::Unknown;
    };
    let args: Vec<&str> = words.collect();
    let (name, target) = match head.split_once('@') {
        Some((name, target)) => (name, Some(target)),
        None => (head, None),
    };
    if target.is_some_and(|t| !t.eq_ignore_ascii_case(bot_username)) {
        return Parsed::OtherBot;
    }
    let (command, usage) = match name {
        "/start" | "/help" => (Command::Help, "/help"),
        "/status" => (Command::Status, "/status"),
        "/uptime" => (Command::Uptime, "/uptime"),
        "/restart_service" | "/restart-service" => (Command::RestartService, "/restart_service"),
        "/lock" => (Command::Lock, "/lock"),
        "/app" => (Command::App, "/app"),
        "/restart" => (Command::Restart, "/restart"),
        "/cancel" => (Command::Cancel, "/cancel"),
        "/confirm" => {
            return match args.as_slice() {
                [code] => Parsed::Command(Command::Confirm((*code).to_owned())),
                _ => Parsed::Usage("/confirm CODE"),
            }
        }
        _ => return Parsed::Unknown,
    };
    if args.is_empty() {
        Parsed::Command(command)
    } else {
        Parsed::Usage(usage)
    }
}

struct PendingReboot {
    code: String,
    user_id: i64,
    chat_id: i64,
    expires_at: Instant,
}

struct Menu {
    message_id: i64,
    expires_at: Instant,
    selections: Vec<Selection>,
}

struct Selection {
    token: String,
    used: bool,
}

pub struct Dispatcher<O> {
    config: Config,
    bot_username: String,
    ops: O,
    started: Instant,
    pending: Option<PendingReboot>,
    app_menu: Option<Menu>,
    service_menu: Option<Menu>,
    failures: FailureLog,
}

impl<O: HostOps> Dispatcher<O> {
    pub fn new(config: Config, bot_username: String, ops: O) -> Self {
        Self {
            config,
            bot_username,
            ops,
            started: Instant::now(),
            pending: None,
            app_menu: None,
            service_menu: None,
            failures: FailureLog::default(),
        }
    }

    pub async fn handle<T: Transport>(&mut self, transport: &T, update: &Update, now_unix: i64) {
        let update_id = update.update_id;
        if let Some(callback) = &update.callback {
            return self
                .menu_callback(transport, update_id, callback, now_unix)
                .await;
        }
        let text = match self.authorize(update, now_unix) {
            Ok(text) => text,
            Err(reason) => {
                if self.failures.allow() {
                    info!(update_id, reason, outcome = "ignored", "update dropped");
                }
                return;
            }
        };
        match parse(text, &self.bot_username) {
            Parsed::OtherBot => {}
            Parsed::Unknown => {
                self.send(
                    transport,
                    "unknown",
                    update_id,
                    "usage",
                    "Hmm, I didn’t recognize that command. Send /help and I’ll show you around.",
                )
                .await
            }
            Parsed::Usage(usage) => {
                self.send(
                    transport,
                    "usage",
                    update_id,
                    "usage",
                    &format!("Please try: {usage}"),
                )
                .await
            }
            Parsed::Command(command) => self.run(transport, update_id, command, now_unix).await,
        }
    }

    /// Only original text messages from the configured user in the configured private chat.
    fn authorize<'a>(&self, update: &'a Update, now_unix: i64) -> Result<&'a str, &'static str> {
        let m = update.message.as_ref().ok_or("not a message")?;
        let from = m.from.as_ref().ok_or("no sender")?;
        if from.is_bot {
            return Err("bot sender");
        }
        if from.id != self.config.allowed_user_id || m.chat.id != self.config.allowed_chat_id {
            return Err("unauthorized");
        }
        m.original_private_text(now_unix)
    }

    async fn run<T: Transport>(&mut self, t: &T, update_id: i64, command: Command, now_unix: i64) {
        match command {
            Command::Help => self.send(t, "help", update_id, "ok", &self.help()).await,
            Command::Status => {
                self.send(t, "status", update_id, "ok", &self.status(now_unix).await)
                    .await
            }
            Command::Uptime => self.uptime(t, update_id).await,
            Command::RestartService => self.restart_service(t, update_id).await,
            Command::Lock => self.lock(t, update_id).await,
            Command::App => self.app_menu(t, update_id).await,
            Command::Restart => self.request_reboot(t, update_id).await,
            Command::Confirm(code) => self.confirm(t, update_id, &code).await,
            Command::Cancel => self.cancel_reboot(t, update_id).await,
        }
    }

    async fn uptime<T: Transport>(&self, t: &T, update_id: i64) {
        let text = match self.ops.os_uptime().await {
            Ok(up) => format!("OS uptime: {}", fmt_duration(up)),
            Err(_) => "OS uptime is unavailable (cannot read /proc/uptime).".into(),
        };
        self.send(t, "uptime", update_id, "ok", &text).await;
    }

    async fn cancel_reboot<T: Transport>(&mut self, t: &T, update_id: i64) {
        self.expire_pending();
        let (outcome, text) = match self.pending.take() {
            Some(_) => ("cancelled", "Reboot request cancelled."),
            None => ("no_pending", "There’s no active reboot request."),
        };
        self.send(t, "cancel", update_id, outcome, text).await;
    }

    fn help(&self) -> String {
        let service = match &self.config.service_unit {
            Some(unit) => format!("restart {}", unit.as_str()),
            None if self.config.service_units.is_empty() => "disabled (not configured)".into(),
            None => "choose a configured system service to restart".into(),
        };
        let reboot = if self.config.reboot_enabled {
            "request a reboot (needs /confirm)"
        } else {
            "disabled (not enabled)"
        };
        let lock = if self.config.lock_user.is_some() {
            "request a lock of the configured desktop"
        } else {
            "disabled (not configured)"
        };
        let app = if self.config.apps.is_empty() {
            "disabled (not configured)"
        } else {
            "start a configured desktop app"
        };
        format!(
            "Hi! arise is watching over {}.\n(＾▽＾)\n\n\
             /status - host and daemon status\n/uptime - OS uptime\n\
             /restart_service - {service}\n/lock - {lock}\n/app - {app}\n/restart - {reboot}\n\
             /confirm CODE - confirm a pending reboot\n/cancel - cancel a pending reboot\n/help - show this list\n\n\
             Ready when you are.",
            self.config.host_label
        )
    }

    async fn status(&self, now_unix: i64) -> String {
        let mut lines = vec![
            format!("Host: {}", self.config.host_label),
            format!(
                "Daemon: arise {VERSION}, uptime {}",
                fmt_duration(self.started.elapsed())
            ),
        ];
        match self.ops.os_uptime().await {
            Ok(up) => {
                lines.push(format!("OS uptime: {}", fmt_duration(up)));
                lines.push(format!(
                    "Boot time: {}",
                    fmt_utc(now_unix - up.as_secs() as i64)
                ));
            }
            Err(_) => lines.extend([
                "OS uptime: unavailable".into(),
                "Boot time: unavailable".into(),
            ]),
        }
        for unit in self.config.restart_units() {
            let state = self
                .ops
                .service_state(unit)
                .await
                .unwrap_or_else(|_| "unavailable".into());
            lines.push(format!("Service {}: {state}", unit.as_str()));
        }
        let lock = if self.config.lock_user.is_some() {
            "enabled"
        } else {
            "disabled"
        };
        lines.push(format!("Desktop lock: {lock}"));
        lines.join("\n")
    }

    async fn lock<T: Transport>(&self, t: &T, update_id: i64) {
        let (outcome, text) = if self.config.lock_user.is_none() {
            ("disabled", "Desktop lock is disabled on this host.")
        } else {
            match self.ops.run_mutation(&ops::lock_argv()).await {
                Ok(()) => ("requested", "Desktop lock requested."),
                Err(OpError::TimedOut) => (
                    "timeout",
                    "Desktop lock timed out; it may still have been requested.",
                ),
                Err(_) => ("failed", "Could not request desktop lock."),
            }
        };
        self.send(t, "lock", update_id, outcome, text).await;
    }

    async fn app_menu<T: Transport>(&mut self, t: &T, update_id: i64) {
        if self.config.apps.is_empty() {
            return self
                .send(
                    t,
                    "app",
                    update_id,
                    "disabled",
                    "Desktop app launching is disabled on this host.",
                )
                .await;
        }
        self.app_menu = None;
        self.app_menu = self
            .send_menu(
                t,
                update_id,
                "app",
                "Send the app you want to start",
                self.config.apps.iter().map(|app| app.label.as_str()),
            )
            .await;
    }

    async fn send_menu<'a, T: Transport>(
        &self,
        t: &T,
        update_id: i64,
        action: &str,
        prompt: &str,
        labels: impl Iterator<Item = &'a str>,
    ) -> Option<Menu> {
        let buttons: Vec<_> = labels
            .map(|label| Button {
                text: label.to_owned(),
                callback_data: format!("{:032x}", OsRng.gen::<u128>()),
            })
            .collect();
        let (user_id, chat_id) = (self.config.allowed_user_id, self.config.allowed_chat_id);
        match t.send_menu(chat_id, prompt, &buttons).await {
            Ok(message_id) => {
                let menu = Menu {
                    message_id,
                    selections: buttons
                        .into_iter()
                        .map(|button| Selection {
                            token: button.callback_data,
                            used: false,
                        })
                        .collect(),
                    expires_at: Instant::now() + MENU_TTL,
                };
                info!(
                    action,
                    update_id,
                    user_id,
                    chat_id,
                    outcome = "prompted",
                    "handled"
                );
                Some(menu)
            }
            Err(error) => {
                warn!(action, update_id, user_id, chat_id, ?error, "menu not sent");
                None
            }
        }
    }

    async fn menu_callback<T: Transport>(
        &mut self,
        t: &T,
        update_id: i64,
        cb: &Callback,
        now: i64,
    ) {
        let (user_id, chat_id) = (self.config.allowed_user_id, self.config.allowed_chat_id);
        let Some(message) = &cb.message else { return };
        if cb.from.is_bot
            || cb.from.id != user_id
            || message.chat.id != chat_id
            || message.chat.kind != "private"
        {
            return;
        }
        let matches = |menu: &Menu| menu.message_id == message.message_id;
        let (menu, action, kind, requesting) =
            if let Some(menu) = self.service_menu.as_mut().filter(|menu| matches(menu)) {
                (
                    Some(menu),
                    "restart_service",
                    "service",
                    "Requesting service restart…",
                )
            } else {
                (
                    self.app_menu.as_mut().filter(|menu| matches(menu)),
                    "app",
                    "app",
                    "Requesting app launch…",
                )
            };
        let selected = (|| {
            let menu = menu.ok_or_else(|| {
                "This menu is no longer active. Send /app or /restart_service.".to_owned()
            })?;
            if Instant::now() >= menu.expires_at {
                return Err(format!("This {kind} menu has expired. Send /{action}."));
            }
            if !message.fresh(now) {
                return Err(format!(
                    "This {kind} menu is no longer active. Send /{action}."
                ));
            }
            let (index, selection) = menu
                .selections
                .iter_mut()
                .enumerate()
                .find(|(_, selection)| cb.data.as_deref() == Some(selection.token.as_str()))
                .ok_or_else(|| format!("This {kind} button is invalid. Send /{action}."))?;
            if selection.used {
                return Err(format!("This {kind} button has already been used."));
            }
            selection.used = true;
            Ok(index)
        })();
        let index = match selected {
            Ok(index) => index,
            Err(text) => {
                let _ = t.answer_callback(&cb.id, &text).await;
                return;
            }
        };
        if let Err(error) = t.answer_callback(&cb.id, requesting).await {
            warn!(
                action,
                update_id,
                user_id,
                chat_id,
                ?error,
                "callback not acknowledged"
            );
        }
        if action == "restart_service" {
            return self
                .restart_unit(t, update_id, &self.config.service_units[index])
                .await;
        }
        self.launch_app(t, update_id, index).await;
    }

    async fn launch_app<T: Transport>(&self, t: &T, update_id: i64, index: usize) {
        let argv = ops::app_argv(&self.config.apps[index].desktop_id);
        let (outcome, text) = match self.ops.run_mutation(&argv).await {
            Ok(()) => ("requested", "App launch requested."),
            Err(OpError::TimedOut) => (
                "timeout",
                "App launch timed out; it may still have been requested.",
            ),
            Err(_) => ("failed", "Could not request app launch."),
        };
        self.send(t, "app", update_id, outcome, text).await;
    }

    async fn restart_service<T: Transport>(&mut self, t: &T, update_id: i64) {
        if let Some(unit) = &self.config.service_unit {
            self.restart_unit(t, update_id, unit).await;
        } else if self.config.service_units.is_empty() {
            self.send(
                t,
                "restart_service",
                update_id,
                "disabled",
                "Service restart is disabled on this host.",
            )
            .await;
        } else {
            self.service_menu = None;
            self.service_menu = self
                .send_menu(
                    t,
                    update_id,
                    "restart_service",
                    "Choose the service you want to restart",
                    self.config.service_units.iter().map(ServiceUnit::as_str),
                )
                .await;
        }
    }

    async fn restart_unit<T: Transport>(&self, t: &T, update_id: i64, unit: &ServiceUnit) {
        let name = unit.as_str();
        let (outcome, text) = match self.ops.run_mutation(&ops::restart_argv(unit)).await {
            Ok(()) => ("restarted", format!("Restarted {name}.")),
            Err(OpError::TimedOut) => (
                "timeout",
                format!("Restart of {name} timed out; it may still have been applied."),
            ),
            Err(_) => ("failed", format!("Restart of {name} failed.")),
        };
        self.send(t, "restart_service", update_id, outcome, &text)
            .await;
    }

    async fn request_reboot<T: Transport>(&mut self, t: &T, update_id: i64) {
        if !self.config.reboot_enabled {
            return self
                .send(
                    t,
                    "restart",
                    update_id,
                    "disabled",
                    "Reboot is disabled on this host.",
                )
                .await;
        }
        self.pending = None; // A new request invalidates the previous code.
        let code = new_code();
        let ttl = self.config.confirmation_ttl;
        let prompt = format!(
            "Reboot requested for {}. Expires in {} seconds.\nTo confirm, send: /confirm {code}\n\
             Take a moment to check before confirming.",
            self.config.host_label,
            ttl.as_secs()
        );
        // Activate only once Telegram has accepted the prompt.
        if self
            .send_checked(t, "restart", update_id, "prompted", &prompt)
            .await
        {
            self.pending = Some(PendingReboot {
                code,
                user_id: self.config.allowed_user_id,
                chat_id: self.config.allowed_chat_id,
                expires_at: Instant::now() + ttl,
            });
        }
    }

    async fn confirm<T: Transport>(&mut self, t: &T, update_id: i64, code: &str) {
        self.expire_pending();
        let (user_id, chat_id) = (self.config.allowed_user_id, self.config.allowed_chat_id);
        let matches = match &self.pending {
            None => {
                return self
                    .send(
                        t,
                        "confirm",
                        update_id,
                        "no_pending",
                        "There’s no active reboot request.",
                    )
                    .await
            }
            Some(p) => p.user_id == user_id && p.chat_id == chat_id && codes_equal(&p.code, code),
        };
        if !matches {
            if self.failures.allow() {
                warn!(
                    action = "confirm",
                    update_id,
                    user_id,
                    chat_id,
                    outcome = "mismatch",
                    "confirmation failed"
                );
            }
            return self
                .send(
                    t,
                    "confirm",
                    update_id,
                    "mismatch",
                    "That code doesn’t match; the request is still pending.",
                )
                .await;
        }
        self.pending = None; // Consume before any side effect.
        let notice = format!(
            "Confirmed. Requesting reboot of {}.",
            self.config.host_label
        );
        self.send(t, "confirm", update_id, "accepted", &notice)
            .await;
        match self.ops.run_mutation(&ops::reboot_argv()).await {
            Ok(()) => info!(
                action = "reboot",
                update_id,
                user_id,
                chat_id,
                outcome = "requested",
                "reboot requested"
            ),
            Err(OpError::TimedOut) => {
                let text =
                    "Reboot command timed out; it may have been accepted. Check /status later.";
                self.send(t, "reboot", update_id, "timeout", text).await;
            }
            Err(_) => {
                self.send(t, "reboot", update_id, "failed", "Reboot request failed.")
                    .await
            }
        }
    }

    fn expire_pending(&mut self) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| Instant::now() >= p.expires_at)
        {
            self.pending = None;
        }
    }

    async fn send<T: Transport>(
        &self,
        t: &T,
        action: &'static str,
        update_id: i64,
        outcome: &'static str,
        text: &str,
    ) {
        self.send_checked(t, action, update_id, outcome, text).await;
    }

    /// Sends a bounded plain-text reply and logs the sanitized outcome. Returns whether Telegram accepted it.
    async fn send_checked<T: Transport>(
        &self,
        t: &T,
        action: &'static str,
        update_id: i64,
        outcome: &'static str,
        text: &str,
    ) -> bool {
        let (user_id, chat_id) = (self.config.allowed_user_id, self.config.allowed_chat_id);
        match t.send_message(chat_id, &bounded(text)).await {
            Ok(()) => {
                info!(action, update_id, user_id, chat_id, outcome, "handled");
                true
            }
            Err(e) => {
                warn!(action, update_id, user_id, chat_id, outcome, reply_error = ?e, "reply not sent");
                false
            }
        }
    }
}

/// Caps repeated failure logs at a fixed count per window.
#[derive(Default)]
struct FailureLog {
    window_start: Option<Instant>,
    count: u32,
}

impl FailureLog {
    fn allow(&mut self) -> bool {
        let now = Instant::now();
        let window_over = match self.window_start {
            Some(start) => now.duration_since(start) >= FAILURE_LOG_WINDOW,
            None => true,
        };
        if window_over {
            if self.count > FAILURE_LOGS_PER_WINDOW {
                warn!(
                    suppressed = self.count - FAILURE_LOGS_PER_WINDOW,
                    "suppressed repeated failure logs"
                );
            }
            self.window_start = Some(now);
            self.count = 0;
        }
        self.count = self.count.saturating_add(1);
        self.count <= FAILURE_LOGS_PER_WINDOW
    }
}

fn new_code() -> String {
    (0..CODE_LEN)
        .map(|_| CODE_ALPHABET[OsRng.gen_range(0..CODE_ALPHABET.len())] as char)
        .collect()
}

/// Case-insensitive comparison without an early exit on the first differing byte.
fn codes_equal(expected: &str, given: &str) -> bool {
    expected.len() == given.len()
        && expected
            .bytes()
            .zip(given.bytes())
            .fold(0u8, |acc, (a, b)| {
                acc | (a.to_ascii_uppercase() ^ b.to_ascii_uppercase())
            })
            == 0
}

fn bounded(text: &str) -> String {
    if text.chars().count() <= MAX_REPLY_CHARS {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(MAX_REPLY_CHARS - 1).collect();
    cut.push('…');
    cut
}

fn fmt_duration(d: Duration) -> String {
    let s = d.as_secs();
    let (days, hours, mins, secs) = (s / 86_400, s / 3_600 % 24, s / 60 % 60, s % 60);
    match (days, hours) {
        (0, 0) => format!("{mins}m {secs}s"),
        (0, _) => format!("{hours}h {mins}m {secs}s"),
        _ => format!("{days}d {hours}h {mins}m"),
    }
}

/// Unix seconds to `YYYY-MM-DD HH:MM:SS UTC` (Howard Hinnant's civil-from-days).
fn fmt_utc(unix: i64) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fakes::{FakeOps, FakeTelegram},
        telegram::{self, ApiError, Backoff, Cursor},
    };
    use serde_json::{json, Value};

    const USER: i64 = 1001;
    const CHAT: i64 = 1001;
    const NOW: i64 = 1_700_000_000;

    fn dispatcher(extra: &str) -> Dispatcher<FakeOps> {
        let toml = format!(
            "host_label = \"lab-01\"\nallowed_user_id = {USER}\nallowed_chat_id = {CHAT}\n{extra}"
        );
        Dispatcher::new(
            Config::parse(&toml).unwrap(),
            "arise_bot".into(),
            FakeOps::default(),
        )
    }

    fn message(text: &str, patch: Value) -> Value {
        let mut m = json!({
            "date": NOW,
            "chat": { "id": CHAT, "type": "private" },
            "from": { "id": USER, "is_bot": false },
            "text": text,
        });
        for (k, v) in patch.as_object().unwrap() {
            m[k] = v.clone();
        }
        m
    }

    fn update(id: i64, message: Value) -> Update {
        Update::from_value(json!({ "update_id": id, "message": message })).unwrap()
    }

    /// Handles one authorized message and returns the replies it produced.
    async fn say(d: &mut Dispatcher<FakeOps>, t: &FakeTelegram, text: &str) -> String {
        let before = t.sent().len();
        d.handle(t, &update(1, message(text, json!({}))), NOW).await;
        t.sent()[before..].join("\n")
    }

    fn code_from(prompt: &str) -> String {
        prompt
            .lines()
            .find_map(|line| line.strip_prefix("To confirm, send: /confirm "))
            .unwrap()
            .to_owned()
    }

    #[test]
    fn parses_aliases_arity_and_bot_suffix() {
        let p = |s| parse(s, "arise_bot");
        assert_eq!(p("/start"), Parsed::Command(Command::Help));
        assert_eq!(p("/help@Arise_Bot"), Parsed::Command(Command::Help));
        assert_eq!(
            p("/restart-service"),
            Parsed::Command(Command::RestartService)
        );
        assert_eq!(
            p("/restart_service"),
            Parsed::Command(Command::RestartService)
        );
        assert_eq!(
            p("/confirm AB12"),
            Parsed::Command(Command::Confirm("AB12".into()))
        );
        assert_eq!(p("/confirm"), Parsed::Usage("/confirm CODE"));
        assert_eq!(p("/confirm a b"), Parsed::Usage("/confirm CODE"));
        assert_eq!(p("/status now"), Parsed::Usage("/status"));
        assert_eq!(p("/status@other_bot"), Parsed::OtherBot);
        assert_eq!(p("/reboot"), Parsed::Unknown);
        assert_eq!(p("hello"), Parsed::Unknown);
        assert_eq!(p(""), Parsed::Unknown);
    }

    #[tokio::test]
    async fn drops_unauthorized_and_non_original_messages() {
        let mut d = dispatcher("reboot_enabled = true");
        let t = FakeTelegram::default();
        for patch in [
            json!({ "from": { "id": 999, "is_bot": false } }),
            json!({ "chat": { "id": 999, "type": "private" } }),
            json!({ "chat": { "id": CHAT, "type": "group" } }),
            json!({ "from": { "id": USER, "is_bot": true } }),
            json!({ "from": null }),
            json!({ "forward_origin": { "type": "user" } }),
            json!({ "forward_date": NOW }),
            json!({ "edit_date": NOW }),
            json!({ "sender_chat": { "id": CHAT } }),
            json!({ "date": NOW - 121 }),
            json!({ "date": NOW + 31 }),
            json!({ "date": i64::MIN }),
            json!({ "date": i64::MAX }),
            json!({ "text": null }),
        ] {
            d.handle(&t, &update(1, message("/restart", patch.clone())), NOW)
                .await;
            assert!(t.sent().is_empty(), "replied to {patch}");
        }
        let edited = Update::from_value(
            json!({ "update_id": 2, "edited_message": message("/status", json!({})) }),
        );
        d.handle(&t, &edited.unwrap(), NOW).await;
        d.handle(&t, &update(3, message("/status@other_bot", json!({}))), NOW)
            .await;
        assert!(t.sent().is_empty());
        assert!(d.pending.is_none());

        for date in [NOW - 120, NOW + 30] {
            d.handle(
                &t,
                &update(4, message("/uptime", json!({ "date": date }))),
                NOW,
            )
            .await;
        }
        assert_eq!(t.sent().len(), 2);
    }

    #[tokio::test]
    async fn help_status_uptime_and_usage() {
        let mut d = dispatcher("service_unit = \"xrdp.service\"");
        let t = FakeTelegram::default();
        let help = say(&mut d, &t, "/help").await;
        assert!(
            help.contains("/restart_service - restart xrdp.service")
                && help.contains("/restart - disabled")
                && help.contains("Hi! arise is watching over lab-01.\n(＾▽＾)")
        );
        let status = say(&mut d, &t, "/status").await;
        for want in [
            "Host: lab-01",
            "Daemon: arise ",
            "OS uptime: 1h 0m 0s",
            "Boot time: 2023-11-14 21:13:20 UTC",
            "Service xrdp.service: active (running)",
        ] {
            assert!(status.contains(want), "missing {want} in {status}");
        }
        assert_eq!(say(&mut d, &t, "/uptime").await, "OS uptime: 1h 0m 0s");
        assert_eq!(say(&mut d, &t, "/uptime now").await, "Please try: /uptime");
        assert_eq!(
            say(&mut d, &t, "hi").await,
            "Hmm, I didn’t recognize that command. Send /help and I’ll show you around."
        );

        d.ops.uptime = Err(OpError::Unavailable);
        d.ops.service_state = Err(OpError::Unavailable);
        let unavailable = say(&mut d, &t, "/status").await;
        for want in [
            "OS uptime: unavailable",
            "Boot time: unavailable",
            "Service xrdp.service: unavailable",
        ] {
            assert!(
                unavailable.contains(want),
                "missing {want} in {unavailable}"
            );
        }
        assert_eq!(
            say(&mut d, &t, "/uptime").await,
            "OS uptime is unavailable (cannot read /proc/uptime)."
        );
    }

    #[tokio::test]
    async fn disabled_actions_never_execute() {
        let mut d = dispatcher("");
        let t = FakeTelegram::default();
        assert!(say(&mut d, &t, "/restart_service")
            .await
            .contains("disabled"));
        assert!(say(&mut d, &t, "/restart").await.contains("disabled"));
        assert_eq!(
            say(&mut d, &t, "/confirm ABCDEFGH").await,
            "There’s no active reboot request."
        );
        assert!(d.ops.mutations().is_empty());
    }

    #[tokio::test]
    async fn lock_requires_fresh_authorized_text_and_uses_fixed_argv() {
        let t = FakeTelegram::default();
        let mut d = dispatcher("");
        assert!(say(&mut d, &t, "/lock").await.contains("disabled"));
        assert!(d.ops.mutations().is_empty());

        let mut d = dispatcher("lock_user = 'desktop'");
        assert!(say(&mut d, &t, "/status")
            .await
            .contains("Desktop lock: enabled"));
        for patch in [
            json!({"date": NOW - 121}),
            json!({"from": {"id": USER + 1, "is_bot": false}}),
            json!({"chat": {"id": CHAT + 1, "type": "private"}}),
        ] {
            let before = t.sent();
            d.handle(&t, &update(1, message("/lock", patch)), NOW).await;
            assert_eq!(t.sent(), before);
        }
        assert!(say(&mut d, &t, "/lock someone").await.contains("/lock"));
        assert!(say(&mut d, &t, "/lock@another_bot").await.is_empty());
        assert!(d.ops.mutations().is_empty());
        assert_eq!(
            say(&mut d, &t, "/lock@Arise_Bot").await,
            "Desktop lock requested."
        );
        d.ops.mutation_result = Err(OpError::Failed);
        assert_eq!(
            say(&mut d, &t, "/lock").await,
            "Could not request desktop lock."
        );
        let argv = [
            "/usr/bin/sudo",
            "-n",
            "--",
            "/usr/local/bin/arise",
            "--lock-session",
        ];
        assert_eq!(d.ops.mutations(), [argv, argv]);
    }

    #[tokio::test(start_paused = true)]
    async fn app_buttons_are_single_use_until_the_latest_menus_original_deadline() {
        let t = FakeTelegram::default();
        let mut d = dispatcher(
            "app_user = 'desktop'\n\
             [[apps]]\nlabel = 'Zen'\ndesktop_id = 'zen.desktop'\n\
             [[apps]]\nlabel = 'GoLand'\ndesktop_id = 'goland.desktop'\n\
             [[apps]]\nlabel = 'Terminal'\ndesktop_id = 'terminal.desktop'\n",
        );
        assert_eq!(
            say(&mut d, &t, "/app").await,
            "Send the app you want to start"
        );
        say(&mut d, &t, "/app").await;
        let menus = t.menus.lock().unwrap().clone();
        let (old, current) = (&menus[0][0].callback_data, &menus[1][0].callback_data);
        assert_eq!(menus[1][0].text, "Zen");
        let click = |id, user, chat, kind, message_id, date, data: &str| {
            Update::from_value(json!({"update_id": id, "callback_query": {
                "id": "test-callback", "from": {"id": user, "is_bot": false}, "data": data,
                "message": {"message_id": message_id, "date": date, "chat": {"id": chat, "type": kind}},
            }})).unwrap()
        };
        for u in [
            click(2, USER + 1, CHAT, "private", 2, NOW, current),
            click(3, USER, CHAT + 1, "private", 2, NOW, current),
            click(4, USER, CHAT, "group", 2, NOW, current),
        ] {
            d.handle(&t, &u, NOW).await;
        }
        assert!(t.answers.lock().unwrap().is_empty());
        for u in [
            click(5, USER, CHAT, "private", 1, NOW, current),
            click(6, USER, CHAT, "private", 2, NOW, old),
            click(7, USER, CHAT, "private", 2, NOW - 121, current),
            click(8, USER, CHAT, "private", 2, NOW, "zen.desktop"),
        ] {
            d.handle(&t, &u, NOW).await;
        }
        assert_eq!(t.answers.lock().unwrap().len(), 4);
        assert!(d.ops.mutations().is_empty());
        tokio::time::advance(MENU_TTL - Duration::from_secs(1)).await;
        let callback = |id| click(id, USER, CHAT, "private", 2, NOW, current);
        t.push(Ok(vec![callback(9), callback(9), callback(10)]));
        let updates = telegram::poll(&t, &mut Cursor::default(), &mut Backoff::default())
            .await
            .unwrap();
        for u in updates {
            d.handle(&t, &u, NOW).await;
        }
        assert_eq!(
            &t.answers.lock().unwrap()[4..],
            [
                "Requesting app launch…",
                "This app button has already been used."
            ]
        );
        let second = &menus[1][1].callback_data;
        d.handle(&t, &click(11, USER, CHAT, "private", 2, NOW, second), NOW)
            .await;
        assert_eq!(
            d.ops.mutations(),
            [
                [
                    "/usr/bin/sudo",
                    "-n",
                    "--",
                    "/usr/local/bin/arise",
                    "--launch-app",
                    "zen.desktop"
                ],
                [
                    "/usr/bin/sudo",
                    "-n",
                    "--",
                    "/usr/local/bin/arise",
                    "--launch-app",
                    "goland.desktop"
                ]
            ]
        );

        let unused = &menus[1][2].callback_data;
        tokio::time::advance(Duration::from_secs(1)).await;
        d.handle(&t, &click(12, USER, CHAT, "private", 2, NOW, unused), NOW)
            .await;
        assert_eq!(d.ops.mutations().len(), 2);
        assert_eq!(
            &t.answers.lock().unwrap()[6..],
            [
                "Requesting app launch…",
                "This app menu has expired. Send /app."
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn restart_menu_and_app_menu_are_independent() {
        let t = FakeTelegram::default();
        let mut d = dispatcher(
            "service_units = ['remote.service', 'worker@fallback.service']\n\
             app_user = 'desktop'\n[[apps]]\nlabel = 'Zen'\ndesktop_id = 'zen.desktop'",
        );
        assert!(say(&mut d, &t, "/help")
            .await
            .contains("choose a configured"));
        let status = say(&mut d, &t, "/status").await;
        assert!(status.contains("Service remote.service: active"));
        assert!(status.contains("Service worker@fallback.service: active"));
        say(&mut d, &t, "/restart-service").await;
        say(&mut d, &t, "/app").await;
        say(&mut d, &t, "/restart_service").await;
        assert!(d.ops.mutations().is_empty());
        let menus = t.menus.lock().unwrap().clone();
        assert_eq!(menus[2][1].text, "worker@fallback.service");
        assert_ne!(menus[2][1].callback_data, menus[2][1].text);
        let click = |user, chat, kind, message_id, data: &str| {
            Update::from_value(json!({"update_id": 1, "callback_query": {
                "id": "test-callback", "from": {"id": user, "is_bot": false}, "data": data,
                "message": {"message_id": message_id, "date": NOW, "chat": {"id": chat, "type": kind}},
            }})).unwrap()
        };
        let service = &menus[2][1].callback_data;
        for u in [
            click(USER + 1, CHAT, "private", 3, service),
            click(USER, CHAT + 1, "private", 3, service),
            click(USER, CHAT, "group", 3, service),
        ] {
            d.handle(&t, &u, NOW).await;
        }
        assert!(t.answers.lock().unwrap().is_empty());
        for u in [
            click(USER, CHAT, "private", 1, &menus[0][1].callback_data),
            click(USER, CHAT, "private", 3, &menus[1][0].callback_data),
            click(USER, CHAT, "private", 3, "remote.service"),
        ] {
            d.handle(&t, &u, NOW).await;
        }
        assert_eq!(t.answers.lock().unwrap().len(), 3);
        assert!(d.ops.mutations().is_empty());
        d.handle(
            &t,
            &click(USER, CHAT, "private", 2, &menus[1][0].callback_data),
            NOW,
        )
        .await;
        tokio::time::advance(MENU_TTL - Duration::from_secs(1)).await;
        d.ops.mutation_result = Err(OpError::TimedOut);
        for _ in 0..2 {
            d.handle(&t, &click(USER, CHAT, "private", 3, service), NOW)
                .await;
        }
        tokio::time::advance(Duration::from_secs(1)).await;
        d.handle(
            &t,
            &click(USER, CHAT, "private", 3, &menus[2][0].callback_data),
            NOW,
        )
        .await;
        assert_eq!(
            d.ops.mutations(),
            [
                ops::app_argv("zen.desktop"),
                ops::restart_argv(&ServiceUnit::parse("worker@fallback.service").unwrap())
            ]
        );

        let mut single = dispatcher("service_units = ['remote.service']");
        say(&mut single, &t, "/restart_service").await;
        assert_eq!(t.menus.lock().unwrap()[3].len(), 1);
        assert!(single.ops.mutations().is_empty());
    }

    #[tokio::test]
    async fn restart_service_runs_exact_argv_once_per_request() {
        let mut d = dispatcher("service_unit = \"xrdp.service\"");
        let t = FakeTelegram::default();
        assert_eq!(
            say(&mut d, &t, "/restart-service").await,
            "Restarted xrdp.service."
        );
        d.ops.mutation_result = Err(OpError::TimedOut);
        assert!(say(&mut d, &t, "/restart_service")
            .await
            .contains("timed out"));
        d.ops.mutation_result = Err(OpError::Failed);
        assert_eq!(
            say(&mut d, &t, "/restart_service").await,
            "Restart of xrdp.service failed."
        );
        let argv = ops::restart_argv(&crate::config::ServiceUnit::parse("xrdp.service").unwrap());
        assert_eq!(
            argv,
            [
                "/usr/bin/sudo",
                "-n",
                "--",
                "/usr/bin/systemctl",
                "restart",
                "--",
                "xrdp.service"
            ]
        );
        assert_eq!(d.ops.mutations(), vec![argv.clone(), argv.clone(), argv]);
    }

    #[tokio::test]
    async fn reboot_confirmation_matching_and_reuse() {
        let mut d = dispatcher("reboot_enabled = true");
        let t = FakeTelegram::default();
        let prompt = say(&mut d, &t, "/restart").await;
        assert!(prompt.contains("lab-01") && prompt.contains("Expires in 60 seconds"));
        let code = code_from(&prompt);
        assert_eq!(code.len(), CODE_LEN);

        let wrong = say(&mut d, &t, "/confirm WRONG000").await;
        assert!(wrong.contains("doesn’t match") && !wrong.contains(&code));
        assert!(d.ops.mutations().is_empty());

        let ok = say(&mut d, &t, &format!("/confirm {}", code.to_lowercase())).await;
        assert!(ok.contains("Requesting reboot of lab-01") && !ok.contains(&code));
        assert_eq!(d.ops.mutations(), vec![ops::reboot_argv()]);
        assert_eq!(
            ops::reboot_argv(),
            ["/usr/bin/sudo", "-n", "--", "/usr/bin/systemctl", "reboot"]
        );

        assert_eq!(
            say(&mut d, &t, &format!("/confirm {code}")).await,
            "There’s no active reboot request."
        );
        assert_eq!(d.ops.mutations().len(), 1);
    }

    #[tokio::test]
    async fn replacement_and_cancel_invalidate_codes() {
        let mut d = dispatcher("reboot_enabled = true");
        let t = FakeTelegram::default();
        let first = code_from(&say(&mut d, &t, "/restart").await);
        let second = code_from(&say(&mut d, &t, "/restart").await);
        if first != second {
            assert!(say(&mut d, &t, &format!("/confirm {first}"))
                .await
                .contains("doesn’t match"));
        }
        assert_eq!(
            say(&mut d, &t, "/cancel").await,
            "Reboot request cancelled."
        );
        assert_eq!(
            say(&mut d, &t, &format!("/confirm {second}")).await,
            "There’s no active reboot request."
        );
        assert_eq!(
            say(&mut d, &t, "/cancel").await,
            "There’s no active reboot request."
        );
        assert!(d.ops.mutations().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn expired_request_cannot_be_confirmed() {
        let mut d = dispatcher("reboot_enabled = true\nconfirmation_ttl_secs = 15");
        let t = FakeTelegram::default();
        let code = code_from(&say(&mut d, &t, "/restart").await);
        tokio::time::advance(Duration::from_secs(15)).await;
        assert_eq!(
            say(&mut d, &t, &format!("/confirm {code}")).await,
            "There’s no active reboot request."
        );
        assert!(d.ops.mutations().is_empty());
    }

    #[tokio::test]
    async fn prompt_send_failure_leaves_no_request() {
        let mut d = dispatcher("reboot_enabled = true");
        let t = FakeTelegram::default();
        t.set_fail_sends(true);
        say(&mut d, &t, "/restart").await;
        t.set_fail_sends(false);
        assert!(d.pending.is_none());
        assert_eq!(
            say(&mut d, &t, "/confirm ABCDEFGH").await,
            "There’s no active reboot request."
        );
    }

    #[tokio::test]
    async fn reboot_runs_once_on_failure_timeout_or_failed_reply() {
        for (result, fail_reply, expect) in [
            (Err(OpError::Failed), false, "Reboot request failed."),
            (Err(OpError::TimedOut), false, "may have been accepted"),
            (Ok(()), true, ""),
        ] {
            let mut d = dispatcher("reboot_enabled = true");
            d.ops.mutation_result = result;
            let t = FakeTelegram::default();
            let code = code_from(&say(&mut d, &t, "/restart").await);
            t.set_fail_sends(fail_reply);
            let reply = say(&mut d, &t, &format!("/confirm {code}")).await;
            t.set_fail_sends(false);
            assert!(reply.contains(expect), "{reply}");
            assert_eq!(d.ops.mutations(), vec![ops::reboot_argv()]);
            assert_eq!(
                say(&mut d, &t, &format!("/confirm {code}")).await,
                "There’s no active reboot request."
            );
            assert_eq!(d.ops.mutations().len(), 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn full_poll_to_dispatch_flow() {
        let t = FakeTelegram::default();
        let status = |id| update(id, message("/status", json!({})));
        // Startup drain: queued requests from downtime are discarded, never executed.
        t.push(Ok(vec![
            update(1, message("/restart_service", json!({}))),
            status(2),
        ]));
        t.push(Ok(vec![]));
        // Live polling: a transient error, then a batch with a duplicate and an intruder.
        t.push(Err(ApiError::Transient("transport")));
        let intruder = update(
            5,
            message(
                "/restart_service",
                json!({ "from": { "id": 7, "is_bot": false } }),
            ),
        );
        t.push(Ok(vec![status(4), intruder, status(3), status(3)]));
        t.push(Ok(vec![]));

        let mut d = dispatcher("service_unit = \"xrdp.service\"");
        let (mut cursor, mut backoff) = (Cursor::default(), Backoff::default());
        assert_eq!(
            telegram::bot_username(&t, &mut backoff).await.unwrap(),
            "arise_bot"
        );
        assert_eq!(
            telegram::drain(&t, &mut cursor, &mut backoff)
                .await
                .unwrap(),
            2
        );
        for _ in 0..3 {
            for u in telegram::poll(&t, &mut cursor, &mut backoff).await.unwrap() {
                d.handle(&t, &u, NOW).await;
            }
        }
        assert_eq!(t.sent().len(), 2, "one reply per unique authorized update");
        assert!(d.ops.mutations().is_empty());
        let offsets: Vec<_> = t.calls().into_iter().map(|(o, _)| o).collect();
        assert_eq!(offsets, [None, Some(3), None, None, Some(6)]);
    }

    #[test]
    fn formatting_helpers() {
        assert_eq!(fmt_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(fmt_utc(NOW), "2023-11-14 22:13:20 UTC");
        assert_eq!(fmt_duration(Duration::from_secs(90_061)), "1d 1h 1m");
        assert_eq!(bounded(&"x".repeat(5_000)).chars().count(), MAX_REPLY_CHARS);
        assert!(codes_equal("ABCD2345", "abcd2345") && !codes_equal("ABCD2345", "ABCD234"));
        assert!(new_code().bytes().all(|b| CODE_ALPHABET.contains(&b)));
    }
}
