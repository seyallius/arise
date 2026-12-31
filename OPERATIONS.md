# Operator guide

See the [README](README.md) for first setup, updates, and everyday configuration. Run setup,
update, self-update, self-uninstall, apply, backend, and switch through your user-local `arise`
(by default `~/.cargo/bin/arise` for Cargo).

## Installation alternatives

- **Cargo Binstall:** `cargo binstall --strategies crate-meta-data arise-recovery` downloads
  the GitHub release binary on x86_64 GNU/Linux, using metadata published from v0.2.1 onward.
  If the release archive is unavailable, the command fails without compiling. Use the source
  install below or retry once the archive is published. Then run setup or `update` from
  the new user-local `arise` as described in the README.
- **Manual download:** Download `arise-linux-x86_64.tar.gz` from
  [GitHub Releases](https://github.com/seyallius/arise/releases) and extract it with
  `tar -xzf arise-linux-x86_64.tar.gz`. Run `./arise-linux-x86_64/arise` from the directory
  where you extracted it. For updates, run the newer extracted executable with `update`.
  The archive targets x86_64 systemd Linux with glibc 2.35 or later (Ubuntu 22.04 or later,
  or Debian 12 or later).
- **Source build:** With Rust 1.88+, run `cargo install arise-recovery --locked` from crates.io
  or `cargo install --path . --locked` from a trusted checkout. Both install the `arise` executable.
- **Custom install location:** Replace `~/.cargo/bin/arise` in the examples with the path
  to your user-local executable.

### Upgrading from a local build

Older checkouts installed `arise` under a Cargo package also named `arise`. If Cargo reports
that package already owns the `arise` executable, confirm it is your previous local build
with `cargo install --list` (using the same install root). Then replace it using
`cargo install arise-recovery --locked --force` and run the new `arise update`.

## Commands

| Command | Effect |
| --- | --- |
| `/start`, `/help` | List commands and which actions are enabled |
| `/status` | Host label, daemon version and uptime, OS uptime, boot time, and the configured service state |
| `/uptime` | OS uptime from `/proc/uptime` |
| `/restart_service` (or `/restart-service`) | Choose a configured system service to restart, or immediately restart the legacy single service |
| `/lock` | Ask logind to lock the configured account's unique active local graphical session |
| `/app` | Offer single-use buttons for configured desktop apps |
| `/restart` | Request a reboot. The reply contains a one-time `/confirm CODE` that expires after `confirmation_ttl_secs` |
| `/confirm CODE` | Confirm the pending reboot |
| `/cancel` | Cancel the pending reboot |

The bot handles original text commands and app-menu button presses from the configured user in the configured private chat. It drops commands older than 120 seconds or more than 30 seconds in the future. **The host clock must be synchronized** (systemd-timesyncd or chrony), or valid messages may be dropped.

An optional `@botname` suffix must match this bot's name; commands addressed to another bot get no reply. For authorized messages, a recognized command with missing or extra arguments gets a usage reply. An unknown command gets a hint to send `/help`.

A successful reboot request does not prove that the desktop recovered: check with `/status` after the host comes back.

## Limits

The daemon needs outbound DNS and HTTPS to `api.telegram.org` by default. Use a Telegram-compatible https server through `arise setup --api-url URL` on a fresh install, or `arise backend add NAME --api-url URL` followed by `arise switch NAME` on an existing install. It cannot help in these cases:

- the host is frozen, powered off or offline;
- Telegram is unreachable from the host;
- systemd itself is wedged.

Keep a colleague or out-of-band power control as the last resort.

## Setup details and permissions

`sh packaging/install.sh` delegates to the Cargo-installed CLI. The
wrapper checks `CARGO_INSTALL_ROOT` or `CARGO_HOME`, then `PATH` (skipping the deployed
`/usr/local/bin/arise`), then `~/.cargo/bin`. For a
custom root selected with `--root` or Cargo's `[install]` config, add its `bin` to `PATH` or
set `ARISE_CLI` to the absolute path of its `arise` executable.

Keep the daemon and other polling clients stopped during pairing, and keep the challenge private.
The CLI derives the sender and chat IDs from the original private message and saves
them with the label in `~/.arise/arise.toml`. The token is stored in
`~/.arise/telegram_bot_token`. Both files are mode 0600 and are published together in a
mode-0700 directory. Setup never replaces an existing `~/.arise`.

The CLI then requests sudo to install and start `arise.service` and enable it at boot. The
service runs under a dedicated non-login account from a root-owned copy at
`/usr/local/bin/arise` invoked as `/usr/local/bin/arise daemon`. systemd loads the token from a root-owned 0600 credential source;
changes under `~/.arise` only take effect when applied.

Deployment requires **full administrator sudo trust**: it runs an embedded `/bin/sh` helper as
root and installs code from the Cargo build you invoked. Run only a trusted build, and don't
add a sudoers rule authorizing the helper shell for a restricted user. Recovery grants
are for the dedicated daemon account, separate from installation access.

### Settings and recovery actions

`arise apply` validates the configuration and deploys the settings and token. It restarts a running
service, or pauses and resumes a scheduled automatic restart (for example, during a crash
loop after token rotation). It leaves a stopped service stopped and preserves boot enablement
and recovery grants.

For `arise apply --recovery`, the CLI validates the full sudoers policy, confirms it includes
the managed file, and compares the daemon account's effective `sudo -l` permissions to the selected exact commands without
executing them. The deployment holds the root lock, temporarily moves the managed grants file aside to capture the
host's unmanaged sudo baseline (for example unrelated Linux Mint `mintdrivers`/`mintupdate` grants), and requires the
effective grants to equal that baseline plus the exact managed grants. A missing managed file fails safely. If this
check is unavailable or finds a mismatch, apply fails. Use
the same command after removing a unit from `service_units`, removing `service_unit` or
`lock_user`, or setting `reboot_enabled = false`, to revoke the corresponding grants.
Disable recovery before changing the paired user or chat with `apply`; `arise switch` handles paired-ID changes through
profiles with explicit confirmation while keeping recovery settings unchanged.

To find candidate system units locally on the host, run
`systemctl list-unit-files --type=service` and check the exact name with
`systemctl show --property=LoadState --value -- example.service` (`loaded`).
Explicitly list only the 1–10 unique services you intend to allow in `[systemd]`:

```toml
[systemd]
service_units = ["xrdp.service", "ssh.service"]
```

Each button in the latest `/restart_service` menu can be used once within 60 seconds,
even when the list has only one entry. `/status` reports each configured unit.
Use `service_unit` for an immediate restart. Set at most one of the two keys,
and omit both to disable restarts. Existing top-level service keys still work;
do not combine them with `[systemd]`. Apply all grant changes with `arise apply --recovery`.

A service in a user session (for example a per-user remote desktop) is not a system service and needs a separate design.

Set `lock_user = "desktop-user"` to the actual desktop login name, then apply with `--recovery`.
The name must be 1–32 characters, starting with a lowercase ASCII letter or underscore and
containing only lowercase ASCII letters, digits, underscores and hyphens. `root` and `arise` are
excluded. The only lock grant is `/usr/local/bin/arise --lock-session`, with no additional
arguments. The root helper reads the installed `/etc/arise/arise.toml` and uses `/usr/bin/loginctl`.
`/lock` takes no arguments and does not require confirmation. If the account does not have
exactly one active local X11 or Wayland user session on a seat, the helper fails. A successful
reply means logind accepted the request; the desktop must support and honor the lock signal.

### Desktop apps

In `[apps]`, set `user` to the local desktop login and add 1–10 `entries` in button
order. Put top-level settings above the first table:

```toml
[apps]
user = "desktop-user"
entries = [
    { label = "GoLand", desktop_id = "jetbrains-goland.desktop" },
    { label = "Zen", desktop_id = "app.zen_browser.zen.desktop" },
]
```

Existing top-level `app_user` and `[[apps]]` arrays of tables still work as an
alternative to `[apps]`.

Use the desktop IDs installed on your host; package and Toolbox IDs can differ.
Check the `.desktop` files under the account's `~/.local/share/applications`,
`/usr/share/applications`, or the Flatpak export directories. The desktop must
provide `gtk-launch` (Ubuntu: `libgtk-3-bin`) and systemd 250 or later. The
user manager must have the desktop environment imported (`DISPLAY` and any
needed `XAUTHORITY` on X11, `WAYLAND_DISPLAY` on Wayland, plus any required
`XDG_DATA_DIRS`). Check `systemctl --user show-environment` locally in that account.

Arise pins GTK to the selected session's backend and removes the other
backend's display variables. On Wayland, choose apps that support native
Wayland. For predictable display targeting, use desktop entries that launch
their `Exec` command directly. Entries with `DBusActivatable=true` send an
activation request on the user's session bus: the target can be an existing
process or a newly activated service with its own environment. Likewise,
single-instance apps can hand off to an existing process. Arise cannot
retarget those processes or guarantee where their windows appear.

Run `arise apply --recovery`, then send `/app`. Each button in the latest menu
can be used once within 60 seconds of the menu being sent. Tapping a button
does not extend the deadline, and sending `/app` again replaces the menu. The
account needs one graphical session, active and local; another graphical session for the
same account makes the user manager's display ambiguous. A successful response
means GTK accepted the launch request; it does not verify a window appeared.
Remove individual entries to revoke their grants, or remove `[apps]` entirely
(legacy syntax: remove `app_user` and all `[[apps]]` entries) to disable the command,
then apply with `--recovery`.

## Self-update

`arise self-update [--check] [--restart]` downloads the latest release from the fixed
[seyallius/arise](https://github.com/seyallius/arise) repository. It reads the latest release
tag as semver and requires the exact asset `arise-linux-x86_64.tar.gz` with a GitHub asset
`digest` of the form `sha256:<64 hex>`. The archive is limited to 32 MiB compressed and the
extracted regular `arise-linux-x86_64/arise` executable to 32 MiB; missing, duplicate,
malformed or oversized entries are rejected. The SHA-256 digest is verified before any
privileged action. Requests use HTTPS only, trust only GitHub API/release-asset hosts,
bound redirects and timeouts, and report sanitized errors without URLs or response bodies.

`--check` only prints the current and latest versions and makes no changes. An up-to-date
release exits successfully without downloading or deploying. Otherwise the verified bytes
are staged in a sealed in-memory stream and deployed with the same `update` transaction and
rollback rules as `arise update`, preserving settings, credentials, grants, boot enablement
and the running or stopped state unless `--restart` is given. `--check` and `--restart`
cannot be combined. Offline, malformed, unverified or failed deployments leave the previous
installation unchanged.

## Update behavior and legacy installs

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

Current packages install only the `arise` binary. If you still see `arised` in your Cargo
install root from an older local build, check `cargo install --list` for that root. If Cargo
still lists that binary under `arise`, use `cargo uninstall arise --bin arised` with the same
install root. If Cargo no longer tracks it, remove only that user-local `bin/arised` after
confirming where it came from.

### Failed deployment and retry

- **First setup:** After a failed deployment with successful rollback, rerun `arise`. It
  reuses the saved pairing. If an older setup left an incomplete `~/.arise`, back it up by
  renaming the directory to an unused private location, then rerun setup. If setup was killed
  before publication, an unpublished `~/.arise-setup.*` directory may contain a token; remove
  it only after confirming the associated setup is no longer running.
- **Update, apply or switch:** A reported deployment failure restores the previous installed
  files and, if a restart was attempted, tries to bring back the previously running service with
  those files, including if it was waiting for an automatic restart. A failed `switch` restores
  the previous executable, config, token and grants, and leaves `~/.arise` local files and the
  active pointer unchanged. Fix the issue and rerun the command. If the service remains stopped,
  inspect `journalctl -u arise.service`. Once ready to start it, run `arise update --restart`;
  ordinary `arise update`, `arise apply` and `arise switch` leave a stopped service stopped.
- **Interrupted or incomplete rollback:** A power loss, forced kill, or failed rollback can
  leave root-owned `.arise-deploy.*` staging directories. An administrator should inspect
  the journal, service (`systemctl status arise.service`), and the paths reported by the CLI.
  For a failed fresh install, verify the files and account belong to that attempt before
  stopping/disabling the unit, backing up and retiring the partial system artifacts below,
  and rerunning `arise`. For an interrupted update or apply, stop the service before manually
  restoring `previous` (executable or grants) and `previous-config` / `previous-token` from
  their respective staging directories. For an interrupted switch, also preserve the managed
  sudoers file and verify the effective grants against the unmanaged host baseline after
  restoring owners and modes. During a legacy migration, `previous` in the
  systemd staging directory is the legacy unit; restore it with the original `arised`
  executable still in place, reload systemd, then retire only the new executable created
  by the failed migration. Preserve owners and modes, validate the full
  policy with `visudo -c`, and start the service only after the installed state is coherent.
  Staged credentials are private; keep backups protected as well.

## Operations

- **Token rotation:**
  - In @BotFather, use `/revoke` (or `/token`), or use your compatible server's bot UI.
  - Edit `~/.arise/telegram_bot_token` in place with a local editor; keep mode 0600.
  - Run `arise apply`. If the token is for a different bot, open its private chat again before sending commands.
  - If the active backend came from a saved profile, also update that profile's
    `<name>.token` (mode 0600) or save the rotated token as a new profile with
    `arise backend add` and switch to it.
- **Switching Telegram backends:**
  Use profiles and `arise switch`; it is the supported path for changing
  backends on an existing installation. Operator profiles live in
  `~/.arise/backends` (mode 0700), with `<name>.toml` and `<name>.token` mode
  0600 and an active pointer in `~/.arise/active_backend` (mode 0600). Profile
  names are 1–64 lowercase ASCII letters, digits, `_` or `-`, starting with a
  letter or digit.
  - Save a backend without deploying it:
    ```sh
    arise backend add work --api-url https://tg.example.com
    arise backend list
    ```
    `backend add` prompts for the token (hidden), validates it, and pairs the
    user/chat IDs through the same private-chat challenge as setup. It rejects
    an existing profile name without overwriting it and sets the active pointer
    only when none exists. `--api-url` defaults to `https://api.telegram.org`.
  - Switch to a saved profile:
    ```sh
    arise switch work
    ```
    Preflight validates the profile and token against its Bot API `getMe`
    endpoint, reads `~/.arise/arise.toml`, and composes a target config that
    replaces only `telegram_api_url`, `allowed_user_id` and `allowed_chat_id`,
    preserving comments and every host/recovery setting. If the paired user or
    chat ID changes, it asks for explicit interactive confirmation. Recovery
    settings must stay unchanged; `switch` cannot enable or change recovery
    actions, and the deployment helper rejects such a change. Use
    `apply --recovery` first or afterwards for recovery settings.
  - The privileged transaction stages the executable, config, token and expected
    grants, runs the internal `--check-switch` validation (strict TOML,
    installed service units, GTK launcher prerequisites when needed), verifies
    the existing managed grants match the expected grants, verifies effective
    `sudo -l -U arise` grants against an unmanaged host baseline, and restarts
    the running service. On any failure it restores the previous executable,
    config, token, grants and service state. Local `~/.arise/arise.toml`,
    `telegram_bot_token` and `active_backend` are updated only after deployment
    succeeds; a failed switch leaves them unchanged.
  - **Legacy migration and backups:** the first backend command or `switch`
    on an installation without profiles copies the existing
    `~/.arise/arise.toml` and `telegram_bot_token` into a `telegram` profile
    and sets it active. The originals are never removed or overwritten, so they
    remain as a local backup; the profile copy contains only the normalized
    effective API URL and paired IDs, while the token is stored separately.
    Existing profiles are never overwritten by `backend add`.
  - `arise setup --api-url URL` still works for fresh installations. Existing
    installations should use `backend add` plus `switch` instead of hand-editing
    the token and backend fields.
- **Foreground development:** run `arise daemon --config ./arise.toml --token-file ./token`, with the token file at mode 0600.

### Logs

`arise.service` continuously logs to the system journal. For live logs use
`journalctl -u arise.service -f` with an account that can read the system journal,
or use `sudo journalctl -u arise.service -f` if authorized. Entries are structured
(action, authorized IDs, update ID, outcome). They never contain the token,
confirmation codes, chat text, raw HTTP errors or subprocess output.

Run `arise logs --export` from your regular account to replace `~/.arise/arise.log`
with a mode-0600 snapshot of up to 1,000 recent `arise.service` entries. CLI setup
creates `~/.arise`; for a manual installation without that directory, create it
with `mkdir -m 700 ~/.arise`. The export uses existing sudo permissions for the
fixed journal read and may prompt for authentication. The file is written as your
regular user. A failed export, including one over 4 MiB, leaves the previous
snapshot in place.

### Troubleshooting

| Symptom | Cause / fix |
| --- | --- |
| `Telegram rejected the bot token` and the daemon exits | Wrong or revoked token; rotate it |
| `telegram conflict` warnings | A webhook is set on this bot, or another process polls the same token. Remove the other consumer; the daemon never changes webhook settings |
| No reply at all | Check the IDs, the chat type (must be private), clock sync, outbound HTTPS, and `journalctl` |
| `... failed` after a restart or reboot command | Check that the selected recovery action matches the exact sudoers grant |
| `timed out; it may have been accepted` | The command may still have taken effect. Check `/status` before retrying by hand |

### Remove a standard deployment

Preview and remove a complete managed installation with `arise self-uninstall`:

```sh
~/.cargo/bin/arise self-uninstall --dry-run
~/.cargo/bin/arise self-uninstall
```

Uninstall stops and disables `arise.service`, removes the shipped unit and reloads systemd,
removes the managed executable, exact managed sudoers grants (validating the remaining policy
with `visudo -c`), configuration and token, and removes the dedicated account and group only
after confirming their expected shape and that no processes remain. It accepts only the exact
shipped current or legacy unit, rejects drop-ins, customized units, unsafe ownership/symlinks
and ambiguous partial installations, and restores files and the previous service state if a
step fails before account removal. Legacy `/usr/local/bin/arised` and `/etc/sudoers.d/arise`
entries are retired when managed; an untrusted legacy executable is left in place and reported.
Unexpected files in `/etc/arise` are listed and the directory is kept. The root helper never
touches `~/.arise`.

`--dry-run` validates the same conditions and prints the planned removals and commands
without changing anything. Without `--purge`, `~/.arise` is preserved and the CLI prints
guidance for removing the user-local executable (for example `cargo uninstall arise-recovery`,
or deleting a cargo-binstall/manually downloaded copy). With `--purge`, the CLI first asks for
an interactive `yes` confirmation, performs the root uninstall, then removes `~/.arise` only
if it is your own real mode-0700 directory with no symlink; otherwise it preserves it with a
diagnostic.

For an interrupted or partial installation that the CLI refuses, an administrator can review
the exact shipped unit and account first, then remove only verified system artifacts. Review
legacy `/etc/sudoers.d/arise` grants separately.

```sh
sudo systemctl disable --now arise.service
sudo rm -f /etc/sudoers.d/arise-cli /etc/systemd/system/arise.service /usr/local/bin/arise
sudo rm -rf /etc/arise && sudo systemctl daemon-reload && sudo userdel arise
```

## Manual acceptance (approved host or disposable VM only)

Check each of these:

- [ ] With an existing managed installation, `arise enable` starts the service and enables it at boot.
- [ ] `arise self-update --check` prints the current and latest versions without changing the installation, and `arise self-update` verifies and deploys a newer release while preserving settings, grants and the stopped/running state.
- [ ] `arise self-uninstall --dry-run` lists the planned removals without changes; `arise self-uninstall` removes only a managed installation, preserves `~/.arise` unless `--purge` is confirmed, and refuses a customized unit or drop-in.
- [ ] With a saved second backend profile, `arise switch` confirms a paired-ID change, deploys config and token in one transaction, updates local files only on success, and preserves recovery grants.
- [ ] The service is active after a reboot, without anyone logging in, and sends a host-labeled ready message after startup drain.
- [ ] It still answers after you log out of the desktop and with your VPN disconnected.
- [ ] `/status` and `/uptime` answer from the authorized account. Messages from another account or a group get no reply.
- [ ] Block outbound traffic to Telegram (for example with a firewall rule) and check that the logs show retries. Restore it, and `/status` answers again.
- [ ] `/restart_service` offers only configured units and restarts the selected one (or immediately restarts the legacy single unit).
- [ ] With `/lock` enabled and the configured account at the local desktop, verify that `/lock` locks that session; with the account logged out, verify that the request fails.
- [ ] With `/app` enabled on the approved host, verify a configured app opens on the active desktop, the same menu cannot launch twice, and logout prevents launch.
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

### Releasing

1. Configure the repository Actions secret `CARGO_REGISTRY_TOKEN` with a crates.io API
   token. The first release needs permission to publish a new crate. For later releases,
   use a publish-update token scoped to `arise-recovery`.
2. Update the version in `Cargo.toml` and `Cargo.lock` as needed, and land the changes on
   `main`. Push a `v<VERSION>` tag on that commit, for example `v0.1.0`.
3. The tag workflow verifies the version, tests and packages the crate, publishes to
   crates.io, then publishes the Linux archive to GitHub Releases. Keep the asset name
   `arise-linux-x86_64.tar.gz`; `self-update` requires GitHub's asset digest metadata for
   that uploaded archive and refuses releases without a valid `sha256:` digest. Ordinary `main` pushes
   only run checks. Rerunning skips a registry version already in the index, uploads the
   archive if it is missing, and publishes any remaining draft after the archive is ready.
   A published release that already has the archive is left alone.
