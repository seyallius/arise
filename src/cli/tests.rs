use super::*;
use super::{
    deployment::{
        check_switch, deployment_payload, deployment_payload_with, recovery_grants,
        same_recovery_chat,
    },
    journal::export_logs,
    pairing::wait_for_pairing,
    self_update::{
        execute_with as execute_self_update, parse_options as parse_self_update_options,
        Options as SelfUpdateOptions, Summary as SelfUpdateSummary,
    },
    uninstall::{
        execute_with as execute_uninstall, parse_options as parse_uninstall_options,
        remove_operator_dir, Options as UninstallOptions,
    },
};
use crate::{
    fakes::FakeTelegram,
    self_update::{FetchResponse, Fetcher, UpdateError},
};
use flate2::{write::GzEncoder, Compression};
use semver::Version;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{cell::RefCell, collections::VecDeque, sync::Mutex};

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

const API_URL: &str = "https://api.github.com/repos/seyallius/arise/releases/latest";
const ASSET_URL: &str =
    "https://github.com/seyallius/arise/releases/download/v0.3.0/arise-linux-x86_64.tar.gz";
const FINAL_ASSET_URL: &str =
    "https://release-assets.githubusercontent.com/github-production-release-asset/1";

type FakeReleaseResponse = (Vec<u8>, String);

struct FakeReleaseFetcher {
    responses: Mutex<VecDeque<Result<FakeReleaseResponse, UpdateError>>>,
    calls: Mutex<usize>,
}

impl FakeReleaseFetcher {
    fn new() -> Self {
        Self {
            responses: Mutex::new(VecDeque::new()),
            calls: Mutex::new(0),
        }
    }

    fn push(&self, bytes: Vec<u8>, final_url: &str) {
        self.responses
            .lock()
            .unwrap()
            .push_back(Ok((bytes, final_url.to_owned())));
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap()
    }
}

impl Fetcher for FakeReleaseFetcher {
    async fn get(
        &self,
        _url: &str,
        _accept: &str,
        _max_bytes: usize,
    ) -> Result<FetchResponse, UpdateError> {
        *self.calls.lock().unwrap() += 1;
        let (bytes, final_url) = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("fake response")?;
        Ok(FetchResponse { bytes, final_url })
    }
}

fn test_gzip_tar(binary: &[u8]) -> Vec<u8> {
    let mut header = [0u8; 512];
    let name = b"arise-linux-x86_64/arise";
    header[..name.len()].copy_from_slice(name);
    header[100..108].copy_from_slice(b"0000644\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    let size = format!("{:011o}\0", binary.len());
    header[124..136].copy_from_slice(size.as_bytes());
    header[136..148].copy_from_slice(b"00000000000\0");
    header[148..156].copy_from_slice(b"        ");
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let sum: u64 = header.iter().map(|&byte| u64::from(byte)).sum();
    header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&header).unwrap();
    encoder.write_all(binary).unwrap();
    let padding = (512 - binary.len() % 512) % 512;
    encoder.write_all(&vec![0u8; padding]).unwrap();
    encoder.write_all(&[0u8; 1024]).unwrap();
    encoder.finish().unwrap()
}

fn test_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::new();
    for byte in digest {
        use std::fmt::Write as _;
        write!(hex, "{byte:02x}").unwrap();
    }
    format!("sha256:{hex}")
}

fn test_release(tag: &str, digest: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "tag_name": tag,
        "assets": [{
            "name": "arise-linux-x86_64.tar.gz",
            "browser_download_url": ASSET_URL,
            "digest": digest,
        }]
    }))
    .unwrap()
}

