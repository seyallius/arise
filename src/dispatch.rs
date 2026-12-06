//! Authorization first, then command parsing, replies, and the single pending reboot.

use crate::{
    config::{Config, ServiceUnit},
    ops::{self, HostOps, OpError},
    telegram::{Button, Callback, Transport, Update},
};
use rand::{rngs::OsRng, Rng};
use std::{future::Future, time::Duration};
use tokio::time::Instant;
use tracing::{info, warn};

mod menu;
mod text;

use menu::Menu;
use text::{bounded, fmt_duration, fmt_utc, loader_frame};

const VERSION: &str = env!("CARGO_PKG_VERSION");
// Fits ten maximum-length unit names and their bounded states in /status.
const MAX_REPLY_CHARS: usize = 3_600;
const CODE_LEN: usize = 8;
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const FAILURE_LOG_WINDOW: Duration = Duration::from_secs(60);
const FAILURE_LOGS_PER_WINDOW: u32 = 10;
const MENU_TTL: Duration = Duration::from_secs(60);
// One edit per second stays within Telegram's per-chat limit.
const LOADER_TICK: Duration = Duration::from_secs(1);
const LOADER_CELLS: usize = 10;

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
            Some(unit) => format!("restart `{}`", unit.as_str()),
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
            "Hi! arise is watching over `{}`.\n(＾▽＾)\n\n\
             /status - host and daemon status\n/uptime - OS uptime\n\
             /restart_service - {service}\n/lock - {lock}\n/app - {app}\n/restart - {reboot}\n\
             /confirm CODE - confirm a pending reboot\n/cancel - cancel a pending reboot\n/help - show this list\n\n\
             Ready when you are.",
            self.config.host_label
        )
    }

    async fn status(&self, now_unix: i64) -> String {
        let mut lines = vec![
            format!("Host: `{}`", self.config.host_label),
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
            lines.push(format!("Service `{}`: {state}", unit.as_str()));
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
        if self.config.lock_user.is_none() {
            let text = "Desktop lock is disabled on this host.";
            return self.send(t, "lock", update_id, "disabled", text).await;
        }
        let work = async {
            match self.ops.run_mutation(&ops::lock_argv()).await {
                Ok(()) => ("requested", "Desktop lock requested.".to_owned()),
                Err(OpError::TimedOut) => (
                    "timeout",
                    "Desktop lock timed out; it may still have been requested.".to_owned(),
                ),
                Err(_) => ("failed", "Could not request desktop lock.".to_owned()),
            }
        };
        self.reply_with_progress(t, "lock", update_id, "Locking the desktop…", work)
            .await;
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
        let work = async {
            match self.ops.run_mutation(&ops::restart_argv(unit)).await {
                Ok(()) => ("restarted", format!("Restarted `{name}`.")),
                Err(OpError::TimedOut) => (
                    "timeout",
                    format!("Restart of `{name}` timed out; it may still have been applied."),
                ),
                Err(_) => ("failed", format!("Restart of `{name}` failed.")),
            }
        };
        let progress = format!("Restarting `{name}`…");
        self.reply_with_progress(t, "restart_service", update_id, &progress, work)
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
            "Reboot requested for `{}`. Expires in {} seconds.\nTo confirm, send: `/confirm {code}`\n\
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
            "Confirmed. Requesting reboot of `{}`.",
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

    /// Shows an animated loader while the work runs, then edits the loader into the result.
    /// Falls back to a new message when there is no loader message or the final edit fails.
    async fn reply_with_progress<T: Transport>(
        &self,
        t: &T,
        action: &'static str,
        update_id: i64,
        progress: &str,
        work: impl Future<Output = (&'static str, String)>,
    ) {
        let (user_id, chat_id) = (self.config.allowed_user_id, self.config.allowed_chat_id);
        let id = t
            .send_message(chat_id, &loader_frame(progress, 0))
            .await
            .ok();
        let (outcome, text) = match id {
            Some(id) => self.animate_loader(t, id, progress, work).await,
            None => work.await,
        };
        if let Some(id) = id {
            if t.edit_message(chat_id, id, &bounded(&text)).await.is_ok() {
                info!(action, update_id, user_id, chat_id, outcome, "handled");
                return;
            }
        }
        self.send(t, action, update_id, outcome, &text).await;
    }

    /// Refills the loader bar every tick until the work finishes.
    /// Loader edit errors are ignored: the loader is cosmetic and the result is still delivered.
    async fn animate_loader<T: Transport, R>(
        &self,
        t: &T,
        message_id: i64,
        progress: &str,
        work: impl Future<Output = R>,
    ) -> R {
        let chat_id = self.config.allowed_chat_id;
        let mut work = std::pin::pin!(work);
        let mut frame = 0;
        loop {
            tokio::select! {
                biased;
                result = &mut work => return result,
                () = tokio::time::sleep(LOADER_TICK) => {
                    frame += 1;
                    let text = loader_frame(progress, frame);
                    let _ = t.edit_message(chat_id, message_id, &text).await;
                }
            }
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
            Ok(_) => {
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

#[cfg(test)]
mod tests;
