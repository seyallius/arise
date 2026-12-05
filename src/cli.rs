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

const USAGE: &str = "Usage: arise [COMMAND] (see `arise --help`)";
const ROOT_HELP: &str = "\
arise — Linux recovery agent controlled from a private Telegram chat

Usage: arise [COMMAND]
       arise help [COMMAND]

With no arguments, arise runs setup.

Commands:
  setup   Pair a private Telegram chat and install the boot service
  enable  Enable the installed service at boot and start it now
  update  Deploy this executable to an existing installation
  apply   Deploy settings from ~/.arise
  logs    Export a private snapshot of the arise.service journal
  daemon  Run the recovery daemon in the foreground
  help    Show help for arise or a command

Options:
  -h, --help  Show help (also available after each command)";
const TOKEN_FILE: &str = "telegram_bot_token";
const CONFIG_FILE: &str = "arise.toml";
const PAIR_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_TOKEN: u64 = 1_024;
const MAX_SNAPSHOT: u64 = 4 * 1024 * 1024;
const SNAPSHOT_FILE: &str = "arise.log";

pub fn help(command: Option<&str>, args: &[String]) -> Option<&'static str> {
    let target = match (command?, args) {
        ("help" | "--help" | "-h", []) => return Some(ROOT_HELP),
        (command, [flag]) if matches!(flag.as_str(), "--help" | "-h") => command,
        ("help", [target]) => target.as_str(),
        _ => return None,
    };

    Some(match target {
        "help" => {
            "\
Usage: arise help [COMMAND]

Show root help by default, or show help for the named public command.

Options:
  -h, --help  Show this help"
        }
        "setup" => {
            "\
Usage: arise setup

Pair a private Telegram chat if ~/.arise does not exist, then install,
enable at boot and start arise.service. Initial setup requires recovery actions disabled."
        }
        "enable" => {
            "\
Usage: arise enable

Enable the existing managed arise.service at boot and start it now.
Use arise setup for a new installation."
        }
        "update" => {
            "\
Usage: arise update [--restart]

Deploy this executable to a complete installation and migrate a shipped legacy
unit if present. Preserve settings, credentials, recovery grants and boot
enablement. By default, restart a running service and leave a stopped one stopped.

Options:
  --restart  Restart the service, starting it even if it is stopped"
        }
        "apply" => {
            "\
Usage: arise apply [--recovery]

Deploy ~/.arise/arise.toml and ~/.arise/telegram_bot_token to the installed
service. By default, reject changes to recovery settings and keep existing
grants. Restart a running service; leave a stopped one stopped.

Options:
  --recovery  Apply recovery settings and replace their CLI-managed grants"
        }
        "logs" => {
            "\
Usage: arise logs --export

Options:
  --export  Save up to 1000 recent journal lines of arise.service to
            ~/.arise/arise.log (private, up to 4 MiB; replaces the previous snapshot)"
        }
        "daemon" => {
            "\
Usage: arise daemon [--config PATH] [--token-file PATH]

Run the recovery daemon in the foreground. Discard queued Telegram updates,
send a readiness notice and then poll for new updates.

Options:
  --config PATH      Configuration file (default: /etc/arise/arise.toml)
  --token-file PATH  Read the bot token from PATH (default: the systemd
                     credential telegram_bot_token in $CREDENTIALS_DIRECTORY)"
        }
        _ => return None,
    })
}

pub async fn run(
    command: Option<&str>,
    mut args: impl Iterator<Item = String>,
) -> Result<(), String> {
    let mode = match (command, args.next().as_deref(), args.next()) {
        (None | Some("setup"), None, None) => "setup",
        (Some("enable"), None, None) => "enable",
        (Some("update"), None, None) => "update",
        (Some("update"), Some("--restart"), None) => "update-restart",
        (Some("apply"), None, None) => "apply",
        (Some("apply"), Some("--recovery"), None) => "recovery",
        (Some("logs"), Some("--export"), None) => "export",
        _ => return Err(USAGE.into()),
    };

    let uid = operator_uid()?;
    if mode == "export" {
        export_journal(&operator_dir()?, uid).await?;
        println!("Saved ~/.arise/arise.log.");
        return Ok(());
    }
    let (config, token) = if matches!(mode, "enable" | "update" | "update-restart") {
        (String::new(), String::new())
    } else {
        load_operator_settings(mode, uid).await?
    };

    deploy(mode, &config, &token)?;
    match mode {
        "setup" | "enable" => println!("arise is enabled at boot and running. Send /status in your paired chat once startup completes."),
        "update" | "update-restart" => println!("arise was updated."),
        _ => println!("arise settings were applied."),
    }
    Ok(())
}

