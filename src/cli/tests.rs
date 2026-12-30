use super::*;
use super::{
    deployment::{check_switch, deployment_payload, recovery_grants, same_recovery_chat},
    journal::export_logs,
    pairing::wait_for_pairing,
};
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

#[test]
fn parses_setup_api_url_and_rejects_extra_arguments() {
    let parse = |args: &[&str]| parse_mode(Some("setup"), args.iter().map(|arg| (*arg).to_owned()));
    assert_eq!(parse(&[]).unwrap(), Mode::Setup { api_url: None });
    assert_eq!(
        parse(&["--api-url", "https://tg.example.com"]).unwrap(),
        Mode::Setup {
            api_url: Some("https://tg.example.com".into())
        }
    );
    assert!(parse(&["--api-url"]).is_err());
    assert!(parse(&["--api-url", "https://tg.example.com", "extra"]).is_err());
    assert!(parse(&["--recovery"]).is_err());
}

#[test]
fn parses_backend_profile_and_switch_commands() {
    let parse = |command: &str, args: &[&str]| {
        parse_mode(Some(command), args.iter().map(|arg| (*arg).to_owned()))
    };
    assert_eq!(parse("backend", &["list"]).unwrap(), Mode::BackendList);
    assert_eq!(
        parse(
            "backend",
            &["add", "work", "--api-url", "https://tg.example.com"]
        )
        .unwrap(),
        Mode::BackendAdd {
            name: "work".into(),
            api_url: Some("https://tg.example.com".into())
        }
    );
    assert_eq!(
        parse("backend", &["add", "work"]).unwrap(),
        Mode::BackendAdd {
            name: "work".into(),
            api_url: None
        }
    );
    assert_eq!(
        parse("switch", &["work"]).unwrap(),
        Mode::Switch {
            name: "work".into()
        }
    );
    for (command, args) in [
        ("backend", &[][..]),
        ("backend", &["list", "extra"][..]),
        ("backend", &["add"][..]),
        ("backend", &["add", "work", "--bad"][..]),
        ("backend", &["unknown"][..]),
        ("switch", &[][..]),
        ("switch", &["work", "extra"][..]),
    ] {
        assert!(parse(command, args).is_err(), "{command} {args:?}");
    }
}

#[test]
fn check_switch_allows_pairing_changes_but_not_recovery_changes() {
    let suffix: u64 = OsRng.gen();
    let dir = env::temp_dir().join(format!("arise-check-switch.{suffix}"));
    DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let current = dir.join("current");
    let next = dir.join("next");
    let base = "host_label = 'lab'\nallowed_user_id = 1\nallowed_chat_id = 2\n";
    let current_text =
        format!("{base}telegram_api_url = 'https://old.example.com'\nreboot_enabled = true\n");
    fs::write(&current, &current_text).unwrap();
    fs::write(
        &next,
        format!("{base}telegram_api_url = 'https://new.example.com'\nreboot_enabled = true\n"),
    )
    .unwrap();
    let check =
        || check_switch([current.display().to_string(), next.display().to_string()].into_iter());
    assert!(check().is_ok());
    fs::write(
        &next,
        format!("{base}telegram_api_url = 'https://new.example.com'\nreboot_enabled = false\n"),
    )
    .unwrap();
    assert!(check()
        .unwrap_err()
        .contains("cannot change recovery settings"));
    fs::write(
        &next,
        format!(
            "{base}telegram_api_url = 'https://new.example.com'\nreboot_enabled = true\n\
             service_unit = 'definitely-not-installed-arise-test.service'\n"
        ),
    )
    .unwrap();
    fs::write(&current, fs::read_to_string(&next).unwrap()).unwrap();
    assert!(check().unwrap_err().contains("installed system service"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn setup_config_records_a_custom_api_url() {
    let config = setup_config("lab", 1, 2, Some("https://tg.example.com"));
    let parsed = Config::parse(&config).unwrap();
    assert_eq!(
        parsed.telegram_api_url.as_deref(),
        Some("https://tg.example.com")
    );
    assert!(!setup_config("lab", 1, 2, None).contains("telegram_api_url"));
}
