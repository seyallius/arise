//! arised: a Linux recovery agent controlled from one private Telegram chat over outbound HTTPS.

// Traits here are used only through generics inside this binary, so Send bounds are not needed.
#![allow(async_fn_in_trait)]

mod cli;
mod config;
mod dispatch;
#[cfg(test)]
mod fakes;
mod ops;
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
use tracing::{error, info};

const CREDENTIAL_NAME: &str = "telegram_bot_token";
const USAGE: &str = "usage: arised [--config PATH] [--token-file PATH]";

#[tokio::main(flavor = "current_thread")]
pub async fn daemon_main() -> ExitCode {
    daemon_entry().await
}

async fn daemon_entry() -> ExitCode {
    tracing_subscriber::fmt()
        .without_time()
        .with_target(false)
        .with_ansi(false)
        .init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!(error = %e, "arised stopped");
            ExitCode::FAILURE
        }
    }
}

#[tokio::main(flavor = "current_thread")]
pub async fn cli_main() -> ExitCode {
    if std::env::args_os()
        .next()
        .as_deref()
        .and_then(|arg| Path::new(arg).file_name())
        == Some(std::ffi::OsStr::new("arised"))
    {
        return daemon_entry().await;
    }
    match cli::run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("arise: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1).peekable();
    match args.peek().map(String::as_str) {
        Some("setup" | "update" | "apply") => return cli::run().await,
        Some("--check-apply") => {
            args.next();
            return cli::check_apply(args);
        }
        _ => {}
    }
    let args = Args::parse(args)?;
    let config = Config::load(&args.config)?;
    let token = read_token(args.token_file.as_deref())?;
    let transport = HttpTransport::new(token).map_err(String::from)?;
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

/// Resolves the bot name, drains the stale queue, then polls and dispatches serially.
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
        let err = args(&["123456:SECRET"]).err().unwrap();
        assert!(!err.contains("SECRET"));
        assert!(args(&["--config"]).is_err());
    }
}
