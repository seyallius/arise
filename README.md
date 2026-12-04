# arise

Wakey Wakey Igris~ A lightweight Rust-based Linux recovery agent controlled through a private Telegram bot. Monitor, manage, and revive remote machines without requiring VPN access or inbound connections.

`arise.service` runs independently of desktop login. It needs outbound DNS and HTTPS to `api.telegram.org` and accepts commands from one authorized user in one private chat.

**Just updated?** Send `/status` in the bot’s private chat to check the running version, then `/help` to see which actions are enabled. Resend anything you sent while the daemon was down or starting: it discards queued messages on startup.

## First setup

1. In Telegram, send `/newbot` to **@BotFather** and keep the token for a dedicated bot for this host.
2. On Ubuntu or Debian with systemd and Rust 1.88+, run these commands as your regular user from a trusted checkout:

   ```sh
   cargo install --path . --locked
   ~/.cargo/bin/arise
   ```

3. Keep other polling clients stopped. Enter the token at the hidden prompt, choose a host label, then send the CLI’s challenge in the bot’s private chat. Setup gets your user and chat IDs from that message.
4. Approve administrator sudo access when prompted to install, start, and enable `arise.service` at boot. Send `/status` and `/help`. Recovery actions start disabled.

There is no published package or binary release. If you use a custom Cargo install root, replace `~/.cargo/bin/arise` with its `bin/arise` path throughout.

## Update

From the newer trusted checkout, install the new Cargo copy and run `update` from that copy:

```sh
cargo install --path . --locked
~/.cargo/bin/arise update
```

Update preserves settings and recovery permissions. An already stopped service stays stopped unless you use `update --restart`.

## Change settings

Edit `~/.arise/arise.toml` using the [sample config](packaging/arise.toml.sample), then run `~/.cargo/bin/arise apply`. To enable recovery, set `service_unit` to an installed system service and/or set `reboot_enabled = true`, then run `~/.cargo/bin/arise apply --recovery`.

See the [operator guide](OPERATIONS.md) for permissions, token rotation, legacy installs, and rollback. If the bot doesn’t reply, start with [troubleshooting](OPERATIONS.md#troubleshooting).
