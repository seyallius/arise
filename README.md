# arise

Wakey Wakey Igris~ A lightweight Rust-based Linux recovery agent controlled through a private Telegram bot. Monitor, manage, and revive remote machines without requiring VPN access or inbound connections.

`arise.service` runs independently of desktop login. It needs outbound DNS and HTTPS to `api.telegram.org` (configurable with `telegram_api_url`) and accepts commands from one authorized user in one private chat.

After discarding queued messages, each daemon start attempts to send a host-labeled ready message to the paired chat. If delivery fails, the daemon still polls. Resend anything you sent while the daemon was down or starting once it is ready. Send `/status` to check the running version and `/help` to see which actions are enabled.

For local CLI help, run `arise --help` or `arise help COMMAND`.

## First setup

1. Create a dedicated bot and keep its token: send `/newbot` to **@BotFather** in Telegram, or use your compatible server's bot flow.
2. On x86_64 Linux with systemd and glibc 2.35 or later (Ubuntu 22.04+ or Debian 12+), use [cargo-binstall](https://github.com/cargo-bins/cargo-binstall) to install the prebuilt `arise` executable, then run it as your regular user:

   ```sh
   cargo binstall --strategies crate-meta-data arise-recovery
   ~/.cargo/bin/arise
   ```

3. Keep other polling clients stopped. Enter the token at the hidden prompt, choose a host label, then send the CLI’s challenge in the bot’s private chat. Setup gets your user and chat IDs from that message. For a fresh Telegram-compatible server installation, pass its base URL with `~/.cargo/bin/arise setup --api-url https://example.com`.
4. Approve administrator sudo access when prompted to install, start, and enable `arise.service` at boot. Send `/status` and `/help`. Recovery actions start disabled.

To build from crates.io with Rust 1.88+, use `cargo install arise-recovery --locked` instead. See [installation alternatives](OPERATIONS.md#installation-alternatives) for manual downloads and custom paths. Native Windows is unsupported.

## Enable at boot

Setup enables and starts `arise.service`. To re-enable an existing managed installation and start it now, run `~/.cargo/bin/arise enable` as your regular user and approve the sudo prompt. The system service starts at boot before desktop login. For a new installation, run `~/.cargo/bin/arise setup` first.

## Update

To check for and install the latest GitHub release into an existing managed installation:

```sh
~/.cargo/bin/arise self-update --check
~/.cargo/bin/arise self-update
```

`self-update` uses the fixed repository [seyallius/arise](https://github.com/seyallius/arise), requires the release archive `arise-linux-x86_64.tar.gz` with a matching `sha256:` asset digest, verifies the archive, and deploys the extracted `arise` executable through the same sudo update flow. It preserves settings, recovery permissions, boot enablement and the service's running or stopped state; use `--restart` to start a stopped service. `--check` only prints the current and latest versions and makes no changes. Failed downloads, unverified archives and up-to-date releases make no changes. `--check` and `--restart` cannot be combined. See [self-update details](OPERATIONS.md#self-update).

You can also install the new user-local copy with your chosen installation method, then run `update` from that copy:

```sh
cargo binstall --strategies crate-meta-data arise-recovery
~/.cargo/bin/arise update
```

Update preserves settings and recovery permissions. An already stopped service stays stopped unless you use `update --restart`.
If Cargo reports an existing `arise` executable, see [upgrading from a local build](OPERATIONS.md#upgrading-from-a-local-build).

## Uninstall

Preview the exact system changes with `~/.cargo/bin/arise self-uninstall --dry-run`, then run `~/.cargo/bin/arise self-uninstall` as your regular user. It stops and disables the managed service, removes the shipped unit, managed executable, exact sudoers grants, configuration, token and dedicated account, and refuses customized units, drop-ins, unsafe ownership or ambiguous partial installations. Local `~/.arise` settings and logs are preserved unless you add `--purge`; purge asks for confirmation and removes only your own mode-0700 directory without following symlinks. The user-local CLI executable is outside the root deployment and is left in place; remove it separately with `cargo uninstall arise-recovery` if Cargo tracks it, or delete the cargo-binstall/manually downloaded copy. See [uninstall details](OPERATIONS.md#remove-a-standard-deployment).

## Change settings

Edit `~/.arise/arise.toml` using the [sample config](packaging/arise.toml.sample), then run `~/.cargo/bin/arise apply`. To enable recovery actions, set `service_units` in `[systemd]` for the `/restart_service` menu, `reboot_enabled = true` for confirmed reboots, or `lock_user` to your Linux desktop account for `/lock`, then run `~/.cargo/bin/arise apply --recovery`. Use `service_unit` instead of `service_units` for an immediate restart. Existing top-level service settings still work as an alternative to `[systemd]`. See [settings and recovery actions](OPERATIONS.md#settings-and-recovery-actions) for local service discovery. `/lock` requests a lock only when that account has a unique active local graphical session. Remove `lock_user` and apply with `--recovery` to revoke the grant.

For `/app`, set `user` and list the installed desktop `entries` in `[apps]` (for example, GoLand and Zen in the [sample config](packaging/arise.toml.sample)). Apply with `--recovery`, then send `/app`. Each button in the latest menu can be used once within 60 seconds of the menu being sent. The desktop account must already be logged in locally. See [desktop apps](OPERATIONS.md#desktop-apps) for prerequisites, legacy syntax and revocation.

## Switch Telegram backend

Save another bot backend without deploying it, then switch to it in one command:

```sh
~/.cargo/bin/arise backend add work --api-url https://tg.example.com
~/.cargo/bin/arise backend list
~/.cargo/bin/arise switch work
```

`backend add` asks for the token and pairs the new private chat, storing only the
backend fields and token under `~/.arise/backends` (`0700` directory, `0600`
files). Existing installs can add and switch without editing the TOML and token
by hand; `setup --api-url` remains the fresh-install path. On first use, an
existing `~/.arise/arise.toml` and `telegram_bot_token` are copied into a
`telegram` profile, leaving the originals in place and setting the active
pointer.

`switch` validates the target token, preserves all host and recovery settings,
and asks for explicit confirmation before changing paired user/chat IDs. It
deploys the executable, config, token and verified grants as one transaction
and restores the previous files and service on failure. Local `~/.arise` files
change only after deployment succeeds. Recovery settings cannot change during
a switch; use `apply --recovery` for those. See [backend profiles and
switching](OPERATIONS.md#switching-telegram-backends) for details.

See the [operator guide](OPERATIONS.md) for permissions, token rotation, legacy installs, and rollback. If the bot doesn’t reply, start with [troubleshooting](OPERATIONS.md#troubleshooting).

## Logs

Run `arise logs --export` as your regular user to save a private, on-demand snapshot at `~/.arise/arise.log`. For live logs, run `journalctl -u arise.service -f` with journal read access. See [log export details](OPERATIONS.md#logs).
