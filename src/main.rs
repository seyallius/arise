//! arise: a Linux recovery agent controlled from one private Telegram chat over outbound HTTPS.

// Traits here are used only through generics inside this binary, so Send bounds are not needed.
#![allow(async_fn_in_trait)]

mod app;
mod cli;
mod config;
mod dispatch;
#[cfg(test)]
mod fakes;
mod lock;
mod ops;
mod self_update;
mod telegram;

use config::Config;
use dispatch::Dispatcher;
use ops::{HostOps, LinuxOps};
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};
use telegram::{Backoff, BotToken, Cursor, HttpTransport, InvalidToken, Transport};
use tokio::signal::unix::{signal, SignalKind};
use tracing::{error, info, warn};

const CREDENTIAL_NAME: &str = "telegram_bot_token";
const USAGE: &str = "usage: arise daemon [--config PATH] [--token-file PATH]";

async fn daemon_entry(args: impl Iterator<Item = String>) -> ExitCode {
    tracing_subscriber::fmt()
        .without_time()
        .with_target(false)
        .with_ansi(false)
        .init();
    match run(args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!(error = %e, "arise daemon stopped");
            ExitCode::FAILURE
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let command = args.next();
    let command = command.as_deref();
    let args: Vec<_> = args.collect();
    if let Some(help) = cli::help(command, &args) {
        println!("{help}");
        return ExitCode::SUCCESS;
    }

    let mut args = args.into_iter();
    let result = match command {
        Some("daemon") => return daemon_entry(args).await,
        Some("--check-apply") => cli::check_apply(args),
        Some("--check-switch") => cli::check_switch(args),
        Some(ops::LOCK_HELPER) if args.next().is_none() => lock::run().await,
        Some(ops::APP_HELPER) => match (args.next(), args.next()) {
            (Some(id), None) => app::request(&id).await,
            _ => Err("invalid app request".into()),
        },
        Some(app::SESSION_LAUNCHER) => match (args.next(), args.next(), args.next(), args.next()) {
            (Some(user), Some(session), Some(id), None) => app::launch(&user, &session, &id).await,
            _ => Err("invalid desktop launch".into()),
        },
        _ => cli::run(command, args).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("arise: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: impl Iterator<Item = String>) -> Result<(), String> {
    let args = Args::parse(args)?;
    let config = Config::load(&args.config)?;
    let token = read_token(args.token_file.as_deref())?;
    let transport =
        HttpTransport::new(token, config.telegram_api_url.as_deref()).map_err(String::from)?;
    let mut sigterm =
        signal(SignalKind::terminate()).map_err(|_| "cannot install SIGTERM handler")?;
    tokio::select! {
        result = serve(config, transport, LinuxOps) => result,
        _ = sigterm.recv() => {
            info!("SIGTERM received; exiting");
            Ok(())
        }
        _ = tokio::signal::ctrl_c() => {
            info!("interrupt received; exiting");
            Ok(())
        }
    }
}

/// Resolves the bot name, drains the stale queue, announces readiness, then polls.
async fn serve<T: Transport, O: HostOps>(
    config: Config,
    transport: T,
    ops: O,
) -> Result<(), String> {
    let mut backoff = Backoff::default();
    let username = telegram::bot_username(&transport, &mut backoff)
        .await
        .map_err(invalid_token)?;
    let mut cursor = Cursor::default();
    let dropped = telegram::drain(&transport, &mut cursor, &mut backoff)
        .await
        .map_err(invalid_token)?;
    let ready = format!("`{}`: arise is ready.", config.host_label);
    if transport
        .send_message(config.allowed_chat_id, &ready)
        .await
        .is_err()
    {
        warn!(host = %config.host_label, "could not send startup notification");
    }
    info!(dropped, host = %config.host_label, "startup drain complete; polling");
    let mut dispatcher = Dispatcher::new(config, username, ops);
    loop {
        for update in telegram::poll(&transport, &mut cursor, &mut backoff)
            .await
            .map_err(invalid_token)?
        {
            dispatcher.handle(&transport, &update, unix_now()).await;
        }
    }
}

struct Args {
    config: PathBuf,
    token_file: Option<PathBuf>,
}

impl Args {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut parsed = Self {
            config: config::DEFAULT_CONFIG_PATH.into(),
            token_file: None,
        };
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--config" => parsed.config = args.next().ok_or(USAGE)?.into(),
                "--token-file" => parsed.token_file = Some(args.next().ok_or(USAGE)?.into()),
                // Never echo the argument: it could be a pasted token.
                _ => return Err(format!("unknown argument; {USAGE}")),
            }
        }
        Ok(parsed)
    }
}

