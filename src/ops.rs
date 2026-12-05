//! Linux host operations: `/proc/uptime`, `systemctl show`, and the fixed privileged argv.
//! Behind [`HostOps`] so tests assert exact argv on a fake and never run a real mutation.

use crate::config::ServiceUnit;
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

pub const SUDO: &str = "/usr/bin/sudo";
pub const SYSTEMCTL: &str = "/usr/bin/systemctl";
pub const LOCK_HELPER: &str = "--lock-session";
pub const APP_HELPER: &str = "--launch-app";
const ARISE_BIN: &str = "/usr/local/bin/arise";
const PROC_UPTIME: &str = "/proc/uptime";
const MUTATION_TIMEOUT: Duration = Duration::from_secs(30);
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_QUERY_OUTPUT: u64 = 4096;
const MAX_STATE_LEN: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpError {
    Unavailable,
    Failed,
    TimedOut,
}

pub fn restart_argv(unit: &ServiceUnit) -> Vec<String> {
    [SUDO, "-n", "--", SYSTEMCTL, "restart", "--", unit.as_str()]
        .map(String::from)
        .to_vec()
}

pub fn reboot_argv() -> Vec<String> {
    [SUDO, "-n", "--", SYSTEMCTL, "reboot"]
        .map(String::from)
        .to_vec()
}

pub fn lock_argv() -> Vec<String> {
    [SUDO, "-n", "--", ARISE_BIN, LOCK_HELPER]
        .map(String::from)
        .to_vec()
}

pub fn app_argv(desktop_id: &str) -> Vec<String> {
    [
        SUDO,
        "-n",
        "--",
        ARISE_BIN,
        APP_HELPER,
        desktop_id,
    ]
    .map(String::from)
    .to_vec()
}

pub trait HostOps {
    async fn os_uptime(&self) -> Result<Duration, OpError>;
    async fn service_state(&self, unit: &ServiceUnit) -> Result<String, OpError>;
    /// Runs one fixed argv once. Output is discarded; never retried.
    async fn run_mutation(&self, argv: &[String]) -> Result<(), OpError>;
}

pub struct LinuxOps;

impl HostOps for LinuxOps {
    async fn os_uptime(&self) -> Result<Duration, OpError> {
        let text = tokio::fs::read_to_string(PROC_UPTIME)
            .await
            .map_err(|_| OpError::Unavailable)?;
        parse_uptime(&text).ok_or(OpError::Unavailable)
    }

    async fn service_state(&self, unit: &ServiceUnit) -> Result<String, OpError> {
        let mut child = Command::new(SYSTEMCTL)
            .args([
                "show",
                "--property=ActiveState,SubState",
                "--",
                unit.as_str(),
            ])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| OpError::Unavailable)?;
        let stdout = child.stdout.take().ok_or(OpError::Unavailable)?;
        let mut out = String::new();
        let read = async {
            stdout
                .take(MAX_QUERY_OUTPUT)
                .read_to_string(&mut out)
                .await?;
            child.wait().await
        };
        let status = timeout(QUERY_TIMEOUT, read)
            .await
            .map_err(|_| OpError::TimedOut)?
            .map_err(|_| OpError::Failed)?;
        if !status.success() {
            return Err(OpError::Failed);
        }
        parse_service_state(&out).ok_or(OpError::Failed)
    }

    async fn run_mutation(&self, argv: &[String]) -> Result<(), OpError> {
        let (program, args) = argv.split_first().ok_or(OpError::Failed)?;
        let mut child = Command::new(program)
            .args(args)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| OpError::Unavailable)?;
        match timeout(MUTATION_TIMEOUT, child.wait()).await {
            Err(_) => Err(OpError::TimedOut),
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(_) => Err(OpError::Failed),
        }
    }
}

fn parse_uptime(text: &str) -> Option<Duration> {
    let secs: f64 = text.split_whitespace().next()?.parse().ok()?;
    (secs.is_finite() && secs >= 0.0).then(|| Duration::from_secs_f64(secs))
}

/// Turns `ActiveState=active\nSubState=running` into `active (running)`, refusing odd values.
fn parse_service_state(text: &str) -> Option<String> {
    let value = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .filter(|v| !v.is_empty() && v.len() <= MAX_STATE_LEN)
            .filter(|v| v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    };
    Some(format!(
        "{} ({})",
        value("ActiveState")?,
        value("SubState")?
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_privileged_argv() {
        let unit = ServiceUnit::parse("xrdp.service").unwrap();
        assert_eq!(
            restart_argv(&unit),
            [
                "/usr/bin/sudo",
                "-n",
                "--",
                "/usr/bin/systemctl",
                "restart",
                "--",
                "xrdp.service"
            ]
        );
        assert_eq!(
            reboot_argv(),
            ["/usr/bin/sudo", "-n", "--", "/usr/bin/systemctl", "reboot"]
        );
    }

    #[test]
    fn parses_proc_uptime() {
        assert_eq!(
            parse_uptime("12345.67 54321.00\n"),
            Some(Duration::from_secs_f64(12345.67))
        );
        for bad in ["", "abc 1", "-1 2", "NaN 1", "inf 1"] {
            assert_eq!(parse_uptime(bad), None, "{bad}");
        }
    }

    #[test]
    fn parses_service_state() {
        assert_eq!(
            parse_service_state("ActiveState=active\nSubState=running\n").as_deref(),
            Some("active (running)")
        );
        assert_eq!(parse_service_state("ActiveState=active\n"), None);
        assert_eq!(parse_service_state("ActiveState=a b\nSubState=x\n"), None);
    }
}