#[test]
fn self_update_option_parsing_is_exact() {
    let parse = |args: &[&str]| {
        parse_self_update_options(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
    };
    assert_eq!(parse(&[]).unwrap(), SelfUpdateOptions::default());
    assert_eq!(
        parse(&["--check"]).unwrap(),
        SelfUpdateOptions {
            check: true,
            restart: false
        }
    );
    assert_eq!(
        parse(&["--restart"]).unwrap(),
        SelfUpdateOptions {
            check: false,
            restart: true
        }
    );
    assert!(parse(&["--check", "--restart"])
        .unwrap_err()
        .contains("cannot combine"));
    assert!(parse(&["--restart", "--check"])
        .unwrap_err()
        .contains("cannot combine"));
    for args in [
        &["--check", "--check"][..],
        &["--restart", "--restart"],
        &["--other"],
        &["--check", "extra"],
    ] {
        assert!(parse(args).is_err());
    }
}

#[tokio::test]
async fn self_update_check_up_to_date_and_failed_verification_never_deploy() {
    let current = Version::new(0, 2, 3);
    let fetcher = FakeReleaseFetcher::new();
    fetcher.push(
        serde_json::to_vec(&json!({"tag_name": "v0.3.0", "assets": []})).unwrap(),
        API_URL,
    );
    let deployed = RefCell::new(Vec::new());
    let mut deploy = |mode: &str, binary: &[u8]| {
        deployed
            .borrow_mut()
            .push((mode.to_owned(), binary.to_vec()));
        Ok(())
    };
    let summary = execute_self_update(
        &fetcher,
        &current,
        SelfUpdateOptions {
            check: true,
            restart: false,
        },
        &mut deploy,
    )
    .await
    .unwrap();
    assert_eq!(
        summary,
        SelfUpdateSummary::Check {
            current: current.clone(),
            latest: Version::new(0, 3, 0)
        }
    );
    assert_eq!(fetcher.calls(), 1);
    assert!(deployed.borrow().is_empty());

    let fetcher = FakeReleaseFetcher::new();
    fetcher.push(
        test_release("v0.2.3", &format!("sha256:{}", "0".repeat(64))),
        API_URL,
    );
    let summary = execute_self_update(
        &fetcher,
        &current,
        SelfUpdateOptions::default(),
        &mut deploy,
    )
    .await
    .unwrap();
    assert_eq!(
        summary,
        SelfUpdateSummary::UpToDate {
            current: current.clone()
        }
    );
    assert_eq!(fetcher.calls(), 1);
    assert!(deployed.borrow().is_empty());

    let binary = b"new-binary";
    let archive = test_gzip_tar(binary);
    let fetcher = FakeReleaseFetcher::new();
    fetcher.push(
        test_release("v0.3.0", &format!("sha256:{}", "0".repeat(64))),
        API_URL,
    );
    fetcher.push(archive, FINAL_ASSET_URL);
    let error = execute_self_update(
        &fetcher,
        &current,
        SelfUpdateOptions::default(),
        &mut deploy,
    )
    .await
    .unwrap_err();
    assert!(error.contains("digest"));
    assert!(deployed.borrow().is_empty());
}

#[tokio::test]
async fn self_update_deploys_downloaded_bytes_with_selected_restart_mode() {
    let current = Version::new(0, 2, 3);
    let binary = b"new-binary-bytes";
    let archive = test_gzip_tar(binary);
    for (restart, expected_mode) in [(false, "update"), (true, "update-restart")] {
        let fetcher = FakeReleaseFetcher::new();
        fetcher.push(test_release("v0.3.0", &test_digest(&archive)), API_URL);
        fetcher.push(archive.clone(), FINAL_ASSET_URL);
        let deployed = RefCell::new(Vec::new());
        let mut deploy = |mode: &str, bytes: &[u8]| {
            deployed
                .borrow_mut()
                .push((mode.to_owned(), bytes.to_vec()));
            Ok(())
        };
        let summary = execute_self_update(
            &fetcher,
            &current,
            SelfUpdateOptions {
                check: false,
                restart,
            },
            &mut deploy,
        )
        .await
        .unwrap();
        assert_eq!(
            summary,
            SelfUpdateSummary::Updated {
                version: Version::new(0, 3, 0)
            }
        );
        assert_eq!(fetcher.calls(), 2);
        assert_eq!(
            *deployed.borrow(),
            vec![(expected_mode.to_owned(), binary.to_vec())]
        );
    }
}

#[test]
fn deployment_payload_covers_switch_self_update_and_uninstall_streams() {
    for mode in ["update", "update-restart"] {
        let mut payload = deployment_payload_with(mode, "", "", Some(b"NEWBIN")).unwrap();
        let mut reader = File::open(format!("/proc/self/fd/{}", payload.as_raw_fd())).unwrap();
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"0 0 6\nNEWBIN");
        assert_eq!(
            payload.write(b"more").unwrap_err().raw_os_error(),
            Some(libc::EPERM)
        );
    }
    assert!(deployment_payload_with("setup", "", "", Some(b"NEWBIN")).is_err());
    assert!(deployment_payload_with("switch", "", "", Some(b"NEWBIN")).is_err());
    let current_len = fs::metadata("/proc/self/exe").unwrap().len();
    let header = format!("3 3 {current_len}\n");
    let switch = deployment_payload_with("switch", "cfg", "tok", None).unwrap();
    assert_eq!(
        switch.metadata().unwrap().len(),
        header.len() as u64 + 6 + current_len
    );
    let mut reader = File::open(format!("/proc/self/fd/{}", switch.as_raw_fd())).unwrap();
    let mut got_header = vec![0; header.len()];
    reader.read_exact(&mut got_header).unwrap();
    assert_eq!(got_header, header.as_bytes());
    let mut got_config = [0; 6];
    reader.read_exact(&mut got_config).unwrap();
    assert_eq!(&got_config, b"cfgtok");
    for mode in ["uninstall", "uninstall-dry-run"] {
        let uninstall = deployment_payload_with(mode, "", "", None).unwrap();
        let mut reader = File::open(format!("/proc/self/fd/{}", uninstall.as_raw_fd())).unwrap();
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"0 0 0\n");
    }
}

