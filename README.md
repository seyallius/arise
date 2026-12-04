# arise
Wakey Wakey Igris~ A lightweight Rust-based Linux recovery agent controlled through a private Telegram bot. Monitor, manage, and revive remote machines without requiring VPN access or inbound connections.

`arise daemon` runs as a systemd service, independent of desktop login. It long-polls the Telegram Bot API over outbound HTTPS and accepts commands from exactly one user in one private chat. That gives you a second recovery path when a remote desktop session goes black. It has no inbound ports, webhooks, database or Docker.

## Commands

| Command | Effect |
| --- | --- |
| `/start`, `/help` | List commands and which actions are enabled |
| `/status` | Host label, daemon version and uptime, OS uptime, boot time, and the configured service state |
| `/uptime` | OS uptime from `/proc/uptime` |
| `/restart_service` (or `/restart-service`) | Restart the one configured system service |
| `/restart` | Request a reboot. The reply contains a one-time `/confirm CODE` that expires after `confirmation_ttl_secs` |
| `/confirm CODE` | Confirm the pending reboot |
| `/cancel` | Cancel the pending reboot |

Commands must be exact, with exact arguments. A `@botname` suffix is accepted only if it is this bot's name. Everything else is dropped silently: other users, other chats, group chats, bot senders, forwarded or edited messages, and messages older than 120 s or more than 30 s in the future. **The host clock must be synchronized** (systemd-timesyncd or chrony), or valid messages will look stale.

When the daemon starts, it discards everything already waiting in the queue. That means commands you sent while the host was down or the daemon was restarting are dropped. Resend them once `/status` answers. A successful reboot request does not prove that the desktop recovered: check with `/status` after the host comes back.

## Limits

The daemon needs outbound DNS and HTTPS to `api.telegram.org`. It cannot help in these cases:

- the host is frozen, powered off or offline;
- Telegram is unreachable from the host;
- systemd itself is wedged.

Keep a colleague or out-of-band power control as the last resort.

## Quick start (Ubuntu and Debian with systemd)

In Telegram, open **@BotFather**, send `/newbot`, and keep the token for a dedicated bot for this
host. From a trusted checkout, as your regular user, with Rust 1.88 or later:

```sh
cargo install --path . --locked
arise
```

If Cargo's bin directory isn't on `PATH`, run `~/.cargo/bin/arise` (or use your configured install
root). Registry installation and `cargo binstall` require publication; there is no published
package or release yet. `sh packaging/install.sh` delegates to the Cargo-installed CLI. The
wrapper checks `CARGO_INSTALL_ROOT` or `CARGO_HOME`, then `PATH` (skipping the deployed
`/usr/local/bin/arise`), then `~/.cargo/bin`. For a
custom root selected with `--root` or Cargo's `[install]` config, add its `bin` to `PATH` or
set `ARISE_CLI` to the absolute path of its `arise` executable.

Enter the hidden token and accept or edit the host label. Open the bot's private chat and send
the fresh challenge printed by the CLI. Keep other polling clients stopped and keep the
challenge private. The CLI derives the sender and chat IDs from that original message and saves
them with the label in `~/.arise/arise.toml`. The token is stored in
`~/.arise/telegram_bot_token`. Both files are mode 0600 and are published together in a
mode-0700 directory. Setup never replaces an existing `~/.arise`.

The CLI then requests sudo to install and start `arise.service` and enable it at boot. The
service runs under a dedicated non-login account from a root-owned copy at
`/usr/local/bin/arise` invoked as `/usr/local/bin/arise daemon`. systemd loads the token from a root-owned 0600 credential source;
changes under `~/.arise` only take effect when applied. Send `/status` and `/help` once startup
completes. Recovery actions start disabled.

Deployment requires **full administrator sudo trust**: it runs an embedded `/bin/sh` helper as
root and installs code from the Cargo build you invoked. Run only a trusted build, and don't
add a sudoers rule authorizing the helper shell for a restricted user. The exact sudoers
grants below are for the dedicated daemon account, separate from installation access.

### Settings and recovery actions

Edit `~/.arise/arise.toml` (see [the sample](packaging/arise.toml.sample)), then run `arise apply`.
This validates the configuration and deploys the settings and token. It restarts a running
service, or pauses and resumes a scheduled automatic restart (for example, during a crash
loop after token rotation). It leaves a stopped service stopped and preserves boot enablement
and recovery grants.

To opt into recovery, set `service_unit` to the installed system service to restart and/or
`reboot_enabled = true` in the same file, then explicitly run `arise apply --recovery`. The CLI
validates the full sudoers policy, confirms it includes the managed file, and compares the
daemon account's effective `sudo -l` permissions to the selected exact commands without
executing them. If this check is unavailable or finds additional grants, apply fails. Use
the same command after removing `service_unit` or setting `reboot_enabled = false` to revoke
the corresponding grant. Disable recovery before changing the paired user or chat.

A service in a user session (for example a per-user remote desktop) is not a system service and needs a separate design.

### Updates and existing installs

From the newer trusted checkout:

```sh
cargo install --path . --locked
~/.cargo/bin/arise update
```

Use your configured Cargo install root if it differs from `~/.cargo`; the command must run
from the newly installed Cargo copy.

