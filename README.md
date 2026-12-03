# arise
Wakey Wakey Igris~ A lightweight Rust-based Linux recovery agent controlled through a private Telegram bot. Monitor, manage, and revive remote machines without requiring VPN access or inbound connections.

`arised` runs as a systemd service, independent of desktop login. It long-polls the Telegram Bot API over outbound HTTPS and accepts commands from exactly one user in one private chat. That gives you a second recovery path when a remote desktop session goes black. It has no inbound ports, webhooks, database or Docker.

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

When the daemon starts, it discards everything already waiting in the queue. That means commands you sent while the host was down or `arised` was restarting are dropped. Resend them once `/status` answers. A successful reboot request does not prove that the desktop recovered: check with `/status` after the host comes back.

## Limits

`arised` needs outbound DNS and HTTPS to `api.telegram.org`. It cannot help in these cases:

- the host is frozen, powered off or offline;
- Telegram is unreachable from the host;
- systemd itself is wedged.

Keep a colleague or out-of-band power control as the last resort.

## Install / update (Ubuntu and Debian, x86_64)

There is currently no published release, signed artifact, or release-verification key. Do not pipe
an installer from the network into a root shell: obtain and review this repository from a source
you trust. Build the binary yourself on a trusted machine with Rust:

```sh
cargo build --locked --release        # binary at target/release/arised
mkdir -p /tmp/arise-artifact
install -m 0755 target/release/arised /tmp/arise-artifact/arised
install -m 0644 packaging/arise.service /tmp/arise-artifact/arise.service
install -m 0644 packaging/arise.toml.sample /tmp/arise-artifact/arise.toml.sample
sudo sh packaging/install.sh /tmp/arise-artifact
```

The installer requires explicit root invocation, rejects non-x86_64 hosts and requires all three
artifacts. It creates a missing config from the disabled-actions sample, but never overwrites an
existing config, token, or sudoers file. Updates replace only the executable and service unit;
existing credentials, config, and privilege grants are preserved. It does not create or enable
sudoers grants, enable the service, or start an inactive service. If `arise.service` was active
before installation/update, it is restarted after the files are installed and systemd is reloaded;
otherwise it is left stopped and is not started. The installer proceeds only when the service is
explicitly `inactive` or `failed`; transitional, unknown, empty, and unrecognized states abort before
changing system files. Review the script and artifacts before running it with root permissions.

1. **Create the bot.** In Telegram, open @BotFather, send `/newbot`, and keep the token secret. Use one dedicated bot per host.
2. **Store the token** as a root-owned 0600 file. systemd passes it to the daemon as the `telegram_bot_token` credential, so the token never appears in arguments or shell history:
   ```sh
   sudo install -o root -g root -m 0600 /dev/null /etc/arise/telegram_bot_token
   sudoedit /etc/arise/telegram_bot_token     # paste the token, save
   ```
3. **Find your IDs** without a third-party bot. Keep `arised` stopped, because a running daemon consumes and discards updates.
   - Send any message to your bot in a private chat.
   - Read it back with `curl` from your own shell. The `-K` option reads the URL from a file, so the token stays out of process arguments:
     ```sh
     sudo sh -c 'printf "url = \"https://api.telegram.org/bot%s/getUpdates\"\n" "$(cat /etc/arise/telegram_bot_token)"' | curl -s -K -
     ```
    - In the returned JSON, find the update for the message you just sent: use `result[].message.from.id` for `allowed_user_id` and `result[].message.chat.id` for `allowed_chat_id`. These are numeric IDs (including a possibly negative chat ID); copy the values exactly. For a private chat, the two IDs are normally equal.
   - Edit `host_label` in `/etc/arise/arise.toml`.
4. **Set your host label and IDs** in `/etc/arise/arise.toml`; leave `service_unit` unset and `reboot_enabled = false` to start with every action disabled.
   ```sh
   sudo systemctl daemon-reload
   sudo systemctl enable --now arise.service
   ```
   Send `/status` and `/help` and check the replies.
5. **Enable only the actions you need.**
   - Set `service_unit` to an installed system service (check with `systemctl status <unit>`), and/or set `reboot_enabled = true`.
    - Render the sudoers template, remove every grant for an action that remains disabled, and verify that the rendered file contains **only grants for enabled actions** before validating or installing it:
     ```sh
     sed 's/@SERVICE_UNIT@/xrdp.service/' packaging/arise.sudoers.in > /tmp/arise.sudoers
     sudoedit /tmp/arise.sudoers        # delete lines for disabled actions
     sudo visudo -cf /tmp/arise.sudoers && sudo install -o root -g root -m 0440 /tmp/arise.sudoers /etc/sudoers.d/arise
     sudo systemctl restart arise.service
     ```
   - Check that `/usr/bin/sudo` and `/usr/bin/systemctl` exist at those paths on the target.
   - Check the grants from the service account without running either action: `sudo -l -U arise`.

A service in a user session (for example a per-user remote desktop) is not a system service and needs a separate design.

## Operations

- **Logs:** run `journalctl -u arise.service -f`. Entries are structured (action, authorized IDs, update ID, outcome). They never contain the token, confirmation codes, chat text, raw HTTP errors or subprocess output.
- **Token rotation:**
  - In @BotFather, use `/revoke` (or `/token`).
  - Write the new token into `/etc/arise/telegram_bot_token`.
  - Run `sudo systemctl restart arise.service`.
- **Foreground development:** run `arised --config ./arise.toml --token-file ./token`, with the token file at mode 0600.

### Troubleshooting

| Symptom | Cause / fix |
| --- | --- |
| `Telegram rejected the bot token` and the daemon exits | Wrong or revoked token; rotate it |
| `telegram conflict` warnings | A webhook is set on this bot, or another process polls the same token. Remove the other consumer; `arised` never changes webhook settings |
| No reply at all | Check the IDs, the chat type (must be private), clock sync, outbound HTTPS, and `journalctl` |
| `... failed` after a restart or reboot command | The sudoers grant is missing or doesn't match; re-run step 6 |
| `timed out; it may have been accepted` | The command may still have taken effect. Check `/status` before retrying by hand |

### Rollback

```sh
sudo systemctl disable --now arise.service
sudo rm -f /etc/sudoers.d/arise /etc/systemd/system/arise.service /usr/local/bin/arised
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
systemd-analyze verify packaging/arise.service    # needs the binary installed at /usr/local/bin/arised
```
