//! Interactive setup and explicit deployment from an unprivileged operator account.

use crate::{
    config::{validate_label, Config, MAX_CONFIG},
    telegram::{ApiError, BotToken, HttpTransport, Transport, Update},
    unix_now,
};
use rand::{distributions::Alphanumeric, rngs::OsRng, Rng};
use std::{
    env,
    ffi::CString,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use tokio::io::AsyncReadExt;

mod backend;
mod deployment;
mod journal;
mod pairing;
mod self_update;
mod uninstall;
mod usage;

pub use deployment::{check_apply, check_switch};
pub use usage::help;

use deployment::{deploy, recovery_enabled};
use journal::export_journal;
use pairing::pair;

const USAGE: &str = "Usage: arise [COMMAND] (see `arise --help`)";
const TOKEN_FILE: &str = "telegram_bot_token";
const CONFIG_FILE: &str = "arise.toml";
const PAIR_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_TOKEN: u64 = 1_024;
const MAX_SNAPSHOT: u64 = 4 * 1024 * 1024;
const SNAPSHOT_FILE: &str = "arise.log";

#[derive(Debug, PartialEq, Eq)]
enum Mode {
    Setup {
        api_url: Option<String>,
    },
    Enable,
    Update,
    UpdateRestart,
    Apply,
    Recovery,
    Export,
    BackendList,
    BackendAdd {
        name: String,
        api_url: Option<String>,
    },
    Switch {
        name: String,
    },
}

impl Mode {
    fn deploy_name(&self) -> Option<&'static str> {
        Some(match self {
            Self::Setup { .. } => "setup",
            Self::Enable => "enable",
            Self::Update => "update",
            Self::UpdateRestart => "update-restart",
            Self::Apply => "apply",
            Self::Recovery => "recovery",
            Self::Export | Self::BackendList | Self::BackendAdd { .. } | Self::Switch { .. } => {
                return None
            }
        })
    }
}

pub async fn run(command: Option<&str>, args: impl Iterator<Item = String>) -> Result<(), String> {
    match command {
        Some("self-update") => return self_update::run(args.collect()).await,
        Some("self-uninstall") => return uninstall::run(args.collect()).await,
        _ => {}
    }
    let mode = parse_mode(command, args)?;
    let uid = operator_uid()?;
    match mode {
        Mode::Export => {
            export_journal(&operator_dir()?, uid).await?;
            println!("Saved ~/.arise/arise.log.");
            return Ok(());
        }
        Mode::BackendList => return backend::list(uid),
        Mode::BackendAdd { name, api_url } => {
            return backend::add(uid, &name, api_url.as_deref()).await
        }
        Mode::Switch { name } => return backend::switch(uid, &name).await,
        _ => {}
    }
    let (mode_name, setup_api) = match mode {
        Mode::Setup { api_url } => ("setup", api_url),
        other => (
            other.deploy_name().expect("deploy modes handled above"),
            None,
        ),
    };
    let (config, token) = if matches!(mode_name, "enable" | "update" | "update-restart") {
        (String::new(), String::new())
    } else {
        load_operator_settings(mode_name, uid, setup_api.as_deref()).await?
    };

    deploy(mode_name, &config, &token)?;
    match mode_name {
        "setup" | "enable" => println!("arise is enabled at boot and running. Send /status in your paired chat once startup completes."),
        "update" | "update-restart" => println!("arise was updated."),
        _ => println!("arise settings were applied."),
    }
    Ok(())
}

/// Parses one public command into its execution mode.
fn parse_mode(
    command: Option<&str>,
    mut args: impl Iterator<Item = String>,
) -> Result<Mode, String> {
    let mode = match command {
        None | Some("setup") => {
            let mut api_url = None;
            if let Some(flag) = args.next() {
                if flag != "--api-url" {
                    return Err(USAGE.into());
                }
                api_url = Some(args.next().ok_or(USAGE)?);
            }
            Mode::Setup { api_url }
        }
        Some("enable") => Mode::Enable,
        Some("update") => match args.next() {
            None => Mode::Update,
            Some(flag) if flag == "--restart" => Mode::UpdateRestart,
            Some(_) => return Err(USAGE.into()),
        },
        Some("apply") => match args.next() {
            None => Mode::Apply,
            Some(flag) if flag == "--recovery" => Mode::Recovery,
            Some(_) => return Err(USAGE.into()),
        },
        Some("logs") => match args.next() {
            Some(flag) if flag == "--export" => Mode::Export,
            _ => return Err(USAGE.into()),
        },
        Some("backend") => match (args.next().as_deref(), args.next()) {
            (Some("list"), None) => Mode::BackendList,
            (Some("add"), Some(name)) => {
                let mut api_url = None;
                if let Some(flag) = args.next() {
                    if flag != "--api-url" {
                        return Err(USAGE.into());
                    }
                    api_url = Some(args.next().ok_or(USAGE)?);
                }
                Mode::BackendAdd { name, api_url }
            }
            _ => return Err(USAGE.into()),
        },
        Some("switch") => match (args.next(), args.next()) {
            (Some(name), None) => Mode::Switch { name },
            _ => return Err(USAGE.into()),
        },
        _ => return Err(USAGE.into()),
    };
    if args.next().is_some() {
        return Err(USAGE.into());
    }
    Ok(mode)
}

