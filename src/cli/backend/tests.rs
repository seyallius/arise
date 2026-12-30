use super::*;
use crate::{
    fakes::FakeTelegram,
    telegram::{ApiError, Button, Update},
};
use std::{cell::RefCell, rc::Rc};

fn write_private(path: &Path, text: &str) {
    let mut file = create_private_file(path).unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

fn operator_fixture() -> (PathBuf, u32) {
    let suffix: u64 = OsRng.gen();
    let home = env::temp_dir().join(format!("arise-backend-test.{suffix}"));
    DirBuilder::new().mode(0o700).create(&home).unwrap();
    let dir = home.join(".arise");
    DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let uid = fs::symlink_metadata(&dir).unwrap().uid();
    (dir, uid)
}

#[test]
fn profile_names_are_safe_literal_lowercase_names() {
    for ok in ["telegram", "work_1", "a-b", "0x", "x"] {
        assert!(valid_profile_name(ok), "rejected {ok}");
    }
    for bad in [
        "",
        "A",
        ".hidden",
        "../escape",
        "a/b",
        "a\\b",
        "-leading",
        "with space",
        "a.b",
        "name\0",
        &"a".repeat(65),
    ] {
        assert!(!valid_profile_name(bad), "accepted {bad:?}");
    }
}

#[test]
fn migrates_legacy_files_by_copying_and_sets_the_active_pointer() {
    let (dir, uid) = operator_fixture();
    let config = "host_label = 'lab'\nallowed_user_id = 11\nallowed_chat_id = 22\n\
                  telegram_api_url = 'https://tg.example.com/api/'\nreboot_enabled = true\n";
    let token = "1234:legacy-token";
    write_private(&dir.join(CONFIG_FILE), config);
    write_private(&dir.join(TOKEN_FILE), token);

    ensure_migrated(&dir, uid).unwrap();
    ensure_migrated(&dir, uid).unwrap();

    let backends = dir.join(BACKENDS_DIR);
    assert_eq!(
        fs::symlink_metadata(&backends).unwrap().mode() & 0o777,
        0o700
    );
    let profile_file = profile_path(&backends, "telegram", PROFILE_EXT);
    let token_file = profile_path(&backends, "telegram", PROFILE_TOKEN_EXT);
    let profile = Profile::parse(&fs::read_to_string(&profile_file).unwrap()).unwrap();
    assert_eq!(
        profile,
        Profile {
            telegram_api_url: "https://tg.example.com/api".into(),
            allowed_user_id: 11,
            allowed_chat_id: 22,
        }
    );
    assert_eq!(fs::read_to_string(&token_file).unwrap(), token);
    for path in [&profile_file, &token_file, &dir.join(ACTIVE_FILE)] {
        assert_eq!(fs::symlink_metadata(path).unwrap().mode() & 0o777, 0o600);
    }
    assert_eq!(read_active(&dir, uid).unwrap().as_deref(), Some("telegram"));
    assert_eq!(fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(), config);
    assert_eq!(fs::read_to_string(dir.join(TOKEN_FILE)).unwrap(), token);
    fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

#[test]
fn compose_replaces_only_backend_fields_and_preserves_comments_and_tables() {
    let current = "\
# operator comment stays
host_label = 'lab'
allowed_user_id = 1
allowed_chat_id = 2
# telegram_api_url = 'https://old.example.com'
reboot_enabled = true
confirmation_ttl_secs = 30
lock_user = 'desktop'
[systemd]
service_units = ['ssh.service']
";
    let profile = Profile {
        telegram_api_url: "https://new.example.com".into(),
        allowed_user_id: 101,
        allowed_chat_id: 202,
    };
    let composed = compose_switch_config(current, &profile).unwrap();
    assert!(composed.contains("# operator comment stays"));
    assert!(composed.contains("# telegram_api_url = 'https://old.example.com'"));
    assert!(composed.contains("host_label = 'lab'"));
    assert!(composed.contains("[systemd]\nservice_units = ['ssh.service']"));
    assert_eq!(
        composed
            .lines()
            .filter(|line| line.starts_with("telegram_api_url ="))
            .count(),
        1
    );
    let before = Config::parse(current).unwrap();
    let after = Config::parse(&composed).unwrap();
    assert_eq!(
        after.telegram_api_url.as_deref(),
        Some("https://new.example.com")
    );
    assert_eq!((after.allowed_user_id, after.allowed_chat_id), (101, 202));
    assert_eq!(after.host_label, before.host_label);
    assert_eq!(after.reboot_enabled, before.reboot_enabled);
    assert_eq!(after.confirmation_ttl, before.confirmation_ttl);
    assert_eq!(after.lock_user, before.lock_user);
    assert_eq!(after.service_unit, before.service_unit);
    assert_eq!(after.service_units, before.service_units);
    assert_eq!(after.app_user, before.app_user);
    assert_eq!(after.apps, before.apps);

    let missing = "host_label = 'lab'\nallowed_user_id = 1\nallowed_chat_id = 2\n";
    let composed = compose_switch_config(missing, &profile).unwrap();
    assert!(composed.contains("telegram_api_url = \"https://new.example.com\""));
    assert_eq!(
        Config::parse(&composed)
            .unwrap()
            .telegram_api_url
            .as_deref(),
        Some("https://new.example.com")
    );
}

struct FailingTransport;

impl Transport for FailingTransport {
    async fn get_me(&self) -> Result<String, ApiError> {
        Err(ApiError::Unauthorized)
    }
    async fn get_updates(&self, _: Option<i64>, _: u64) -> Result<Vec<Update>, ApiError> {
        unreachable!()
    }
    async fn send_message(&self, _: i64, _: &str) -> Result<i64, ApiError> {
        unreachable!()
    }
    async fn edit_message(&self, _: i64, _: i64, _: &str) -> Result<(), ApiError> {
        unreachable!()
    }
    async fn send_menu(&self, _: i64, _: &str, _: &[Button]) -> Result<i64, ApiError> {
        unreachable!()
    }
    async fn answer_callback(&self, _: &str, _: &str) -> Result<(), ApiError> {
        unreachable!()
    }
}

fn switch_fixture() -> (PathBuf, u32) {
    let (dir, uid) = operator_fixture();
    write_private(
        &dir.join(CONFIG_FILE),
        "host_label = 'lab'\nallowed_user_id = 1\nallowed_chat_id = 2\nreboot_enabled = true\n",
    );
    write_private(&dir.join(TOKEN_FILE), "111:old-token");
    let backends = ensure_backends_dir(&dir, uid).unwrap();
    let old = Profile {
        telegram_api_url: "https://api.telegram.org".into(),
        allowed_user_id: 1,
        allowed_chat_id: 2,
    };
    save_new_profile(&backends, uid, "old", &old, "111:old-token").unwrap();
    let new = Profile {
        telegram_api_url: "https://new.example.com".into(),
        allowed_user_id: 10,
        allowed_chat_id: 20,
    };
    save_new_profile(&backends, uid, "new", &new, "222:new-token").unwrap();
    write_active(&dir, uid, "old").unwrap();
    (dir, uid)
}

#[tokio::test]
async fn switch_updates_local_files_and_pointer_only_after_deploy_succeeds() {
    let (dir, uid) = switch_fixture();
    let before_config = fs::read_to_string(dir.join(CONFIG_FILE)).unwrap();
    let before_token = fs::read_to_string(dir.join(TOKEN_FILE)).unwrap();

    let confirmed = Rc::new(RefCell::new(0));
    let deployed = Rc::new(RefCell::new(Vec::<String>::new()));
    let result = perform_switch(
        &dir,
        uid,
        "new",
        |url, token| {
            assert_eq!(url, "https://new.example.com");
            assert_eq!(token, "222:new-token");
            Ok(FakeTelegram::default())
        },
        {
            let confirmed = confirmed.clone();
            move |old, profile| {
                *confirmed.borrow_mut() += 1;
                assert_eq!((old.allowed_user_id, old.allowed_chat_id), (1, 2));
                assert_eq!((profile.allowed_user_id, profile.allowed_chat_id), (10, 20));
                Ok(true)
            }
        },
        {
            let deployed = deployed.clone();
            move |config, token| {
                assert!(config.contains("https://new.example.com"));
                assert!(config.contains("reboot_enabled = true"));
                assert_eq!(token, "222:new-token");
                deployed.borrow_mut().push("once".into());
                Err("deployment failed".into())
            }
        },
    )
    .await;
    assert_eq!(result.unwrap_err(), "deployment failed");
    assert_eq!(*confirmed.borrow(), 1);
    assert_eq!(deployed.borrow().len(), 1);
    assert_eq!(
        fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(),
        before_config
    );
    assert_eq!(
        fs::read_to_string(dir.join(TOKEN_FILE)).unwrap(),
        before_token
    );
    assert_eq!(read_active(&dir, uid).unwrap().as_deref(), Some("old"));
    assert!(!fs::read_dir(&dir).unwrap().flatten().any(|entry| entry
        .file_name()
        .to_string_lossy()
        .starts_with(".arise-switch.")));

    let result = perform_switch(
        &dir,
        uid,
        "new",
        |_, _| Ok(FakeTelegram::default()),
        |_, _| Ok(true),
        |_, _| Ok(()),
    )
    .await;
    result.unwrap();
    let after = Config::parse(&fs::read_to_string(dir.join(CONFIG_FILE)).unwrap()).unwrap();
    assert_eq!(
        after.telegram_api_url.as_deref(),
        Some("https://new.example.com")
    );
    assert_eq!((after.allowed_user_id, after.allowed_chat_id), (10, 20));
    assert!(after.reboot_enabled);
    assert_eq!(
        fs::read_to_string(dir.join(TOKEN_FILE)).unwrap(),
        "222:new-token"
    );
    assert_eq!(read_active(&dir, uid).unwrap().as_deref(), Some("new"));
    fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn switch_confirmation_and_preflight_failures_leave_local_state_unchanged() {
    let (dir, uid) = switch_fixture();
    let before_config = fs::read_to_string(dir.join(CONFIG_FILE)).unwrap();
    let before_token = fs::read_to_string(dir.join(TOKEN_FILE)).unwrap();

    let deploy_called = Rc::new(RefCell::new(false));
    let error = perform_switch(
        &dir,
        uid,
        "new",
        |_, _| Ok(FakeTelegram::default()),
        |_, _| Ok(false),
        {
            let deploy_called = deploy_called.clone();
            move |_, _| {
                *deploy_called.borrow_mut() = true;
                Ok(())
            }
        },
    )
    .await
    .unwrap_err();
    assert!(error.contains("cancelled"));
    assert!(!*deploy_called.borrow());

    let deploy_called = Rc::new(RefCell::new(false));
    let error = perform_switch(
        &dir,
        uid,
        "new",
        |_, _| Ok(FailingTransport),
        |_, _| Ok(true),
        {
            let deploy_called = deploy_called.clone();
            move |_, _| {
                *deploy_called.borrow_mut() = true;
                Ok(())
            }
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error, "Telegram rejected the token");
    assert!(!error.contains("new-token"));
    assert!(!*deploy_called.borrow());
    assert_eq!(
        fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(),
        before_config
    );
    assert_eq!(
        fs::read_to_string(dir.join(TOKEN_FILE)).unwrap(),
        before_token
    );
    assert_eq!(read_active(&dir, uid).unwrap().as_deref(), Some("old"));
    fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

#[test]
fn duplicate_profiles_are_rejected_without_overwriting() {
    let (dir, uid) = operator_fixture();
    let backends = ensure_backends_dir(&dir, uid).unwrap();
    let profile = Profile {
        telegram_api_url: DEFAULT_API_URL.into(),
        allowed_user_id: 1,
        allowed_chat_id: 2,
    };
    save_new_profile(&backends, uid, "keep", &profile, "111:first").unwrap();
    let profile_file = profile_path(&backends, "keep", PROFILE_EXT);
    let token_file = profile_path(&backends, "keep", PROFILE_TOKEN_EXT);
    let original_profile = fs::read_to_string(&profile_file).unwrap();
    assert!(save_new_profile(&backends, uid, "keep", &profile, "222:second").is_err());
    assert_eq!(fs::read_to_string(&profile_file).unwrap(), original_profile);
    assert_eq!(fs::read_to_string(&token_file).unwrap(), "111:first");
    fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}