async fn export_journal(dir: &Path, uid: u32) -> Result<(), String> {
    let mut command = tokio::process::Command::new("/usr/bin/sudo");
    command.args([
        "--",
        "/usr/bin/journalctl",
        "--unit=arise.service",
        "--lines=1000",
        "--no-pager",
        "--quiet",
    ]);
    export_logs(dir, uid, command).await
}

/// Returns the validated `(config, token)` texts from `~/.arise`, pairing first on initial setup.
async fn load_operator_settings(mode: &str, uid: u32) -> Result<(String, String), String> {
    let dir = operator_dir()?;
    if mode == "setup" {
        reject_existing_deployment()?;
        if matches!(fs::symlink_metadata(&dir), Err(error) if error.kind() == io::ErrorKind::NotFound)
        {
            first_setup(&dir).await?;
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

async fn export_logs(
    dir: &Path,
    uid: u32,
    mut command: tokio::process::Command,
) -> Result<(), String> {
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)
        .map_err(|_| "cannot open ~/.arise")?;
    let meta = directory
        .metadata()
        .map_err(|_| "cannot inspect ~/.arise")?;
    if !private_operator_dir(&meta, uid) {
        return Err("~/.arise must be your own directory with mode 0700".into());
    }

    // Keep staging and replacement relative to the directory we validated.
    let dir = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
    let destination = dir.join(SNAPSHOT_FILE);
    match fs::symlink_metadata(&destination) {
        Ok(meta) if meta.is_file() && meta.uid() == uid => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        _ => return Err("~/.arise/arise.log must be your own regular file".into()),
    }

    let snapshot = tokio::time::timeout(Duration::from_secs(60), async {
        let mut child = command
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| "cannot start journal export")?;
        let mut snapshot = Vec::new();
        child
            .stdout
            .take()
            .expect("piped journal stdout")
            .take(MAX_SNAPSHOT + 1)
            .read_to_end(&mut snapshot)
            .await
            .map_err(|_| "cannot read journal export")?;
        if snapshot.len() as u64 > MAX_SNAPSHOT {
            return Err("journal export exceeds 4 MiB");
        }
        if !child.wait().await.is_ok_and(|status| status.success()) {
            return Err("journal export command failed");
        }
        Ok(snapshot)
    })
    .await
    .map_err(|_| "journal export timed out")??;

    let suffix: String = OsRng
        .sample_iter(Alphanumeric)
        .take(16)
        .map(char::from)
        .collect();
    let stage = dir.join(format!(".arise-log.{suffix}"));
    let write_error = |_| "cannot save ~/.arise/arise.log";
    let mut file = create_private_file(&stage).map_err(write_error)?;
    let result = (|| {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(&snapshot)?;
        file.sync_all()?;
        fs::rename(&stage, &destination)
    })();
    if result.is_err() {
        let _ = fs::remove_file(stage);
    }
    Ok(result.map_err(write_error)?)
}

fn local_file(path: &Path, uid: u32, limit: u64) -> Result<String, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| format!("cannot open ~/.arise/{name}"))?;
    let meta = file
        .metadata()
        .map_err(|_| format!("cannot inspect ~/.arise/{name}"))?;
    if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o777 != 0o600 || meta.len() > limit {
        return Err(format!(
            "~/.arise/{name} must be your own regular mode-0600 file within its size limit"
        ));
    }
    let mut text = String::new();
    file.take(limit + 1)
        .read_to_string(&mut text)
        .map_err(|_| format!("cannot read ~/.arise/{name}"))?;
    if text.len() as u64 > limit {
        return Err(format!("~/.arise/{name} is too large"));
    }
    Ok(text)
}

