# ARISE implementation handoff

Implement the complete v1 in the existing `arise` repository. Cargo installs one executable, `arise`. The `arise.service` unit runs the root-owned `/usr/local/bin/arise daemon`; foreground options `--config` and `--token-file` belong to `arise daemon`. `arise update` migrates complete installations using the shipped legacy `arised` unit, preserving config, credentials, grants, boot enablement and the service's running or stopped state unless the operator requests `--restart`. Reject customized units and drop-ins. On a failed migration, restore the previous executable and unit pairing and reload systemd. Inspect the checkout and follow its instructions. Initialize an application if empty. Preserve Git history and repo settings. Use fakes and placeholders for machine-specific values. Complete the implementation and checks in this task. Use the sequence below to develop incrementally.

> Wakey Wakey Igris~ A lightweight Rust-based Linux recovery agent controlled through a private Telegram bot. Monitor, manage, and revive remote machines without requiring VPN access or inbound connections.

## Objective

The operator sometimes gets a black remote-desktop session even though the VPN and desktop client report connectivity. They currently ask a colleague to reboot the company Linux workstation. Give them a second recovery path through a private Telegram bot chat from mobile, desktop or web. Run the daemon independently of desktop login. Target modern systemd Linux, starting with Ubuntu. Use outbound HTTPS to Telegram, one dedicated bot token per host, one operator and one private chat. Skip inbound listeners, local Telegram clients, Docker, databases and webhooks. Document the dependency on permitted outbound DNS and HTTPS from the host, and the limits when the host is frozen, offline or unable to reach Telegram. Keep scheduled actions, automated escalation, multi-host control, arbitrary shell access and extra diagnostics outside v1.

## Commands

| Input | Result |
| --- | --- |
| /start, /help | List commands and enabled actions. |
| /status | Host label, daemon version and uptime, OS uptime and boot time when available, plus the configured service state when applicable. Report unavailable fields explicitly. |
| /uptime | OS uptime from Linux /proc/uptime. Report read or parse failures safely. |
| /restart_service, /restart-service | Restart the one approved system service. Use the underscore spelling in help and any Telegram command menu. |
| /restart | Request full system reboot. Reply with the host label, expiration and the exact /confirm command. |
| /confirm CODE | Confirm the active reboot request. |
| /cancel | Clear the active reboot request and reply with the outcome. |

Enforce exact commands and arity. Accept an optional @bot suffix only if it matches the username from getMe. Ignore commands addressed to other bots. Give brief usage for malformed authorized commands. Use bounded plain-text replies and report disabled actions clearly.

Use at most one kaomoji, in the help reply, on its own line.

Authorize before parsing or replying. Require an original text message in a private chat and exact matches for both sender and chat IDs using signed 64-bit values. Ignore missing or bot senders, forwarded or edited messages, channel posts, callbacks and unsupported updates. Ignore messages older than 120 seconds or more than 30 seconds in the future. Document the synchronized-clock requirement. Use sanitized structured journald logs with action, authorized origin IDs, update ID and outcome. Rate-limit repeated failures. Keep tokens, token-bearing URLs, confirmation codes, chat text, raw HTTP errors and subprocess output out of logs and replies.

Maintain one pending reboot in memory using a monotonic expiry and fresh cryptographically random code tied to sender and chat. Allow 15–120 seconds, default 60. A new request invalidates the previous code. Activate the request only after Telegram accepts the prompt. Failed matches leave it pending. Cancel, expiry and process exit invalidate it. Consume a valid confirmation before any side effect. Attempt a short Telegram reply that the reboot is being requested, then invoke the reboot once even if the reply send fails. If execution fails and the daemon is still running, report a sanitized failure. A timeout may mean the request was accepted. Never auto-retry a mutation. A successful reboot request does not verify desktop recovery.

## Telegram transport and replay

Use the official JSON HTTP Bot API with Tokio, a reusable Reqwest client with rustls and Serde. Use the fixed production API origin, TLS validation and disabled redirects. Check HTTP and API status separately. Poll getUpdates with a 50-second timeout and a larger HTTP deadline such as 65 seconds. Use shorter deadlines for other requests. Subscribe to message updates only. Use capped exponential backoff with jitter for transient transport errors, invalid responses, 5xx and consumer conflicts, and honor Telegram retry_after on rate limits. Fail clearly on invalid credentials. Explain conflicts as a webhook or another polling consumer to investigate. Leave webhook settings untouched. Handle SIGTERM cleanly.