/// Returns the validated `(config, token)` texts from `~/.arise`, pairing first on initial setup.
async fn load_operator_settings(
    mode: &str,
    uid: u32,
    api_url: Option<&str>,
) -> Result<(String, String), String> {
    let api_url = api_url.map(crate::config::normalize_api_url).transpose()?;
    let dir = operator_dir()?;
    if mode == "setup" {
        reject_existing_deployment()?;
        let fresh = matches!(
            fs::symlink_metadata(&dir),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        );
        if fresh {
            first_setup(&dir, api_url.as_deref()).await?;
        } else if api_url.is_some() {
            return Err(
                "~/.arise already exists; edit telegram_api_url there and run `arise apply`".into(),
            );
        }
    }
    let meta = fs::symlink_metadata(&dir).map_err(|_| "cannot open ~/.arise")?;
    if !private_operator_dir(&meta, uid) {
        return Err("~/.arise must be your own directory with mode 0700".into());
    }
    let config = local_file(&dir.join(CONFIG_FILE), uid, MAX_CONFIG)?;
    let token = local_file(&dir.join(TOKEN_FILE), uid, MAX_TOKEN)?;
    let parsed = Config::parse(&config).map_err(|_| "invalid ~/.arise/arise.toml")?;
    if mode == "setup" && recovery_enabled(&parsed) {
        return Err("first setup requires recovery actions to be disabled".into());
    }
    BotToken::new(&token)?;
    Ok((config, token))
}

fn reject_existing_deployment() -> Result<(), String> {
    let exists = [
        "/etc/arise",
        "/etc/systemd/system/arise.service",
        "/usr/local/bin/arise",
        "/usr/local/bin/arised",
    ]
    .iter()
    .any(|path| fs::symlink_metadata(path).is_ok());
    if exists {
        return Err(
            "system deployment already exists; use `arise update` for a complete installation or see the README for partial setup recovery".into(),
        );
    }
    Ok(())
}

fn operator_uid() -> Result<u32, String> {
    let output = Command::new("/usr/bin/id")
        .arg("-u")
        .output()
        .map_err(|_| "cannot determine operator UID")?;
    let uid = std::str::from_utf8(&output.stdout)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .filter(|_| output.status.success())
        .ok_or("cannot determine operator UID")?;
    if uid == 0 {
        return Err("run arise as your regular user".into());
    }
    Ok(uid)
}

fn operator_dir() -> Result<PathBuf, String> {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("HOME is unset")?;
    if !home.is_absolute() {
        return Err("HOME must be an absolute path".into());
    }
    Ok(home.join(".arise"))
}

fn private_operator_dir(meta: &fs::Metadata, uid: u32) -> bool {
    meta.is_dir() && meta.uid() == uid && meta.mode() & 0o777 == 0o700
}

fn local_file(path: &Path, uid: u32, limit: u64) -> Result<String, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    local_file_named(path, uid, limit, &format!("~/.arise/{name}"))
}

fn local_file_named(path: &Path, uid: u32, limit: u64, display: &str) -> Result<String, String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| format!("cannot open {display}"))?;
    let meta = file
        .metadata()
        .map_err(|_| format!("cannot inspect {display}"))?;
    if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o777 != 0o600 || meta.len() > limit {
        return Err(format!(
            "{display} must be your own regular mode-0600 file within its size limit"
        ));
    }
    let mut text = String::new();
    file.take(limit + 1)
        .read_to_string(&mut text)
        .map_err(|_| format!("cannot read {display}"))?;
    if text.len() as u64 > limit {
        return Err(format!("{display} is too large"));
    }
    Ok(text)
}

