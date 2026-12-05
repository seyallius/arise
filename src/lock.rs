//! The exact sudo entry point for requesting a lock of one local graphical session.

use crate::config::{Config, DEFAULT_CONFIG_PATH, MAX_CONFIG};
use serde::Deserialize;
use std::{
    fs::{self, OpenOptions},
    io::Read,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

const LOGINCTL: &str = "/usr/bin/loginctl";
const MAX_OUTPUT: u64 = 16_384;
pub(crate) const DESKTOP_TIMEOUT: Duration = Duration::from_secs(15);
const LOGINCTL_OPTIONS: &[&str] = &["--no-pager", "--no-ask-password"];

#[derive(Deserialize)]
struct Session {
    session: String,
}

pub async fn run() -> Result<(), String> {
    let failed = || "could not request desktop lock".to_owned();
    let (_guard, config) = installed_config().ok_or_else(failed)?;
    let user = config.lock_user.ok_or_else(failed)?;
    timeout(DESKTOP_TIMEOUT, lock_session(&user, loginctl))
        .await
        .ok()
        .flatten()
        .ok_or_else(failed)
}

pub(crate) fn installed_config() -> Option<(fs::File, Config)> {
    // SAFETY: geteuid has no arguments or preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return None;
    }
    // Share the deployment lock so a request never reads partially applied settings.
    let etc = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open("/etc")
        .ok()?;
    // SAFETY: etc holds the open descriptor throughout the request.
    if unsafe { libc::flock(etc.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0 {
        return None;
    }
    let trusted = |meta: &fs::Metadata| meta.uid() == 0 && meta.mode() & 0o022 == 0;
    for path in ["/", "/etc", "/etc/arise"] {
        let meta = fs::symlink_metadata(path).ok()?;
        if !meta.is_dir() || !trusted(&meta) {
            return None;
        }
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(DEFAULT_CONFIG_PATH)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || !trusted(&meta) || meta.len() > MAX_CONFIG {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_CONFIG + 1).read_to_string(&mut text).ok()?;
    if text.len() as u64 > MAX_CONFIG {
        return None;
    }
    Some((etc, Config::parse(&text).ok()?))
}

pub(crate) async fn loginctl(argv: Vec<String>) -> Option<String> {
    let (program, args) = argv.split_first()?;
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut output = String::new();
    child
        .stdout
        .take()?
        .take(MAX_OUTPUT + 1)
        .read_to_string(&mut output)
        .await
        .ok()?;
    if output.len() as u64 > MAX_OUTPUT || !child.wait().await.ok()?.success() {
        return None;
    }
    Some(output)
}

async fn lock_session<F, R>(user: &str, mut loginctl: F) -> Option<()>
where
    F: FnMut(Vec<String>) -> R,
    R: std::future::Future<Output = Option<String>>,
{
    let desktop = select_desktop(user, false, &mut loginctl).await?;
    loginctl(args(&["lock-session", "--", &desktop.id])).await?;
    Some(())
}

pub(crate) fn args(items: &[&str]) -> Vec<String> {
    std::iter::once(LOGINCTL)
        .chain(LOGINCTL_OPTIONS.iter().copied())
        .chain(items.iter().copied())
        .map(String::from)
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Desktop {
    pub id: String,
    pub uid: u32,
    pub kind: String,
}

pub(crate) async fn select_desktop<F, R>(
    user: &str,
    exclusive: bool,
    mut loginctl: F,
) -> Option<Desktop>
where
    F: FnMut(Vec<String>) -> R,
    R: std::future::Future<Output = Option<String>>,
{
    let show = |id: &str| {
        let mut properties = vec![
            "--all",
            "--property=Id",
            "--property=User",
            "--property=Name",
            "--property=Active",
            "--property=Remote",
            "--property=Type",
            "--property=Class",
            "--property=Seat",
        ];
        if exclusive {
            properties.push("--property=State");
        }
        properties.extend(["show-session", "--", id]);
        args(&properties)
    };
    let output = loginctl(args(&["--output=json", "list-sessions"])).await?;
    let sessions: Vec<Session> = serde_json::from_str(&output).ok()?;
    let mut selected = None;
    let mut graphical_count = 0;
    for session in &sessions {
        let id = session.session.as_str();
        if !is_plain_session_id(id) {
            return None;
        }
        let properties = loginctl(show(id)).await?;
        if let (Some(desktop), active_local) = desktop(&properties, id, user, exclusive)? {
            graphical_count += 1;
            if active_local && selected.replace(desktop).is_some() {
                return None;
            }
        }
    }
    let selected = selected?;
    if exclusive && graphical_count != 1 {
        return None;
    }
    // The active desktop may have changed during enumeration.
    let (rechecked, active_local) = desktop(
        &loginctl(show(&selected.id)).await?,
        &selected.id,
        user,
        exclusive,
    )?;
    (active_local && rechecked.as_ref() == Some(&selected)).then_some(selected)
}

/// Rejects ids that loginctl could read as an option or an alias such as "self".
fn is_plain_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !matches!(id, "auto" | "self")
        && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn desktop(
    properties: &str,
    id: &str,
    user: &str,
    exclusive: bool,
) -> Option<(Option<Desktop>, bool)> {
    let value = |key| {
        let mut values = properties.lines().filter_map(|line| {
            let (field, value) = line.split_once('=')?;
            (field == key).then_some(value)
        });
        let value = values.next()?;
        values.next().is_none().then_some(value)
    };
    if value("Id")? != id {
        return None;
    }
    let uid = value("User")?.parse::<u32>().ok()?;
    let yes_no = |key| match value(key)? {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    };
    let (active, remote) = (yes_no("Active")?, yes_no("Remote")?);
    let (name, kind, class, seat) = (
        value("Name")?,
        value("Type")?,
        value("Class")?,
        value("Seat")?,
    );
    let graphical = uid != 0
        && name == user
        && matches!(kind, "x11" | "wayland")
        && matches!(class, "user" | "user-light")
        && (!exclusive || value("State")? != "closing");
    Some((
        graphical.then(|| Desktop {
            id: id.into(),
            uid,
            kind: kind.into(),
        }),
        active && !remote && !seat.is_empty(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::VecDeque, future::ready};

    fn desktop(id: &str) -> String {
        format!("Id={id}\nUser=1000\nName=desktop\nActive=yes\nRemote=no\nType=wayland\nClass=user\nSeat=seat0\n")
    }

    #[tokio::test]
    async fn locks_only_the_unique_matching_session_with_exact_argv() {
        let mut replies = VecDeque::from([
            r#"[{"session":"c1"},{"session":"c2"},{"session":"c3"}]"#.to_owned(),
            desktop("c1").replace("Remote=no\n", "Remote=yes\n"),
            desktop("c2").replace("Name=desktop\n", "Name=other\n"),
            desktop("c3").replace("Type=wayland\n", "Type=x11\n"),
            desktop("c3").replace("Type=wayland\n", "Type=x11\n"),
            String::new(),
        ]);
        let mut calls = Vec::new();
        assert_eq!(
            lock_session("desktop", |argv| {
                calls.push(argv);
                ready(replies.pop_front())
            })
            .await,
            Some(())
        );
        assert_eq!(
            calls[0],
            [
                "/usr/bin/loginctl",
                "--no-pager",
                "--no-ask-password",
                "--output=json",
                "list-sessions"
            ]
        );
        assert_eq!(
            calls[3],
            [
                "/usr/bin/loginctl",
                "--no-pager",
                "--no-ask-password",
                "--all",
                "--property=Id",
                "--property=User",
                "--property=Name",
                "--property=Active",
                "--property=Remote",
                "--property=Type",
                "--property=Class",
                "--property=Seat",
                "show-session",
                "--",
                "c3"
            ]
        );
        assert_eq!(calls[3], calls[4]);
        assert_eq!(
            calls[5],
            [
                "/usr/bin/loginctl",
                "--no-pager",
                "--no-ask-password",
                "lock-session",
                "--",
                "c3"
            ]
        );
        assert_eq!(calls.len(), 6);
    }

    #[tokio::test]
    async fn locks_a_sole_user_light_session() {
        let session = desktop("c1").replace("Class=user\n", "Class=user-light\n");
        let mut replies = VecDeque::from([
            r#"[{"session":"c1"}]"#.to_owned(),
            session.clone(),
            session,
            String::new(),
        ]);
        let mut calls = Vec::new();
        assert_eq!(
            lock_session("desktop", |argv| {
                calls.push(argv);
                ready(replies.pop_front())
            })
            .await,
            Some(())
        );
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[3][3..], ["lock-session", "--", "c1"]);
    }

    #[tokio::test]
    async fn app_selection_rejects_another_desktop_for_the_same_user() {
        let mut replies = [
            r#"[{"session":"c1"},{"session":"c2"}]"#.to_owned(),
            desktop("c1") + "State=active\n",
            desktop("c2").replace("Active=yes", "Active=no") + "State=online\n",
        ]
        .into_iter();
        assert_eq!(
            select_desktop("desktop", true, |_| ready(replies.next())).await,
            None
        );
    }

    #[tokio::test]
    async fn app_selection_ignores_closing_desktops_but_rechecks_the_target() {
        for state in ["active", "closing"] {
            let mut replies = [
                r#"[{"session":"c2"},{"session":"c4"}]"#.to_owned(),
                desktop("c2").replace("Active=yes", "Active=no") + "State=closing\n",
                desktop("c4") + "State=active\n",
                desktop("c4") + &format!("State={state}\n"),
            ]
            .into_iter();
            let selected = select_desktop("desktop", true, |argv| {
                if argv.iter().any(|arg| arg == "show-session") {
                    assert!(argv.iter().any(|arg| arg == "--property=State"));
                }
                ready(replies.next())
            })
            .await;
            assert_eq!(
                selected.map(|desktop| desktop.id),
                (state == "active").then(|| "c4".to_owned())
            );
            assert!(replies.next().is_none());
        }
    }

    #[tokio::test]
    async fn never_mutates_on_ambiguous_malformed_or_changed_sessions() {
        let one = r#"[{"session":"c1"}]"#;
        for replies in [
            vec!["[]".to_owned()],
            vec![r#"[{"session":"self"}]"#.to_owned()],
            vec![r#"[{"session":"--all"}]"#.to_owned()],
            vec![one.to_owned(), desktop("c2")],
            vec![
                one.to_owned(),
                desktop("c1").replace("Class=user", "Class=greeter"),
            ],
            vec![
                one.to_owned(),
                desktop("c1").replace("Class=user", "Class=background"),
            ],
            vec![
                one.to_owned(),
                desktop("c1").replace("Type=wayland", "Type=tty"),
            ],
            vec![one.to_owned(), desktop("c1").replace("Seat=seat0", "Seat=")],
            vec![one.to_owned(), desktop("c1").replace("User=1000", "User=0")],
            vec![one.to_owned(), desktop("c1").replace("Remote=no\n", "")],
            vec![
                one.to_owned(),
                desktop("c1"),
                desktop("c1").replace("Active=yes", "Active=no"),
            ],
            vec![
                r#"[{"session":"c1"},{"session":"c2"}]"#.to_owned(),
                desktop("c1"),
                desktop("c2"),
                desktop("c1"),
            ],
            vec![
                r#"[{"session":"c1"},{"session":"c2"}]"#.to_owned(),
                desktop("c1"),
                desktop("c2").replace("Class=user\n", "Class=user-light\n"),
                desktop("c1"),
            ],
            vec![one.to_owned()], // Query failed.
        ] {
            let mut replies = replies.into_iter();
            assert_eq!(
                lock_session("desktop", |argv| {
                    assert!(!argv.iter().any(|arg| arg == "lock-session"));
                    ready(replies.next())
                })
                .await,
                None
            );
        }
    }
}
