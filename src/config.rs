//! Strict TOML configuration: parsing plus validation of the host label and service unit.

use serde::Deserialize;
use std::{ops::RangeInclusive, path::Path, time::Duration};

pub const DEFAULT_CONFIG_PATH: &str = "/etc/arise/arise.toml";
const MAX_LABEL_CHARS: usize = 64;
const MAX_UNIT_LEN: usize = 255;
const TTL_RANGE_SECS: RangeInclusive<u64> = 15..=120;
const DEFAULT_TTL_SECS: u64 = 60;

/// A validated, literal, instantiated system `.service` unit name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceUnit(String);

impl ServiceUnit {
    pub fn parse(name: &str) -> Result<Self, String> {
        let stem = name
            .strip_suffix(".service")
            .ok_or("service_unit must end in .service")?;
        let allowed = |b: u8| b.is_ascii_alphanumeric() || b"._@-".contains(&b);
        if name.len() > MAX_UNIT_LEN
            || !name.bytes().all(allowed)
            || !stem.starts_with(|c: char| c.is_ascii_alphanumeric())
        {
            return Err(
                "service_unit must be a literal unit name (letters, digits, . _ @ -)".into(),
            );
        }
        if stem.ends_with('@') || stem.matches('@').count() > 1 {
            return Err("service_unit must be an instantiated unit, not a template".into());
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
        let raw: RawConfig = toml::from_str(text).map_err(|e| format!("invalid config: {e}"))?;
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
        Ok(Self {
            host_label: raw.host_label,
            allowed_user_id: raw.allowed_user_id,
            allowed_chat_id: raw.allowed_chat_id,
            service_unit,
            reboot_enabled: raw.reboot_enabled,
            confirmation_ttl: Duration::from_secs(raw.confirmation_ttl_secs),
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    host_label: String,
    allowed_user_id: i64,
    allowed_chat_id: i64,
    service_unit: Option<String>,
    #[serde(default)]
    reboot_enabled: bool,
    #[serde(default = "default_ttl_secs")]
    confirmation_ttl_secs: u64,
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
    fn parses_defaults_and_optional_fields() {
        let c = Config::parse(BASE).unwrap();
        assert_eq!((c.allowed_user_id, c.allowed_chat_id), (42, 42));
        assert!(!c.reboot_enabled && c.service_unit.is_none());
        assert_eq!(c.confirmation_ttl, Duration::from_secs(60));

        let c = Config::parse(&format!(
            "{BASE}service_unit = \"xrdp.service\"\nreboot_enabled = true\nconfirmation_ttl_secs = 15"
        ))
        .unwrap();
        assert_eq!(c.service_unit.unwrap().as_str(), "xrdp.service");
        assert!(c.reboot_enabled);
    }

    #[test]
    fn rejects_unknown_missing_and_malformed_fields() {
        for bad in [
            format!("{BASE}extra = 1"),
            "host_label = \"x\"\nallowed_user_id = 1".to_owned(),
            format!("{BASE}confirmation_ttl_secs = 14"),
            format!("{BASE}confirmation_ttl_secs = 121"),
            format!("{BASE}reboot_enabled = \"yes\""),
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
}
