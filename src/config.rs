//! Strict TOML configuration: parsing plus validation of the host label and service unit.

use reqwest::Url;
use serde::Deserialize;
use std::{ops::RangeInclusive, path::Path, time::Duration};

pub const DEFAULT_CONFIG_PATH: &str = "/etc/arise/arise.toml";
pub const DEFAULT_API_URL: &str = "https://api.telegram.org";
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
    pub telegram_api_url: Option<String>,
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
        let telegram_api_url = raw
            .telegram_api_url
            .as_deref()
            .map(normalize_api_url)
            .transpose()?;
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
            telegram_api_url,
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

/// Backend-only fields stored in an operator profile under `~/.arise/backends`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub telegram_api_url: String,
    pub allowed_user_id: i64,
    pub allowed_chat_id: i64,
}

impl Profile {
    pub fn parse(text: &str) -> Result<Self, String> {
        let raw: RawProfile =
            toml::from_str(text).map_err(|e| format!("invalid backend profile: {e}"))?;
        Ok(Self {
            telegram_api_url: normalize_api_url(&raw.telegram_api_url)?,
            allowed_user_id: raw.allowed_user_id,
            allowed_chat_id: raw.allowed_chat_id,
        })
    }

    pub fn from_config(config: &Config) -> Self {
        Self {
            telegram_api_url: config
                .telegram_api_url
                .clone()
                .unwrap_or_else(|| DEFAULT_API_URL.to_owned()),
            allowed_user_id: config.allowed_user_id,
            allowed_chat_id: config.allowed_chat_id,
        }
    }

    pub fn render(&self) -> String {
        let url = toml::Value::String(self.telegram_api_url.clone());
        format!(
            "telegram_api_url = {url}\nallowed_user_id = {}\nallowed_chat_id = {}\n",
            self.allowed_user_id, self.allowed_chat_id
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfile {
    telegram_api_url: String,
    allowed_user_id: i64,
    allowed_chat_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    host_label: String,
    allowed_user_id: i64,
    allowed_chat_id: i64,
    telegram_api_url: Option<String>,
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

/// An absolute https Bot API base with no credentials, query or fragment.
pub(crate) fn normalize_api_url(input: &str) -> Result<String, String> {
    let invalid = || {
        "telegram_api_url must be an absolute https URL without credentials, query or fragment"
            .to_owned()
    };
    let url = Url::parse(input).map_err(|_| invalid())?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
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
mod tests;
