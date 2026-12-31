//! Hands a validated config and token to the privileged deploy script.

use super::*;

pub(super) fn deploy(mode: &str, config: &str, token: &str) -> Result<(), String> {
    let payload = deployment_payload(mode, config, token)
        .map_err(|_| "could not stage deployment data in memory")?;
    run_deploy(mode, payload)
}

pub(super) fn deploy_downloaded(mode: &str, binary: &[u8]) -> Result<(), String> {
    if binary.is_empty() {
        return Err("downloaded executable is empty".into());
    }
    let payload = deployment_payload_with(mode, "", "", Some(binary))
        .map_err(|_| "could not stage deployment data in memory")?;
    run_deploy(mode, payload)
}

pub(super) fn deploy_uninstall(mode: &str) -> Result<(), String> {
    let payload = deployment_payload_with(mode, "", "", None)
        .map_err(|_| "could not stage deployment data in memory")?;
    run_deploy(mode, payload)
}

fn run_deploy(mode: &str, payload: File) -> Result<(), String> {
    let pid = std::process::id().to_string();
    let fd = payload.as_raw_fd().to_string();
    println!("Requesting administrator sudo for system deployment.");
    let status = Command::new("/usr/bin/sudo")
        .args([
            "--",
            "/bin/sh",
            "-c",
            include_str!("../../packaging/deploy.sh"),
            "arise-deploy",
            mode,
            include_str!("../../packaging/arise.service"),
            &pid,
            &fd,
            include_str!("../../packaging/arise.service.legacy"),
        ])
        .status()
        .map_err(|_| "cannot launch sudo for deployment")?;
    if !status.success() {
        return Err("deployment did not complete; check the diagnostic above".into());
    }
    Ok(())
}

pub(super) fn deployment_payload(mode: &str, config: &str, token: &str) -> io::Result<File> {
    deployment_payload_with(mode, config, token, None)
}

pub(super) fn deployment_payload_with(
    mode: &str,
    config: &str,
    token: &str,
    supplied_binary: Option<&[u8]>,
) -> io::Result<File> {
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
    let opens_current = matches!(mode, "setup" | "update" | "update-restart" | "switch");
    let mut binary = None;
    let size = match supplied_binary {
        Some(bytes) => {
            if !matches!(mode, "update" | "update-restart") {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "mode does not accept an executable",
                ));
            }
            bytes.len() as u64
        }
        None if opens_current => {
            let file = File::open("/proc/self/exe")?;
            let length = file.metadata()?.len();
            binary = Some(file);
            length
        }
        None => 0,
    };
    writeln!(payload, "{} {} {size}", config.len(), token.len())?;
    payload.write_all(config.as_bytes())?;
    payload.write_all(token.as_bytes())?;
    if let Some(bytes) = supplied_binary {
        payload.write_all(bytes)?;
    } else if let Some(file) = &mut binary {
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
        validate_recovery_target(&next)?;
        print!("{}", recovery_grants(&next));
    }
    Ok(())
}

/// Validates a backend switch config: paired IDs may change while recovery is enabled,
/// but the recovery settings and exact grants must stay unchanged.
pub fn check_switch(args: impl Iterator<Item = String>) -> Result<(), String> {
    let paths: Vec<_> = args.collect();
    let [current, next] = paths.as_slice() else {
        return Err("invalid switch check".into());
    };
    let load =
        |path: &str| Config::load(Path::new(path)).map_err(|_| "invalid switch configuration");
    let current = load(current)?;
    let next = load(next)?;
    if !same_recovery_settings(&current, &next) {
        return Err("switching backends cannot change recovery settings".into());
    }
    validate_recovery_target(&next)?;
    print!("{}", recovery_grants(&next));
    Ok(())
}

fn validate_recovery_target(config: &Config) -> Result<(), String> {
    if config.app_user.is_some() && !crate::app::launcher_installed() {
        return Err("app launching requires gtk-launch, systemd-run and systemd-notify".into());
    }
    for unit in config.restart_units() {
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
    Ok(())
}

fn same_recovery_settings(current: &Config, next: &Config) -> bool {
    current.service_unit == next.service_unit
        && current.service_units == next.service_units
        && current.reboot_enabled == next.reboot_enabled
        && current.lock_user == next.lock_user
        && current.app_user == next.app_user
        && current.apps == next.apps
        && current.confirmation_ttl == next.confirmation_ttl
}

pub(super) fn same_recovery_chat(current: &Config, next: &Config) -> bool {
    (!recovery_enabled(current) && !recovery_enabled(next))
        || (current.allowed_user_id, current.allowed_chat_id)
            == (next.allowed_user_id, next.allowed_chat_id)
}

pub(super) fn recovery_enabled(config: &Config) -> bool {
    config.reboot_enabled
        || !config.restart_units().is_empty()
        || config.lock_user.is_some()
        || config.app_user.is_some()
}

pub(super) fn recovery_grants(config: &Config) -> String {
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
