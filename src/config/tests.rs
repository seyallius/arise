use super::*;

const BASE: &str = "host_label = \"lab-01\"\nallowed_user_id = 42\nallowed_chat_id = 42\n";

#[test]
fn grouped_settings_match_legacy_settings_in_order() {
    let legacy = Config::parse(&format!(
        "{BASE}app_user = 'desktop'\n\
         service_units = ['xrdp.service', 'ssh.service']\n\
         [[apps]]\nlabel = 'Zen'\ndesktop_id = 'zen.desktop'\n\
         [[apps]]\nlabel = 'Editor'\ndesktop_id = 'editor.desktop'"
    ))
    .unwrap();
    let grouped = Config::parse(&format!(
        "{BASE}[systemd]\nservice_units = ['xrdp.service', 'ssh.service']\n\
         [apps]\nuser = 'desktop'\nentries = [\n\
         {{ label = 'Zen', desktop_id = 'zen.desktop' }},\n\
         {{ label = 'Editor', desktop_id = 'editor.desktop' }},\n]"
    ))
    .unwrap();
    assert_eq!(grouped.app_user, legacy.app_user);
    assert_eq!(grouped.apps, legacy.apps);
    assert_eq!(grouped.service_unit, legacy.service_unit);
    assert_eq!(grouped.service_units, legacy.service_units);

    let grouped = Config::parse(&format!("{BASE}[systemd]\nservice_unit = 'ssh.service'")).unwrap();
    assert_eq!(
        grouped.service_unit,
        Some(ServiceUnit::parse("ssh.service").unwrap())
    );
    assert!(grouped.service_units.is_empty());
}

#[test]
fn grouped_settings_reject_conflicts_and_unknown_fields() {
    for invalid in [
        "service_unit = 'ssh.service'\n[systemd]\nservice_unit = 'ssh.service'",
        "service_units = ['ssh.service']\n[systemd]\nservice_unit = 'ssh.service'",
        "[systemd]\nservice_unit = 'ssh.service'\nservice_units = ['ssh.service']",
        "[systemd]\nunits = ['ssh.service']",
        "[systemd]\nservice_units = []",
        "app_user = 'desktop'\n[apps]\nuser = 'desktop'\nentries = [{ label = 'Zen', desktop_id = 'zen.desktop' }]",
        "[apps]\nuser = 'desktop'\nentries = [{ label = 'Zen', desktop_id = 'zen.desktop' }]\n[[apps]]",
        "[apps]\nuser = 'desktop'\napp_user = 'desktop'\nentries = [{ label = 'Zen', desktop_id = 'zen.desktop' }]",
        "[apps]\nuser = 'desktop'\nentries = [{ label = 'Zen', desktop_id = 'zen.desktop', args = [] }]",
        "[apps]\nuser = 'desktop'\nentries = []",
    ] {
        assert!(Config::parse(&format!("{BASE}{invalid}")).is_err(), "accepted {invalid}");
    }
}

#[test]
fn service_list_is_bounded_unique_literal_and_exclusive() {
    let config = Config::parse(&format!(
        "{BASE}service_units = ['xrdp.service', 'worker@fallback.service']"
    ))
    .unwrap();
    assert!(config.service_unit.is_none());
    assert_eq!(
        config.restart_units()[1].as_str(),
        "worker@fallback.service"
    );
    for invalid in [
        "service_units = []",
        "service_units = ['xrdp.service', 'xrdp.service']",
        "service_units = ['xrdp*.service']",
        "service_units = ['worker@.service']",
        "service_unit = 'xrdp.service'\nservice_units = ['xrdp.service']",
    ] {
        assert!(Config::parse(&format!("{BASE}{invalid}")).is_err());
    }
    let names = (0..=MAX_SERVICE_UNITS)
        .map(|index| format!("'worker{index}.service'"))
        .collect::<Vec<_>>()
        .join(", ");
    assert!(Config::parse(&format!("{BASE}service_units = [{names}]")).is_err());
}

#[test]
fn parses_defaults_and_optional_fields() {
    let c = Config::parse(BASE).unwrap();
    assert_eq!((c.allowed_user_id, c.allowed_chat_id), (42, 42));
    assert!(!c.reboot_enabled && c.service_unit.is_none());
    assert_eq!(c.confirmation_ttl, Duration::from_secs(60));

    let c = Config::parse(&format!(
        "{BASE}service_unit = \"xrdp.service\"\nlock_user = \"desktop-01\"\nreboot_enabled = true\nconfirmation_ttl_secs = 15"
    ))
    .unwrap();
    assert_eq!(c.service_unit.unwrap().as_str(), "xrdp.service");
    assert!(c.reboot_enabled);
    assert_eq!(c.lock_user.as_deref(), Some("desktop-01"));
}

