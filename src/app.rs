//! Launches a configured desktop entry through the logged-in user's systemd manager.

use crate::{
    config::valid_desktop_id,
    lock::{self, loginctl, select_desktop, DESKTOP_TIMEOUT},
};
use std::{env, fs, os::unix::fs::FileTypeExt, path::PathBuf, process::Stdio};
use tokio::{process::Command, time::timeout};

pub const SESSION_LAUNCHER: &str = "--in-desktop-launch";
const GTK_LAUNCH: &str = "/usr/bin/gtk-launch";
const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";
const SYSTEMD_NOTIFY: &str = "/usr/bin/systemd-notify";
const FAILED: &str = "could not request desktop app launch";

pub async fn request(id: &str) -> Result<(), String> {
    let (_guard, config) = lock::installed_config().ok_or(FAILED)?;
    let user = config.app_user.as_deref().ok_or(FAILED)?;
    let app = config
        .apps
        .iter()
        .find(|app| app.desktop_id == id)
        .ok_or(FAILED)?;
    timeout(DESKTOP_TIMEOUT, async {
        let session = select_desktop(user, true, loginctl).await?;
        // PID 1's user manager starts the launcher outside arise.service's mount namespace.
        let mut command = Command::new(SYSTEMD_RUN);
        command
            .env_clear()
            .args(request_args(user, &session, &app.desktop_id));
        success(command).await
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(|| FAILED.into())
}

fn request_args(user: &str, session: &lock::Desktop, id: &str) -> Vec<String> {
    let machine = format!("{}@.host", session.uid);
    // Wait for GTK to accept the request, then let app processes keep the unit alive.
    [
        "--user",
        "--machine",
        &machine,
        "--no-ask-password",
        "--quiet",
        "--collect",
        "--service-type=notify",
        "--property=NotifyAccess=all",
        "--property=ExitType=cgroup",
        "--property=TimeoutStartSec=10s",
        "--property=StandardOutput=null",
        "--property=StandardError=null",
        "--",
        "/usr/local/bin/arise",
        SESSION_LAUNCHER,
        user,
        &session.id,
        id,
    ]
    .map(String::from)
    .to_vec()
}

pub async fn launch(user: &str, session_id: &str, id: &str) -> Result<(), String> {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if uid == 0 || !valid_desktop_id(id) {
        return Err(FAILED.into());
    }
    let session = select_desktop(user, true, loginctl).await.ok_or(FAILED)?;
    if session.uid != uid
        || session.id != session_id
        || env::var_os("XDG_SESSION_ID").is_some_and(|id| id != session.id.as_str())
        || env::var_os("XDG_SESSION_TYPE").is_some_and(|kind| kind != session.kind.as_str())
    {
        return Err(FAILED.into());
    }
    if session.kind == "x11" {
        check_x11_display(session_id).await?;
    } else {
        check_wayland_socket(uid)?;
    }

    success(gtk_command(&session.kind, id))
        .await
        .ok_or(FAILED)?;
    let mut notify = Command::new(SYSTEMD_NOTIFY);
    notify.arg("--ready");
    success(notify).await.ok_or_else(|| FAILED.into())
}

async fn check_x11_display(session_id: &str) -> Result<(), String> {
    let display = env::var("DISPLAY")
        .ok()
        .filter(|display| display.starts_with(':'))
        .ok_or(FAILED)?;
    let expected = loginctl(lock::args(&[
        "--property=Display",
        "--value",
        "show-session",
        "--",
        session_id,
    ]))
    .await
    .ok_or(FAILED)?;
    if !expected.trim().is_empty() && display.split('.').next() != Some(expected.trim()) {
        return Err(FAILED.into());
    }
    Ok(())
}

fn check_wayland_socket(uid: u32) -> Result<(), String> {
    let runtime = PathBuf::from(format!("/run/user/{uid}"));
    let display = PathBuf::from(env::var_os("WAYLAND_DISPLAY").ok_or(FAILED)?);
    if env::var_os("XDG_RUNTIME_DIR").as_deref() != Some(runtime.as_os_str())
        || !fs::metadata(runtime.join(display)).is_ok_and(|meta| meta.file_type().is_socket())
    {
        return Err(FAILED.into());
    }
    Ok(())
}

fn gtk_command(kind: &str, id: &str) -> Command {
    let mut command = Command::new(GTK_LAUNCH);
    // GTK copies this environment to directly spawned desktop entry processes.
    command
        .env("GDK_BACKEND", kind)
        .env("XDG_SESSION_TYPE", kind)
        .env_remove("WAYLAND_SOCKET")
        .env_remove("NOTIFY_SOCKET")
        .args(["--", id]);
    if kind == "x11" {
        command.env_remove("WAYLAND_DISPLAY");
    } else {
        command.env_remove("DISPLAY").env_remove("XAUTHORITY");
    }
    command
}

async fn success(mut command: Command) -> Option<()> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .ok()?
        .success()
        .then_some(())
}

pub fn launcher_installed() -> bool {
    [GTK_LAUNCH, SYSTEMD_RUN, SYSTEMD_NOTIFY]
        .iter()
        .all(|path| {
            std::fs::metadata(path).is_ok_and(|meta| {
                use std::os::unix::fs::MetadataExt;
                meta.is_file() && meta.uid() == 0 && meta.mode() & 0o123 == 0o101
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, ffi::OsStr};

    #[test]
    fn gtk_uses_only_the_selected_sessions_display() {
        for (kind, display, wayland, xauthority) in [
            ("x11", Some(":0"), None, Some("xauthority")),
            ("wayland", None, Some("wayland-0"), None),
        ] {
            let mut env = BTreeMap::from([
                ("GDK_BACKEND", "wayland,x11"),
                ("DISPLAY", ":0"),
                ("XAUTHORITY", "xauthority"),
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("WAYLAND_SOCKET", "9"),
                ("NOTIFY_SOCKET", "/test/notify"),
            ]);
            let command = gtk_command(kind, "zen.desktop");
            for (key, value) in command.as_std().get_envs() {
                let key = key.to_str().unwrap();
                match value {
                    Some(value) => env.insert(key, value.to_str().unwrap()),
                    None => env.remove(key),
                };
            }
            assert_eq!(env.get("GDK_BACKEND"), Some(&kind));
            assert_eq!(env.get("XDG_SESSION_TYPE"), Some(&kind));
            assert_eq!(env.get("DISPLAY").copied(), display);
            assert_eq!(env.get("XAUTHORITY").copied(), xauthority);
            assert_eq!(env.get("WAYLAND_DISPLAY").copied(), wayland);
            assert!(!env.contains_key("WAYLAND_SOCKET"));
            assert!(!env.contains_key("NOTIFY_SOCKET"));
            assert_eq!(
                command.as_std().get_args().collect::<Vec<_>>(),
                [OsStr::new("--"), OsStr::new("zen.desktop")]
            );
        }
    }

    #[test]
    fn launcher_targets_the_selected_users_manager_and_passes_fixed_args() {
        let desktop = lock::Desktop {
            id: "c2".into(),
            uid: 1000,
            kind: "x11".into(),
        };
        assert_eq!(
            request_args("desktop", &desktop, "jetbrains-goland.desktop"),
            [
                "--user",
                "--machine",
                "1000@.host",
                "--no-ask-password",
                "--quiet",
                "--collect",
                "--service-type=notify",
                "--property=NotifyAccess=all",
                "--property=ExitType=cgroup",
                "--property=TimeoutStartSec=10s",
                "--property=StandardOutput=null",
                "--property=StandardError=null",
                "--",
                "/usr/local/bin/arise",
                "--in-desktop-launch",
                "desktop",
                "c2",
                "jetbrains-goland.desktop"
            ]
        );
    }
}
