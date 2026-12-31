use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arise"))
        .args(args)
        // Help must work without operator files or credentials.
        .env_remove("HOME")
        .env_remove("CREDENTIALS_DIRECTORY")
        .output()
        .unwrap()
}

fn help(args: &[&str]) -> String {
    let output = run(args);
    assert!(output.status.success(), "{args:?}: {output:?}");
    assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn displays_root_and_public_command_help() {
    let root = help(&["help"]);
    assert_eq!(root, help(&["--help"]));
    assert_eq!(root, help(&["-h"]));
    assert!(root.contains("With no arguments, arise runs setup"));

    for (command, detail) in [
        ("setup", "Initial setup requires recovery actions disabled"),
        ("enable", "start it now"),
        ("update", "--restart"),
        ("self-update", "--check"),
        ("self-update", "--restart"),
        ("self-uninstall", "--dry-run"),
        ("self-uninstall", "--purge"),
        ("apply", "--recovery"),
        ("backend", "add NAME"),
        ("switch", "switch NAME"),
        ("logs", "--export"),
        ("daemon", "--token-file PATH"),
        ("help", "Show root help by default"),
    ] {
        assert!(root
            .lines()
            .any(|line| line.starts_with(&format!("  {command} "))));
        let text = help(&["help", command]);
        assert!(text.starts_with(&format!("Usage: arise {command}")));
        assert!(text.contains(detail));
        assert_eq!(text, help(&[command, "--help"]));
        assert_eq!(text, help(&[command, "-h"]));
    }
}

#[test]
fn rejects_invalid_self_management_flags_without_echoing_them() {
    for (args, detail) in [
        (
            &["self-update", "--check", "--restart"][..],
            "cannot combine",
        ),
        (
            &["self-update", "--bogus", "SECRET"],
            "Usage: arise self-update",
        ),
        (
            &["self-update", "--check", "--check"],
            "Usage: arise self-update",
        ),
        (
            &["self-uninstall", "--bogus", "SECRET"],
            "Usage: arise self-uninstall",
        ),
        (
            &["self-uninstall", "--purge", "--purge"],
            "Usage: arise self-uninstall",
        ),
    ] {
        let output = run(args);
        assert!(!output.status.success(), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(detail), "{args:?}: {stderr}");
        for stream in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains("SECRET"));
        }
    }
}

#[test]
fn rejects_unknown_and_internal_help_targets_without_echoing_arguments() {
    for args in [
        &["help", "123456:SECRET"][..],
        &["help", "--lock-session"],
        &["--lock-session", "--help"],
        &["--check-apply", "--help"],
        &["--check-switch", "--help"],
        &["daemon", "--config", "--help", "123456:SECRET"],
        &["daemon", "--token-file", "-h", "123456:SECRET"],
    ] {
        let output = run(args);
        assert!(!output.status.success(), "{args:?}: {output:?}");
        for stream in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains("SECRET"));
        }
    }
}