On every process start, drain the existing queue by fetching with timeout zero, advancing the offset, and discarding every update until an empty response. Apply normal retry rules during drain. This deliberately drops requests sent during downtime or startup. Document when to resend. Thereafter process in increasing update ID order, serially, with an in-memory high-water mark. Advance the next offset before dispatching each unique update, including ignored updates. Keep the cursor on transient errors and skip duplicates. After a successful empty response made with an offset, clear the cursor because Telegram has acknowledged earlier updates. This accommodates an ID sequence change after prolonged inactivity. Use one polling process per token. Startup drain and deduplication favor fresh intent over guaranteed delivery after a crash. Exercise this behavior with a fake Telegram queue. [Telegram Bot API](https://core.telegram.org/bots/api)

After startup drain succeeds and before normal polling, attempt one plain host-labeled ready message to the configured chat per daemon process, including after restarts. On send failure, log a sanitized warning and continue without retrying the notice. This notification is independent of command replies; configuration checks do not send it.

## Configuration and privilege

Use strict TOML at /etc/arise/arise.toml, with a --config override. Require host_label, allowed_user_id and allowed_chat_id. Offer optional service_unit, reboot_enabled (default false), and confirmation_ttl_secs (default 60). Reject unknown fields and malformed values. Limit the label to a short printable single line. Restrict unit names to literal system .service names with ASCII letters, digits, dot, underscore, hyphen and at-sign, beginning with an alphanumeric character. Reject wildcards, whitespace, escapes and uninstantiated templates. Require the administrator to select an actual installed system service. Omit service_unit to disable service restarts. A user-session remote-desktop service requires a separate design.

Read the token through the systemd credential named telegram_bot_token using LoadCredential. Keep its source file root-owned, mode 0600. Offer --token-file for foreground development. Document getting the IDs from an initial private bot interaction while the daemon is stopped, without a third-party ID bot. Keep the token out of command arguments, shell history and logs. Document rotation.

Use a dedicated non-login arise account. Install the binary, config and unit root-owned and daemon-readable where needed, with no daemon write access. Use fixed unprivileged systemctl show arguments for selected status fields. Spawn mutations directly with fixed absolute executable paths and arguments. For Ubuntu use `/usr/bin/sudo -n -- /usr/bin/systemctl restart -- <literal-unit.service>` and `/usr/bin/sudo -n -- /usr/bin/systemctl reboot`. Verify paths on the target. Never send chat text to a shell or use it to choose an execution path, unit or argument. Bound execution time and output. Supply a sudoers template with exact sudo command matches for only the enabled actions, no globs, and validate rendered rules with visudo. Verify permissions from the service context without executing either mutation during automated checks.

Package arise.service with boot startup under multi-user.target, Restart=on-failure with a short delay, systemd credential loading, and journald logging. Keep hardening compatible with sudo, including avoiding NoNewPrivileges=yes and settings that implicitly enable it. [systemd.exec](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html)

Setup installs, enables and starts the system service. `arise enable` explicitly enables boot startup before desktop login and starts an existing managed `arise.service` using fixed arguments. Reuse exact unit validation, reject custom units and drop-ins, and direct new installations to `arise setup`.

## Delivery and acceptance

1. Implement config, polling, authorization and /status as a working vertical slice. Finish uptime, recovery actions, replay behavior, and packaging. Keep focused modules for config, transport/polling, dispatch and Linux operations. Use simple seams for fake transport, time and host actions. Prefer concise Rust module docs, named domain constants and types, readable public/helper sections and adjacent type/impl blocks. Use Graphify and rtk when installed and applicable, with ordinary search and shell fallbacks.
2. Deliver the Cargo project and lockfile, sample TOML, systemd unit, sudoers template and README. Cover BotFather, safe ID discovery, build/install paths, permissions, enable/start, logs, commands, token rotation, troubleshooting and rollback. Stage with actions disabled before enabling the exact needed grants. Preserve the quoted repo description. Leave live deployment and any real reboot to an authorized operator. Keep GitHub settings and remote branches untouched.
3. Verify cargo fmt --check, cargo clippy --locked --all-targets -- -D warnings, cargo test --locked and cargo build --locked --release. Check the packaged unit with systemd-analyze verify and rendered sudoers with visudo -cf where available.
4. Test the full fake poll-to-dispatch flow, both ID mismatches, nonprivate/edited/forwarded messages, stale input, aliases and arity, disabled actions, unit validation, exact privileged argv, confirmation matching/expiry/cancel/replacement/reuse, duplicate updates, startup drain, empty-offset behavior, retries, and redaction. Simulate failure and timeout without a second mutation. Tests and CI never invoke live restart or reboot.
5. Document manual acceptance on an approved host or disposable VM. Verify startup at boot, behavior after logout and with the operator VPN disconnected, authorized and unauthorized interactions, loss and restoration of Telegram egress, approved service restart, and a confirmed reboot followed by /status. Report changes, checks actually run, skipped checks and host-specific values still needed.
