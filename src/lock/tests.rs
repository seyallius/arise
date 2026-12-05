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
