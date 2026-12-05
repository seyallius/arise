//! Strict TOML configuration: parsing plus validation of the host label and service unit.

use serde::Deserialize;
use std::{ops::RangeInclusive, path::Path, time::Duration};

pub const DEFAULT_CONFIG_PATH: &str = "/etc/arise/arise.toml";
pub const MAX_CONFIG: u64 = 65_536;
const MAX_LABEL_CHARS: usize = 64;
const MAX_UNIT_LEN: usize = 255;
const MAX_SERVICE_UNITS: usize = 10;
const TTL_RANGE_SECS: RangeInclusive<u64> = 15..=120;
const DEFAULT_TTL_SECS: u64 = 60;

/// A validated, literal, instantiated system `.service` unit name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceUnit(String);

impl ServiceUnit {
    pub fn parse(name: &str) -> Result<Self, String> {
        let stem = name
            .strip_suffix(".service")
            .ok_or("service unit must end in .service")?;
        let allowed = |b: u8| b.is_ascii_alphanumeric() || b"._@-".contains(&b);
        if name.len() > MAX_UNIT_LEN
            || !name.bytes().all(allowed)
            || !stem.starts_with(|c: char| c.is_ascii_alphanumeric())
        {
            return Err(
                "service unit must be a literal unit name (letters, digits, . _ @ -)".into(),
            );
        }
        if stem.ends_with('@') || stem.matches('@').count() > 1 {
            return Err("service unit must be an instantiated unit, not a template".into());
        }
        Ok(Self(name.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub host_label: String,
    pub allowed_user_id: i64,
    pub allowed_chat_id: i64,
    pub service_unit: Option<ServiceUnit>,
    pub service_units: Vec<ServiceUnit>,
    pub lock_user: Option<String>,
    pub app_user: Option<String>,
    pub apps: Vec<App>,
    pub reboot_enabled: bool,
    pub confirmation_ttl: Duration,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read config {}: {e}", path.display()))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let mut raw: RawConfig =
            toml::from_str(text).map_err(|e| format!("invalid config: {e}"))?;
        merge_systemd_table(&mut raw)?;
        let apps = take_apps(&mut raw)?;
        validate_label(&raw.host_label)?;
        if !TTL_RANGE_SECS.contains(&raw.confirmation_ttl_secs) {
            return Err(format!(
                "confirmation_ttl_secs must be {}-{}",
                TTL_RANGE_SECS.start(),
                TTL_RANGE_SECS.end()
            ));
        }
        let service_unit = raw
            .service_unit
            .as_deref()
            .map(ServiceUnit::parse)
            .transpose()?;
        let service_units = parse_service_units(raw.service_units, service_unit.is_some())?;
        for (field, user) in [("lock_user", &raw.lock_user), ("app_user", &raw.app_user)] {
            if user.as_deref().is_some_and(|name| !valid_account(name)) {
                return Err(format!("{field} must be a literal non-root desktop account (lowercase letters, digits, _ or -; starts with a letter or _)"));
            }
        }
        if raw.app_user.is_some() == apps.is_empty() || apps.len() > 10 {
            return Err("configure an app user together with 1-10 apps".into());
        }
        validate_apps(&apps)?;
        Ok(Self {
            host_label: raw.host_label,
            allowed_user_id: raw.allowed_user_id,
            allowed_chat_id: raw.allowed_chat_id,
            service_unit,
            service_units,
            lock_user: raw.lock_user,
            app_user: raw.app_user,
            apps,
            reboot_enabled: raw.reboot_enabled,
            confirmation_ttl: Duration::from_secs(raw.confirmation_ttl_secs),
        })
    }

    pub fn restart_units(&self) -> &[ServiceUnit] {
        match &self.service_unit {
            Some(unit) => std::slice::from_ref(unit),
            None => &self.service_units,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    host_label: String,
    allowed_user_id: i64,
    allowed_chat_id: i64,
    service_unit: Option<String>,
    service_units: Option<Vec<String>>,
    systemd: Option<RawSystemd>,
    lock_user: Option<String>,
    app_user: Option<String>,
    apps: Option<RawApps>,
    #[serde(default)]
    reboot_enabled: bool,
    #[serde(default = "default_ttl_secs")]
    confirmation_ttl_secs: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSystemd {
    service_unit: Option<String>,
    service_units: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawApps {
    Grouped(GroupedApps),
    Legacy(Vec<App>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupedApps {
    user: String,
    entries: Vec<App>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub label: String,
    pub desktop_id: String,
}

fn merge_systemd_table(raw: &mut RawConfig) -> Result<(), String> {
    let Some(systemd) = raw.systemd.take() else {
        return Ok(());
    };
    if raw.service_unit.is_some() || raw.service_units.is_some() {
        return Err("configure service settings at the top level or in [systemd]".into());
    }
    raw.service_unit = systemd.service_unit;
    raw.service_units = systemd.service_units;
    Ok(())
}

/// Accepts both the grouped `[apps]` table and the legacy top-level app list.
fn take_apps(raw: &mut RawConfig) -> Result<Vec<App>, String> {
    match raw.apps.take() {
        Some(RawApps::Grouped(apps)) => {
            if raw.app_user.is_some() {
                return Err("configure the app user at the top level or in [apps]".into());
            }
            raw.app_user = Some(apps.user);
            Ok(apps.entries)
        }
        Some(RawApps::Legacy(apps)) => Ok(apps),
        None => Ok(Vec::new()),
    }
}

fn parse_service_units(
    names: Option<Vec<String>>,
    has_legacy_unit: bool,
) -> Result<Vec<ServiceUnit>, String> {
    let Some(names) = names else {
        return Ok(Vec::new());
    };
    if has_legacy_unit {
        return Err("configure only one of service_unit and service_units".into());
    }
    if !(1..=MAX_SERVICE_UNITS).contains(&names.len()) {
        return Err(format!(
            "service_units must contain 1-{MAX_SERVICE_UNITS} units"
        ));
    }
    let mut units = Vec::new();
    for name in names {
        let unit = ServiceUnit::parse(&name)?;
        if units.contains(&unit) {
            return Err("service_units must contain unique units".into());
        }
        units.push(unit);
    }
    Ok(units)
}

fn validate_apps(apps: &[App]) -> Result<(), String> {
    for (index, app) in apps.iter().enumerate() {
        validate_label(&app.label).map_err(|_| "invalid app label")?;
        if !valid_desktop_id(&app.desktop_id)
            || apps[..index]
                .iter()
                .any(|other| other.desktop_id == app.desktop_id || other.label == app.label)
        {
            return Err("apps must have unique labels and literal .desktop IDs".into());
        }
    }
    Ok(())
}

fn valid_account(name: &str) -> bool {
    name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
        && !matches!(name, "root" | "arise")
}

pub(crate) fn valid_desktop_id(id: &str) -> bool {
    id.len() <= 128
        && id.strip_suffix(".desktop").is_some_and(|stem| {
            stem.starts_with(|c: char| c.is_ascii_alphanumeric())
                && stem
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

fn default_ttl_secs() -> u64 {
    DEFAULT_TTL_SECS
}

pub(crate) fn validate_label(label: &str) -> Result<(), String> {
    let chars = label.chars().count();
    if chars == 0
        || chars > MAX_LABEL_CHARS
        || label.trim() != label
        || label.chars().any(char::is_control)
    {
        return Err(format!(
            "host_label must be 1-{MAX_LABEL_CHARS} printable characters on one line"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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

        let grouped =
            Config::parse(&format!("{BASE}[systemd]\nservice_unit = 'ssh.service'")).unwrap();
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
}