#[test]
fn telegram_api_url_is_optional_https_and_normalized() {
    assert!(Config::parse(BASE).unwrap().telegram_api_url.is_none());
    for (value, expected) in [
        ("https://tg.example.com", "https://tg.example.com"),
        ("https://tg.example.com/", "https://tg.example.com"),
        ("https://tg.example.com/api/", "https://tg.example.com/api"),
    ] {
        let config = Config::parse(&format!("{BASE}telegram_api_url = '{value}'")).unwrap();
        assert_eq!(config.telegram_api_url.as_deref(), Some(expected));
    }
    for bad in [
        "http://tg.example.com",
        "https://",
        "https://user@tg.example.com",
        "https://user:pass@tg.example.com",
        "https://tg.example.com?x=1",
        "https://tg.example.com#x",
        "tg.example.com",
        "",
    ] {
        assert!(
            Config::parse(&format!("{BASE}telegram_api_url = '{bad}'")).is_err(),
            "accepted {bad}"
        );
    }
}

#[test]
fn rejects_unknown_missing_and_malformed_fields() {
    for bad in [
        format!("{BASE}extra = 1"),
        "host_label = \"x\"\nallowed_user_id = 1".to_owned(),
        format!("{BASE}confirmation_ttl_secs = 14"),
        format!("{BASE}confirmation_ttl_secs = 121"),
        format!("{BASE}reboot_enabled = \"yes\""),
        format!("{BASE}lock_user = 1000"),
        format!("{BASE}lock_user = 'root'"),
        format!("{BASE}lock_user = 'arise'"),
        format!("{BASE}lock_user = ''"),
        format!("{BASE}lock_user = '1000'"),
        format!("{BASE}lock_user = '--all'"),
        format!("{BASE}lock_user = 'local user'"),
        format!("{BASE}lock_user = '{}'", "a".repeat(33)),
        BASE.replace("42\nallowed_chat", "\"42\"\nallowed_chat"),
        BASE.replace("lab-01", "two\\nlines"),
        BASE.replace("lab-01", ""),
        BASE.replace("lab-01", &"x".repeat(65)),
    ] {
        assert!(Config::parse(&bad).is_err(), "accepted: {bad}");
    }
}

#[test]
fn validates_unit_names() {
    for ok in ["xrdp.service", "getty@tty1.service", "a.b_c-d.service"] {
        assert!(ServiceUnit::parse(ok).is_ok(), "rejected {ok}");
    }
    for bad in [
        "xrdp",
        "xrdp.socket",
        ".service",
        "-x.service",
        "x*.service",
        "x?.service",
        "x y.service",
        "x\\x2d.service",
        "getty@.service",
        "a@b@c.service",
        "../x.service",
        "x.service ",
    ] {
        assert!(ServiceUnit::parse(bad).is_err(), "accepted {bad}");
    }
}

#[test]
fn profiles_are_strict_and_normalize_the_effective_api_url() {
    let profile = Profile::parse(
        "telegram_api_url = 'https://tg.example.com/api/'\nallowed_user_id = 1\nallowed_chat_id = 2\n",
    )
    .unwrap();
    assert_eq!(
        profile,
        Profile {
            telegram_api_url: "https://tg.example.com/api".into(),
            allowed_user_id: 1,
            allowed_chat_id: 2,
        }
    );
    assert_eq!(Profile::parse(&profile.render()).unwrap(), profile);
    for bad in [
        "allowed_user_id = 1\nallowed_chat_id = 2\n",
        "telegram_api_url = 'http://tg.example.com'\nallowed_user_id = 1\nallowed_chat_id = 2\n",
        "telegram_api_url = 'https://tg.example.com'\nallowed_user_id = 1\nallowed_chat_id = 2\nextra = 3\n",
        "telegram_api_url = 'https://tg.example.com'\nallowed_user_id = 1\n",
        "telegram_api_url = 'https://tg.example.com'\nallowed_user_id = '1'\nallowed_chat_id = 2\n",
    ] {
        assert!(Profile::parse(bad).is_err(), "accepted {bad}");
    }
}

#[test]
fn apps_require_a_literal_account_and_desktop_ids() {
    let app = "[[apps]]\nlabel = 'GoLand'\ndesktop_id = 'jetbrains-goland.desktop'\n";
    let enabled = format!("{BASE}app_user = 'desktop'\n{app}");
    assert_eq!(Config::parse(&enabled).unwrap().apps[0].label, "GoLand");
    for bad in [
        format!("{BASE}{app}"),
        format!("{BASE}app_user = 'desktop'"),
        format!("{enabled}{app}"),
        enabled.replace("'desktop'", "'root'"),
        enabled.replace("jetbrains-goland.desktop", "../../goland.desktop"),
        enabled.replace("jetbrains-goland.desktop", "goland*.desktop"),
        enabled.replace("jetbrains-goland.desktop", "--goland.desktop"),
        format!("{enabled}args = ['--profile']"),
    ] {
        assert!(Config::parse(&bad).is_err(), "accepted {bad}");
    }
}