async fn first_setup(dir: &Path) -> Result<(), String> {
    println!(
        "Create a dedicated bot with @BotFather using /newbot. Keep other polling clients stopped."
    );
    let token = hidden_token()?;
    let label = host_label()?;
    let transport = HttpTransport::new(BotToken::new(&token)?)?;
    let (user, chat) = tokio::time::timeout(PAIR_TIMEOUT, pair(&transport))
        .await
        .map_err(|_| "pairing expired; run arise to try again")??;
    let label = toml::Value::String(label);
    let config = format!("host_label = {label}\nallowed_user_id = {user}\nallowed_chat_id = {chat}\nreboot_enabled = false\n");

    publish_local(dir, &config, &token).map_err(|error| {
        format!("could not publish ~/.arise: {error}; existing settings were not overwritten")
    })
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

async fn pair<T: Transport>(transport: &T) -> Result<(i64, i64), String> {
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

async fn wait_for_pairing<T: Transport>(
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

fn pair_error(error: ApiError) -> String {
    match error {
        ApiError::Unauthorized => "Telegram rejected the token",
        ApiError::Conflict => "pairing requires a bot without a webhook or another polling client",
        ApiError::RetryAfter(_) => "Telegram rate-limited pairing; wait before trying again",
        _ => "could not pair with Telegram; check outbound HTTPS and retry",
    }
    .into()
}

fn deploy(mode: &str, config: &str, token: &str) -> Result<(), String> {
    let payload = deployment_payload(mode, config, token)
        .map_err(|_| "could not stage deployment data in memory")?;
    let pid = std::process::id().to_string();
    let fd = payload.as_raw_fd().to_string();
    println!("Requesting administrator sudo for system deployment.");
    let status = Command::new("/usr/bin/sudo")
        .args([
            "--",
            "/bin/sh",
            "-c",
            include_str!("../packaging/deploy.sh"),
            "arise-deploy",
            mode,
            include_str!("../packaging/arise.service"),
            &pid,
            &fd,
            include_str!("../packaging/arise.service.legacy"),
        ])
        .status()
        .map_err(|_| "cannot launch sudo for deployment")?;
    if !status.success() {
        return Err("deployment did not complete; check the diagnostic above".into());
    }
    Ok(())
}

fn deployment_payload(mode: &str, config: &str, token: &str) -> io::Result<File> {
    // Keep the credential out of sudo's argv and I/O log, including when log_stdin is on.
    // SAFETY: the name is NUL-terminated; a successful call returns a new owned fd.
    let fd = unsafe {
        libc::memfd_create(
            c"arise-deploy".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is valid and ownership has not been transferred.
    let mut payload = unsafe { File::from_raw_fd(fd) };
    let mut binary = matches!(mode, "setup" | "update" | "update-restart")
        .then(|| File::open("/proc/self/exe"))
        .transpose()?;
    let size = match &binary {
        Some(file) => file.metadata()?.len(),
        None => 0,
    };
    writeln!(payload, "{} {} {size}", config.len(), token.len())?;
    payload.write_all(config.as_bytes())?;
    payload.write_all(token.as_bytes())?;
    if let Some(file) = &mut binary {
        if io::copy(file, &mut payload)? != size {
            return Err(io::Error::other("executable changed during staging"));
        }
    }
    // SAFETY: fd remains open, and F_ADD_SEALS takes an integer mask.
    if unsafe {
        libc::fcntl(
            fd,
            libc::F_ADD_SEALS,
            libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(payload)
}

/// Called only on a trusted installed executable by the deployment helper.
pub fn check_apply(args: impl Iterator<Item = String>) -> Result<(), String> {
    let paths: Vec<_> = args.collect();
    let (current, next, recovery) = match paths.as_slice() {
        [current, next] => (current, next, false),
        [current, next, option] if option == "--recovery" => (current, next, true),
        _ => return Err("invalid apply check".into()),
    };
    let load =
        |path: &str| Config::load(Path::new(path)).map_err(|_| "invalid apply configuration");
    let (current, next) = (load(current)?, load(next)?);
    if !same_recovery_chat(&current, &next) {
        return Err("disable recovery before changing the paired user or chat".into());
    }
    if !recovery
        && (current.service_unit != next.service_unit
            || current.service_units != next.service_units
            || current.reboot_enabled != next.reboot_enabled
            || current.lock_user != next.lock_user
            || current.app_user != next.app_user
            || current.apps != next.apps)
    {
        return Err("changing recovery actions requires `arise apply --recovery`".into());
    }
    if recovery {
        if next.app_user.is_some() && !crate::app::launcher_installed() {
            return Err("app launching requires gtk-launch, systemd-run and systemd-notify".into());
        }
        for unit in next.restart_units() {
            let installed = Command::new(crate::ops::SYSTEMCTL)
                .args([
                    "show",
                    "--property=LoadState",
                    "--value",
                    "--",
                    unit.as_str(),
                ])
                .output()
                .is_ok_and(|output| output.status.success() && output.stdout == b"loaded\n");
            if !installed {
                return Err(format!(
                    "{} must name an installed system service",
                    unit.as_str()
                ));
            }
        }
        print!("{}", recovery_grants(&next));
    }
    Ok(())
}

fn same_recovery_chat(current: &Config, next: &Config) -> bool {
    (!recovery_enabled(current) && !recovery_enabled(next))
        || (current.allowed_user_id, current.allowed_chat_id)
            == (next.allowed_user_id, next.allowed_chat_id)
}

fn recovery_enabled(config: &Config) -> bool {
    config.reboot_enabled
        || !config.restart_units().is_empty()
        || config.lock_user.is_some()
        || config.app_user.is_some()
}

fn recovery_grants(config: &Config) -> String {
    let mut grants = String::new();
    let mut append = |argv: Vec<String>| {
        grants.push_str("arise ALL=(root) NOPASSWD: ");
        grants.push_str(&argv[3..].join(" "));
        grants.push('\n');
    };
    for unit in config.restart_units() {
        append(crate::ops::restart_argv(unit));
    }
    if config.reboot_enabled {
        append(crate::ops::reboot_argv());
    }
    if config.lock_user.is_some() {
        append(crate::ops::lock_argv());
    }
    for app in &config.apps {
        append(crate::ops::app_argv(&app.desktop_id));
    }
    grants
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeTelegram;
    use serde_json::json;

    #[tokio::test]
    async fn journal_export_replaces_snapshot_only_on_success_and_rejects_symlinks() {
        let suffix: u64 = OsRng.gen();
        let dir = env::temp_dir().join(format!("arise-log-test.{suffix}"));
        DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let uid = fs::metadata(&dir).unwrap().uid();
        let snapshot = dir.join(SNAPSHOT_FILE);
        fs::write(&snapshot, "old snapshot").unwrap();

        let failure = tokio::process::Command::new("/usr/bin/false");
        assert!(export_logs(&dir, uid, failure).await.is_err());
        assert_eq!(fs::read_to_string(&snapshot).unwrap(), "old snapshot");

        let mut oversized = tokio::process::Command::new("/usr/bin/head");
        oversized.args(["-c", &(MAX_SNAPSHOT + 1).to_string(), "/dev/zero"]);
        assert_eq!(
            export_logs(&dir, uid, oversized).await.unwrap_err(),
            "journal export exceeds 4 MiB"
        );
        assert_eq!(fs::read_to_string(&snapshot).unwrap(), "old snapshot");

        let fake_journal = || {
            let mut command = tokio::process::Command::new("/usr/bin/printf");
            command.arg("new snapshot\n");
            command
        };
        export_logs(&dir, uid, fake_journal()).await.unwrap();
        assert_eq!(fs::read_to_string(&snapshot).unwrap(), "new snapshot\n");
        assert_eq!(fs::metadata(&snapshot).unwrap().mode() & 0o777, 0o600);

        let target = dir.join("target");
        fs::rename(&snapshot, &target).unwrap();
        std::os::unix::fs::symlink(&target, &snapshot).unwrap();
        assert!(export_logs(&dir, uid, fake_journal()).await.is_err());
        assert!(fs::symlink_metadata(&snapshot).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&target).unwrap(), "new snapshot\n");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn publishes_both_local_files_and_never_replaces_existing_settings() {
        let suffix: String = OsRng
            .sample_iter(Alphanumeric)
            .take(16)
            .map(char::from)
            .collect();
        let home = env::temp_dir().join(format!("arise-local-test.{suffix}"));
        DirBuilder::new().mode(0o700).create(&home).unwrap();
        let dir = home.join(".arise");
        fs::create_dir(&dir).unwrap();
        assert_eq!(
            publish_local(&dir, "config", "token").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&home).unwrap().count(), 1);
        fs::remove_dir(&dir).unwrap();
        publish_local(&dir, "config", "token").unwrap();
        assert!(publish_local(&dir, "other config", "other token").is_err());
        assert_eq!(fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(), "config");
        assert_eq!(fs::read_to_string(dir.join(TOKEN_FILE)).unwrap(), "token");
        assert_eq!(
            fs::metadata(dir.join(TOKEN_FILE)).unwrap().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test]
    async fn pairing_advances_past_invalid_messages_and_binds_both_ids() {
        let transport = FakeTelegram::default();
        let issued = unix_now();
        let update = |id, time, kind, is_bot, text, forwarded| {
            Update::from_value(json!({
                "update_id": id, "message": {
                    "date": time, "chat": {"id": 42, "type": kind},
                    "from": {"id": 4_000_000_001_i64, "is_bot": is_bot},
                    "text": text, "forward_date": forwarded,
                }
            }))
            .unwrap()
        };
        transport.push(Ok(vec![
            update(1, issued - 1, "private", false, "/pair expected", None),
            update(2, issued, "group", false, "/pair expected", None),
            update(3, issued, "private", true, "/pair expected", None),
            update(4, issued, "private", false, "/pair wrong", None),
            update(5, issued, "private", false, "/pair expected", Some(issued)),
        ]));
        transport.push(Ok(vec![update(
            6,
            issued,
            "private",
            false,
            "/pair expected",
            None,
        )]));
        assert_eq!(
            wait_for_pairing(&transport, "/pair expected", issued)
                .await
                .unwrap(),
            (4_000_000_001, 42)
        );
        assert_eq!(transport.calls(), vec![(None, 10), (Some(6), 10)]);
        assert!(transport.sent().is_empty());
    }

    #[test]
    fn recovery_chat_cannot_change_while_grants_are_enabled() {
        let config =
            Config::parse("host_label = 'lab'\nallowed_user_id = 1\nallowed_chat_id = 1").unwrap();
        let mut next = config.clone();
        next.allowed_user_id = 2;
        assert!(same_recovery_chat(&config, &next));
        next.reboot_enabled = true;
        assert!(!same_recovery_chat(&config, &next));
        assert!(!same_recovery_chat(&next, &config));
        next.allowed_user_id = 1;
        assert!(same_recovery_chat(&config, &next));
    }

    #[test]
    fn emits_only_selected_exact_grants() {
        let mut config =
            Config::parse("host_label = 'lab'\nallowed_user_id = 1\nallowed_chat_id = 1").unwrap();
        assert_eq!(recovery_grants(&config), "");
        config.service_unit = Some(crate::config::ServiceUnit::parse("example.service").unwrap());
        let restart = "arise ALL=(root) NOPASSWD: /usr/bin/systemctl restart -- example.service\n";
        assert_eq!(recovery_grants(&config), restart);
        config.reboot_enabled = true;
        assert_eq!(
            recovery_grants(&config),
            format!("{restart}arise ALL=(root) NOPASSWD: /usr/bin/systemctl reboot\n")
        );
    }

    #[test]
    fn service_list_grants_and_changes_follow_recovery_policy() {
        let suffix: u64 = OsRng.gen();
        let dir = env::temp_dir().join(format!("arise-service-apply.{suffix}"));
        DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let current = dir.join("current");
        let next = dir.join("next");
        let base = "host_label = 'lab'\nallowed_user_id = 1\nallowed_chat_id = 1\n";
        fs::write(&current, format!("{base}service_unit = 'remote.service'")).unwrap();
        fs::write(
            &next,
            format!("{base}[systemd]\nservice_units = ['remote.service']"),
        )
        .unwrap();
        let check = || {
            check_apply(
                [current.as_path(), next.as_path()]
                    .map(|p| p.display().to_string())
                    .into_iter(),
            )
        };
        assert!(check()
            .unwrap_err()
            .contains("requires `arise apply --recovery`"));
        fs::write(
            &current,
            format!("{base}service_units = ['remote.service']"),
        )
        .unwrap();
        assert!(check().is_ok());
        let config = Config::parse(&format!(
            "{base}[systemd]\nservice_units = ['remote.service', 'worker@fallback.service']"
        ))
        .unwrap();
        assert_eq!(
            recovery_grants(&config),
            concat!(
                "arise ALL=(root) NOPASSWD: /usr/bin/systemctl restart -- remote.service\n",
                "arise ALL=(root) NOPASSWD: /usr/bin/systemctl restart -- worker@fallback.service\n",
            )
        );
        fs::copy(&next, &current).unwrap();
        fs::write(
            &next,
            base.replace("allowed_chat_id = 1", "allowed_chat_id = 2"),
        )
        .unwrap();
        assert!(check().unwrap_err().contains("disable recovery"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn app_grants_match_only_the_configured_entries() {
        let base = "host_label = 'lab'\nallowed_user_id = 1\nallowed_chat_id = 1\n";
        let disabled = Config::parse(base).unwrap();
        let mut enabled = Config::parse(&format!(
            "{base}app_user = 'desktop'\n[[apps]]\nlabel = 'Zen'\ndesktop_id = 'zen.desktop'\n"
        ))
        .unwrap();
        assert!(recovery_enabled(&enabled));
        assert_eq!(
            recovery_grants(&enabled),
            "arise ALL=(root) NOPASSWD: /usr/local/bin/arise --launch-app zen.desktop\n"
        );
        assert!(recovery_grants(&disabled).is_empty());
        enabled.allowed_chat_id += 1;
        assert!(!same_recovery_chat(&enabled, &disabled));
    }

    #[test]
    fn lock_changes_require_recovery_apply_and_preserve_the_pairing() {
        let suffix: u64 = OsRng.gen();
        let dir = env::temp_dir().join(format!("arise-check-apply.{suffix}"));
        DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let current = dir.join("current");
        let next = dir.join("next");
        let base = "host_label = 'lab'\nallowed_user_id = 1\nallowed_chat_id = 1\n";
        let lock = format!("{base}lock_user = 'desktop'\n");
        fs::write(&current, base).unwrap();
        fs::write(&next, &lock).unwrap();
        let check = |recovery: bool| {
            check_apply(
                [current.display().to_string(), next.display().to_string()]
                    .into_iter()
                    .chain(recovery.then(|| "--recovery".to_owned())),
            )
        };
        assert!(check(false).unwrap_err().contains("apply --recovery"));
        assert!(check(true).is_ok());
        assert_eq!(
            recovery_grants(&Config::parse(&lock).unwrap()),
            "arise ALL=(root) NOPASSWD: /usr/local/bin/arise --lock-session\n"
        );
        fs::write(&current, lock).unwrap();
        fs::write(
            &next,
            base.replace("allowed_user_id = 1", "allowed_user_id = 2"),
        )
        .unwrap();
        assert!(check(true).unwrap_err().contains("paired user or chat"));
        fs::write(&next, base).unwrap();
        assert!(check(false).unwrap_err().contains("apply --recovery"));
        assert!(check(true).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn payload_can_be_read_through_proc_and_is_sealed() {
        let mut payload = deployment_payload("apply", "test config", "test token").unwrap();
        let mut reader = File::open(format!("/proc/self/fd/{}", payload.as_raw_fd())).unwrap();
        let mut buffer = String::new();
        reader.read_to_string(&mut buffer).unwrap();
        assert_eq!(buffer, "11 10 0\ntest configtest token");
        assert_eq!(
            payload.write(b"more").unwrap_err().raw_os_error(),
            Some(libc::EPERM)
        );
    }
}