/// `--token-file` for foreground development, else the systemd credential.
fn read_token(token_file: Option<&Path>) -> Result<BotToken, String> {
    let path = match (token_file, std::env::var_os("CREDENTIALS_DIRECTORY")) {
        (Some(file), _) => file.to_path_buf(),
        (None, Some(dir)) => PathBuf::from(dir).join(CREDENTIAL_NAME),
        (None, None) => {
            return Err(
                "no token: run under systemd with LoadCredential or pass --token-file".into(),
            )
        }
    };
    let raw = std::fs::read_to_string(&path)
        .map_err(|_| format!("cannot read token file {}", path.display()))?;
    BotToken::new(&raw).map_err(String::from)
}

fn invalid_token(_: InvalidToken) -> String {
    "Telegram rejected the bot token; check or rotate the telegram_bot_token credential".into()
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{fakes::FakeOps, telegram::ApiError};
    use std::cell::Cell;

    struct StartupTelegram {
        step: Cell<u8>,
        fail_send: bool,
        fail_drain: bool,
    }

    impl Transport for &StartupTelegram {
        async fn get_me(&self) -> Result<String, ApiError> {
            assert_eq!(self.step.replace(1), 0);
            Ok("arise_bot".into())
        }

        async fn get_updates(
            &self,
            offset: Option<i64>,
            timeout_secs: u64,
        ) -> Result<Vec<telegram::Update>, ApiError> {
            assert_eq!(offset, None);
            match self.step.get() {
                1 => {
                    assert_eq!(timeout_secs, 0);
                    self.step.set(2);
                    if self.fail_drain {
                        Err(ApiError::Unauthorized)
                    } else {
                        Ok(Vec::new())
                    }
                }
                3 => {
                    assert!(timeout_secs > 0);
                    self.step.set(4);
                    Err(ApiError::Unauthorized)
                }
                step => panic!("unexpected fetch at startup step {step}"),
            }
        }

        async fn send_message(&self, chat_id: i64, text: &str) -> Result<i64, ApiError> {
            assert_eq!(self.step.replace(3), 2);
            assert_eq!(chat_id, 8_000_000_002);
            assert_eq!(text, "`lab-01`: arise is ready.");
            if self.fail_send {
                Err(ApiError::Transient("transport"))
            } else {
                Ok(1)
            }
        }

        async fn edit_message(&self, _: i64, _: i64, _: &str) -> Result<(), ApiError> {
            unreachable!("startup must never edit messages")
        }

        async fn send_menu(
            &self,
            _: i64,
            _: &str,
            _: &[telegram::Button],
        ) -> Result<i64, ApiError> {
            unreachable!("startup must never send a menu")
        }

        async fn answer_callback(&self, _: &str, _: &str) -> Result<(), ApiError> {
            unreachable!("startup must never answer callbacks")
        }
    }

    #[tokio::test]
    async fn startup_notice_follows_drain_and_does_not_block_polling_on_failure() {
        for (fail_drain, fail_send, last_step) in
            [(false, false, 4), (false, true, 4), (true, false, 2)]
        {
            let config = Config::parse(
                "host_label = 'lab-01'\nallowed_user_id = 1\nallowed_chat_id = 8000000002\n",
            )
            .unwrap();
            let transport = StartupTelegram {
                step: Cell::new(0),
                fail_send,
                fail_drain,
            };
            assert!(serve(config, &transport, FakeOps::default()).await.is_err());
            assert_eq!(transport.step.get(), last_step);
        }
    }

    fn args(list: &[&str]) -> Result<Args, String> {
        Args::parse(list.iter().map(|s| s.to_string()))
    }

    #[test]
    fn parses_arguments_without_echoing_unknown_ones() {
        let a = args(&[]).unwrap();
        assert_eq!(a.config, PathBuf::from("/etc/arise/arise.toml"));
        let a = args(&["--config", "/tmp/a.toml", "--token-file", "/tmp/t"]).unwrap();
        assert_eq!(
            (a.config, a.token_file),
            (PathBuf::from("/tmp/a.toml"), Some(PathBuf::from("/tmp/t")))
        );
        let a = args(&["--config", "--help", "--token-file", "-h"]).unwrap();
        assert_eq!(
            (a.config, a.token_file),
            (PathBuf::from("--help"), Some(PathBuf::from("-h")))
        );
        let err = args(&["123456:SECRET"]).err().unwrap();
        assert!(!err.contains("SECRET"));
        assert!(args(&["--config"]).is_err());
    }
}