async fn first_setup(dir: &Path, api_url: Option<&str>) -> Result<(), String> {
    if api_url.is_some() {
        println!(
            "Create a dedicated bot on your Telegram-compatible server. Keep other polling clients stopped."
        );
    } else {
        println!(
            "Create a dedicated bot with @BotFather using /newbot. Keep other polling clients stopped."
        );
    }
    let token = hidden_token()?;
    let label = host_label()?;
    let transport = HttpTransport::new(BotToken::new(&token)?, api_url)?;
    let (user, chat) = tokio::time::timeout(PAIR_TIMEOUT, pair(&transport))
        .await
        .map_err(|_| "pairing expired; run arise to try again")??;
    let config = setup_config(&label, user, chat, api_url);

    publish_local(dir, &config, &token).map_err(|error| {
        format!("could not publish ~/.arise: {error}; existing settings were not overwritten")
    })
}

fn setup_config(label: &str, user: i64, chat: i64, api_url: Option<&str>) -> String {
    let label = toml::Value::String(label.to_owned());
    let mut config = format!(
        "host_label = {label}\nallowed_user_id = {user}\nallowed_chat_id = {chat}\nreboot_enabled = false\n"
    );
    if let Some(url) = api_url {
        let url = toml::Value::String(url.to_owned());
        config.push_str(&format!("telegram_api_url = {url}\n"));
    }
    config
}

fn publish_local(dir: &Path, config: &str, token: &str) -> io::Result<()> {
    let suffix: String = OsRng
        .sample_iter(Alphanumeric)
        .take(16)
        .map(char::from)
        .collect();
    let stage = dir.with_file_name(format!(".arise-setup.{suffix}"));
    DirBuilder::new().mode(0o700).create(&stage)?;
    let result = (|| {
        save_new(&stage.join(CONFIG_FILE), config)?;
        save_new(&stage.join(TOKEN_FILE), token)?;
        File::open(&stage)?.sync_all()?;
        let parent = File::open(dir.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let source = CString::new(stage.as_os_str().as_bytes())?;
        let dest = CString::new(dir.as_os_str().as_bytes())?;
        // SAFETY: both paths are NUL-terminated and remain alive for the call.
        if unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                source.as_ptr(),
                libc::AT_FDCWD,
                dest.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        parent.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(stage);
    }
    result
}

fn save_new(path: &Path, text: &str) -> io::Result<()> {
    let mut file = create_private_file(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

fn create_private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

fn hidden_token() -> Result<String, String> {
    let tty = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|_| "setup requires an interactive terminal")?;
    let terminal_error = |_| "could not configure the setup terminal";
    let stty = || -> io::Result<Command> {
        let mut command = Command::new("/usr/bin/stty");
        command.stdin(tty.try_clone()?);
        Ok(command)
    };
    let saved = stty()
        .map_err(terminal_error)?
        .arg("-g")
        .output()
        .map_err(terminal_error)?;
    if !saved.status.success() {
        return Err("could not read setup terminal settings".into());
    }
    let settings = std::str::from_utf8(&saved.stdout)
        .map_err(|_| "invalid terminal settings")?
        .trim();
    let mut restore = stty().map_err(terminal_error)?;
    restore.arg(settings);
    // Keep terminal-generated signals from ending the process while echo is disabled.
    let mut hidden = stty().map_err(terminal_error)?;
    hidden.args(["-echo", "-echonl", "-isig"]);
    let mut input = BufReader::new(&tty);
    let mut token = String::new();
    let read = (|| -> io::Result<()> {
        if !hidden.status()?.success() {
            return Err(io::Error::other("stty failed"));
        }
        (&tty).write_all(b"Bot token (hidden, Ctrl-D cancels): ")?;
        input.read_line(&mut token)?;
        Ok(())
    })();
    let restored = restore.status().is_ok_and(|status| status.success());
    let _ = (&tty).write_all(b"\n");
    if read.is_err() || !restored {
        return Err("cannot read token or restore terminal settings".into());
    }
    let token = token.trim();
    if token.is_empty() || token.len() as u64 > MAX_TOKEN {
        return Err("setup cancelled or token too long".into());
    }
    BotToken::new(token)?;
    Ok(token.to_owned())
}

fn host_label() -> Result<String, String> {
    let default = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let default = default.strip_suffix('\n').unwrap_or(&default);
    loop {
        if validate_label(default).is_ok() {
            print!("Host label [{default}]: ");
        } else {
            print!("Host label: ");
        }
        io::stdout()
            .flush()
            .map_err(|_| "cannot prompt for host label")?;
        let mut line = String::new();
        if io::stdin()
            .read_line(&mut line)
            .map_err(|_| "cannot read host label")?
            == 0
        {
            return Err("setup cancelled".into());
        }
        let line = line.trim_end_matches(['\r', '\n']);
        let label = if line.is_empty() { default } else { line };
        match validate_label(label) {
            Ok(()) => return Ok(label.to_owned()),
            Err(error) => eprintln!("{error}"),
        }
    }
}

#[cfg(test)]
mod tests;