`arise update` replaces the root-owned executable and restarts a running service or one
waiting for an automatic restart. Other transitional states are rejected; retry after they
settle.
It preserves boot enablement, config, token, and sudoers files. For a complete legacy install
using the shipped unit, it installs `/usr/local/bin/arise`, switches the unit to `arise daemon`
and reloads systemd. It leaves the old `/usr/local/bin/arised` executable in place; an
administrator can retire that exact file after verifying the migration and checking for other
consumers. Customized units, drop-ins, unsafe ownership, a partial installation, or an occupied
destination during migration cause the update to stop. For settings
migration, seed the two local files
from the installed config and credential through your administrator, retaining their IDs,
actions and restrictive local permissions. Existing `/etc/sudoers.d/arise` grants are left
under administrator control; review and migrate them before using `apply --recovery`.

Cargo now installs only `arise`. If you still see `arised` in your Cargo install root from an
older local build, check `cargo install --list` for that root. If Cargo still lists that binary
under `arise`, use `cargo uninstall arise --bin arised` with the same install root. If Cargo no
longer tracks it, remove only that user-local `bin/arised` after confirming where it came from.

### Failed deployment and retry

- **First setup:** After a failed deployment with successful rollback, rerun `arise`. It
  reuses the saved pairing. If an older setup left an incomplete `~/.arise`, back it up by
  renaming the directory to an unused private location, then rerun setup. If setup was killed
  before publication, an unpublished `~/.arise-setup.*` directory may contain a token; remove
  it only after confirming the associated setup is no longer running.
- **Update or apply:** A reported deployment failure restores the previous installed files
  and, if a restart was attempted, tries to bring back the previously running service with
  those files, including if it was waiting for an automatic restart. Fix the issue and rerun
  the command. If the service remains stopped, inspect
  `journalctl -u arise.service`. Once ready to start it, run `arise update --restart`;
  ordinary `arise update` and `arise apply` leave a stopped service stopped.
- **Interrupted or incomplete rollback:** A power loss, forced kill, or failed rollback can
  leave root-owned `.arise-deploy.*` staging directories. An administrator should inspect
  the journal, service (`systemctl status arise.service`), and the paths reported by the CLI.
  For a failed fresh install, verify the files and account belong to that attempt before
  stopping/disabling the unit, backing up and retiring the partial system artifacts below,
  and rerunning `arise`. For an interrupted update or apply, stop the service before manually
  restoring `previous` (executable or grants) and `previous-config` / `previous-token` from
  their respective staging directories. During a legacy migration, `previous` in the
  systemd staging directory is the legacy unit; restore it with the original `arised`
  executable still in place, reload systemd, then retire only the new executable created
  by the failed migration. Preserve owners and modes, validate the full
  policy with `visudo -c`, and start the service only after the installed state is coherent.
  Staged credentials are private; keep backups protected as well.

## Operations

- **Logs:** run `journalctl -u arise.service -f`. Entries are structured (action, authorized IDs, update ID, outcome). They never contain the token, confirmation codes, chat text, raw HTTP errors or subprocess output.
- **Token rotation:**
  - In @BotFather, use `/revoke` (or `/token`).
  - Edit `~/.arise/telegram_bot_token` in place with a local editor; keep mode 0600.
  - Run `arise apply`. If the token is for a different bot, open its private chat again before sending commands.
- **Foreground development:** run `arise daemon --config ./arise.toml --token-file ./token`, with the token file at mode 0600.

### Troubleshooting

| Symptom | Cause / fix |
| --- | --- |
| `Telegram rejected the bot token` and the daemon exits | Wrong or revoked token; rotate it |
| `telegram conflict` warnings | A webhook is set on this bot, or another process polls the same token. Remove the other consumer; the daemon never changes webhook settings |
| No reply at all | Check the IDs, the chat type (must be private), clock sync, outbound HTTPS, and `journalctl` |
| `... failed` after a restart or reboot command | Check that the selected recovery action matches the exact sudoers grant |
| `timed out; it may have been accepted` | The command may still have taken effect. Check `/status` before retrying by hand |

### Rollback

```sh
sudo systemctl disable --now arise.service
sudo rm -f /etc/sudoers.d/arise-cli /etc/systemd/system/arise.service /usr/local/bin/arise
sudo rm -rf /etc/arise && sudo systemctl daemon-reload && sudo userdel arise
```

## Manual acceptance (approved host or disposable VM only)

Check each of these:

- [ ] The service is active after a reboot, without anyone logging in.
- [ ] It still answers after you log out of the desktop and with your VPN disconnected.
- [ ] `/status` and `/uptime` answer from the authorized account. Messages from another account or a group get no reply.
- [ ] Block outbound traffic to Telegram (for example with a firewall rule) and check that the logs show retries. Restore it, and `/status` answers again.
- [ ] `/restart_service` restarts the configured unit.
- [ ] `/restart`, then `/confirm CODE`, reboots the host. `/status` afterwards shows a new boot time.

Live deployment and any real reboot are for an authorized operator. Automated tests use fakes and never restart or reboot anything.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
systemd-analyze verify packaging/arise.service    # needs the binary installed at /usr/local/bin/arise
python3 tests/deploy.py                         # temporary paths and fake service/privilege commands
```