fn temp_private_dir(label: &str) -> PathBuf {
    let suffix: u64 = OsRng.gen();
    let dir = env::temp_dir().join(format!("arise-{label}-{suffix}"));
    DirBuilder::new().mode(0o700).create(&dir).unwrap();
    dir
}

#[test]
fn self_uninstall_option_parsing_is_exact() {
    let parse = |args: &[&str]| {
        parse_uninstall_options(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
    };
    assert_eq!(parse(&[]).unwrap(), UninstallOptions::default());
    assert_eq!(
        parse(&["--dry-run"]).unwrap(),
        UninstallOptions {
            dry_run: true,
            purge: false
        }
    );
    assert_eq!(
        parse(&["--purge"]).unwrap(),
        UninstallOptions {
            dry_run: false,
            purge: true
        }
    );
    assert_eq!(
        parse(&["--dry-run", "--purge"]).unwrap(),
        parse(&["--purge", "--dry-run"]).unwrap()
    );
    for args in [
        &["--purge", "--purge"][..],
        &["--dry-run", "--dry-run"],
        &["--other"],
        &["--dry-run", "extra"],
    ] {
        assert!(parse(args).is_err());
    }
}

#[test]
fn self_uninstall_confirms_before_root_changes_and_purges_only_after_success() {
    let uid = unsafe { libc::geteuid() };
    let home = temp_private_dir("uninstall-home");
    let dir = home.join(".arise");
    DirBuilder::new().mode(0o700).create(&dir).unwrap();
    fs::write(dir.join("arise.toml"), "private").unwrap();
    let options = UninstallOptions {
        dry_run: false,
        purge: true,
    };

    let events = RefCell::new(Vec::new());
    let mut confirm = |_: &str| {
        events.borrow_mut().push("confirm".to_owned());
        Ok("no".to_owned())
    };
    let mut deploy = |mode: &str| {
        events.borrow_mut().push(format!("deploy:{mode}"));
        Ok(())
    };
    assert!(execute_uninstall(&dir, uid, options, &mut confirm, &mut deploy).is_err());
    assert_eq!(*events.borrow(), vec!["confirm"]);
    assert!(dir.exists());

    events.borrow_mut().clear();
    let mut confirm = |_: &str| {
        events.borrow_mut().push("confirm".to_owned());
        Ok("yes".to_owned())
    };
    let mut deploy = |mode: &str| {
        events.borrow_mut().push(format!("deploy:{mode}"));
        Err("deployment failed".into())
    };
    assert!(execute_uninstall(&dir, uid, options, &mut confirm, &mut deploy).is_err());
    assert_eq!(*events.borrow(), vec!["confirm", "deploy:uninstall"]);
    assert!(dir.exists());

    events.borrow_mut().clear();
    let mut confirm = |_: &str| {
        events.borrow_mut().push("confirm".to_owned());
        Ok("YES".to_owned())
    };
    let mut deploy = |mode: &str| {
        events.borrow_mut().push(format!("deploy:{mode}"));
        Ok(())
    };
    let summary = execute_uninstall(&dir, uid, options, &mut confirm, &mut deploy).unwrap();
    assert_eq!(*events.borrow(), vec!["confirm", "deploy:uninstall"]);
    assert!(summary.local_removed);
    assert!(!dir.exists());
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn self_uninstall_preserves_local_data_without_purge_and_on_dry_run() {
    let uid = unsafe { libc::geteuid() };
    let home = temp_private_dir("uninstall-preserve");
    let dir = home.join(".arise");
    DirBuilder::new().mode(0o700).create(&dir).unwrap();
    fs::write(dir.join("arise.toml"), "private").unwrap();

    let events = RefCell::new(Vec::new());
    let mut confirm =
        |_: &str| -> Result<String, String> { panic!("confirmation must not be requested") };
    let mut deploy = |mode: &str| {
        events.borrow_mut().push(format!("deploy:{mode}"));
        Ok(())
    };
    let summary = execute_uninstall(
        &dir,
        uid,
        UninstallOptions::default(),
        &mut confirm,
        &mut deploy,
    )
    .unwrap();
    assert_eq!(*events.borrow(), vec!["deploy:uninstall"]);
    assert!(!summary.purge);
    assert!(dir.exists());

    events.borrow_mut().clear();
    let summary = execute_uninstall(
        &dir,
        uid,
        UninstallOptions {
            dry_run: true,
            purge: true,
        },
        &mut confirm,
        &mut deploy,
    )
    .unwrap();
    assert_eq!(*events.borrow(), vec!["deploy:uninstall-dry-run"]);
    assert!(summary.dry_run);
    assert!(!summary.local_removed);
    assert!(dir.exists());
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn purge_removes_only_a_real_private_owned_directory() {
    let uid = unsafe { libc::geteuid() };
    let home = temp_private_dir("uninstall-safe");
    let dir = home.join(".arise");
    assert!(!remove_operator_dir(&dir, uid).unwrap());
    DirBuilder::new().mode(0o700).create(&dir).unwrap();
    assert!(remove_operator_dir(&dir, uid).unwrap());
    assert!(!dir.exists());

    DirBuilder::new().mode(0o755).create(&dir).unwrap();
    let error = remove_operator_dir(&dir, uid).unwrap_err();
    assert!(error.contains("preserved"));
    fs::remove_dir_all(&dir).unwrap();

    DirBuilder::new().mode(0o700).create(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o1700)).unwrap();
    assert!(remove_operator_dir(&dir, uid).is_err());
    assert!(dir.exists());
    fs::remove_dir_all(&dir).unwrap();

    DirBuilder::new().mode(0o700).create(&dir).unwrap();
    assert!(remove_operator_dir(&dir, uid.wrapping_add(1)).is_err());
    assert!(dir.exists());
    fs::remove_dir_all(&dir).unwrap();

    let target = home.join("target");
    DirBuilder::new().mode(0o700).create(&target).unwrap();
    fs::write(target.join("keep"), "data").unwrap();
    std::os::unix::fs::symlink(&target, &dir).unwrap();
    assert!(remove_operator_dir(&dir, uid).is_err());
    assert!(dir.is_symlink());
    assert!(target.join("keep").exists());
    fs::remove_file(&dir).unwrap();
    fs::remove_dir_all(home).unwrap();
}
