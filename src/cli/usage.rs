//! Help text for the local commands.

const ROOT_HELP: &str = "\
arise — Linux recovery agent controlled from a private Telegram chat

Usage: arise [COMMAND]
       arise help [COMMAND]

With no arguments, arise runs setup.

Commands:
  setup           Pair a private Telegram chat and install the boot service
  enable          Enable the installed service at boot and start it now
  update          Deploy this executable to an existing installation
  self-update     Download, verify and deploy the latest GitHub release
  self-uninstall  Remove the managed system installation
  apply           Deploy settings from ~/.arise
  backend         Manage saved Telegram backend profiles
  switch          Switch the active Telegram backend by profile name
  logs            Export a private snapshot of the arise.service journal
  daemon          Run the recovery daemon in the foreground
  help            Show help for arise or a command

Options:
  -h, --help  Show help (also available after each command)";

pub fn help(command: Option<&str>, args: &[String]) -> Option<&'static str> {
    let target = match (command?, args) {
        ("help" | "--help" | "-h", []) => return Some(ROOT_HELP),
        (command, [flag]) if matches!(flag.as_str(), "--help" | "-h") => command,
        ("help", [target]) => target.as_str(),
        _ => return None,
    };

    Some(match target {
        "help" => {
            "\
Usage: arise help [COMMAND]

Show root help by default, or show help for the named public command.

Options:
  -h, --help  Show this help"
        }
        "setup" => {
            "\
Usage: arise setup [--api-url URL]

Pair a private Telegram chat if ~/.arise does not exist, then install,
enable at boot and start arise.service. Initial setup requires recovery actions disabled.

Options:
  --api-url URL  Bot API base URL for a Telegram-compatible server
                 (default: https://api.telegram.org)"
        }
        "enable" => {
            "\
Usage: arise enable

Enable the existing managed arise.service at boot and start it now.
Use arise setup for a new installation."
        }
        "update" => {
            "\
Usage: arise update [--restart]

Deploy this executable to a complete installation and migrate a shipped legacy
unit if present. Preserve settings, credentials, recovery grants and boot
enablement. By default, restart a running service and leave a stopped one stopped.

Options:
  --restart  Restart the service, starting it even if it is stopped"
        }
        "self-update" => {
            "\
Usage: arise self-update [--check] [--restart]

Check the fixed GitHub repository seyallius/arise for the latest release,
verify the SHA-256 digest of arise-linux-x86_64.tar.gz and deploy its
arise executable to an existing managed installation. Settings, credentials
and recovery grants are preserved. By default, restart a running service and
leave a stopped one stopped. Offline or unverified updates make no changes.

Options:
  --check    Only print the current and latest versions; make no changes
  --restart  Restart the service, starting it even if it is stopped"
        }
        "self-uninstall" => {
            "\
Usage: arise self-uninstall [--dry-run] [--purge]

Remove the managed system installation, service and dedicated account.
Local ~/.arise settings, tokens and logs are preserved unless --purge is
given. Customized units, drop-ins, unsafe ownership and ambiguous partial
installations are refused with diagnostics.

Options:
  --dry-run  Print the exact planned system changes without making them
  --purge    After uninstalling, remove ~/.arise after typing yes to confirm"
        }
        "apply" => {
            "\
Usage: arise apply [--recovery]

Deploy ~/.arise/arise.toml and ~/.arise/telegram_bot_token to the installed
service. By default, reject changes to recovery settings and keep existing
grants. Restart a running service; leave a stopped one stopped.

Options:
  --recovery  Apply recovery settings and replace their CLI-managed grants"
        }
        "backend" => {
            "\
Usage: arise backend <COMMAND>

Manage saved Telegram backend profiles under ~/.arise/backends.

Commands:
  list                         List profiles and mark the active one
  add NAME [--api-url URL]     Pair and save a profile without deploying

The first profile filename is a lowercase name of 1-64 letters, digits, _ or -.
Legacy ~/.arise/arise.toml and telegram_bot_token are copied into the
`telegram` profile once, without changing the original files."
        }
        "switch" => {
            "\
Usage: arise switch NAME

Validate the saved profile and token, compose a target config that preserves
all host and recovery settings, deploy the executable, config and token in one
transaction, and update ~/.arise on success. Changing the paired user or chat
requires interactive confirmation. Recovery settings cannot change."
        }
        "logs" => {
            "\
Usage: arise logs --export

Options:
  --export  Save up to 1000 recent journal lines of arise.service to
            ~/.arise/arise.log (private, up to 4 MiB; replaces the previous snapshot)"
        }
        "daemon" => {
            "\
Usage: arise daemon [--config PATH] [--token-file PATH]

Run the recovery daemon in the foreground. Discard queued Telegram updates,
send a readiness notice and then poll for new updates.

Options:
  --config PATH      Configuration file (default: /etc/arise/arise.toml)
  --token-file PATH  Read the bot token from PATH (default: the systemd
                     credential telegram_bot_token in $CREDENTIALS_DIRECTORY)"
        }
        _ => return None,
    })
}
