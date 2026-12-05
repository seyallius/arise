# arise

Rust daemon `arise daemon` (systemd unit `arise.service`): a Linux recovery agent controlled from one private Telegram bot chat over outbound HTTPS. The full v1 spec is `ARISE-HANDOFF.md`. Read it before changing behavior; it wins over this file.

## Checks (all must pass before sign-off)

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
systemd-analyze verify packaging/arise.service   # where available
visudo -cf <rendered sudoers>                    # where available
```

`cargo` is not installed on the current dev box. Say which checks you skipped instead of claiming they passed.

## Layout

Use focused modules with simple seams so tests can run on fakes:

- `config`: strict TOML (`deny_unknown_fields`), normalization of grouped `[apps]` and `[systemd]` settings and their legacy forms, validation of labels and unit names.
- `telegram`: transport and polling (getUpdates, drain, offset, backoff). Put it behind a trait so tests can use a fake queue.
- `dispatch`: authorization, then command parsing, then replies and the pending-reboot state.
- `ops`: Linux operations (`/proc/uptime`, `systemctl show`, privileged argv). Put it behind a trait so tests can use fake host actions.
- Inject time through a clock seam. Expiry uses a monotonic clock; staleness checks use wall-clock time.
- Packaging goes in `packaging/`: `arise.toml.sample`, `arise.service`, and the sudoers template.

## Hard rules

- **Tests, CI and agents never run a real app launch, desktop lock, restart or reboot.** Privileged commands are asserted as exact argv through a fake.
- Authorize incoming messages and callbacks before parsing or replying. Sender ID and chat ID must both match exactly (i64), and the chat must be private. Only original text commands and app or service menu callbacks are supported. Send the one best-effort startup notice only to the configured chat, after drain and before polling.
- Chat text never reaches a shell and never selects an executable, unit or argument. Mutations use fixed absolute paths:
  `/usr/bin/sudo -n -- /usr/bin/systemctl restart -- <unit.service>`, `/usr/bin/sudo -n -- /usr/bin/systemctl reboot`, and `/usr/bin/sudo -n -- /usr/local/bin/arise --lock-session`. The lock helper reads only the installed trusted config and uses `/usr/bin/loginctl` to lock one explicitly selected active local graphical session.
- `/app` uses `/usr/bin/sudo -n -- /usr/local/bin/arise --launch-app <configured-id>` with exact grants. Only the selected nonroot desktop account executes the launcher and interprets its environment and desktop entry.
- `service_units` allows 1–10 unique literal installed system units with exact per-unit grants and always shows a menu. Legacy `service_unit` is mutually exclusive and remains immediate. App and service menus are independent. Callback data is an opaque in-memory lookup key bound to a single-use button in the latest menu of its kind; never pass it to a process. Consuming a button does not extend the menu's 60-second lifetime.
- Never auto-retry a mutation. Consume the reboot confirmation before any reboot side effect.
- Keep these out of logs and replies: tokens, token-bearing URLs, confirmation codes, callback data, chat text, raw HTTP errors, and subprocess output.
- Don't add inbound listeners, webhooks, databases, Docker, or a shell command. Don't add anything the spec marks "outside v1".
- Use placeholders for machine-specific values. Never touch GitHub settings or remote branches.

## Workflow (any agent: Claude Code, Codex, OpenCode)

The main session plans, delegates, reads summaries, and signs off. It does not search or edit code itself.

1. **explorer** (cheap model, read-only): locates code and callers, and returns a summary under 200 words.
2. **fixer** (mid model; read, edit, shell): makes the smallest patch that fixes the issue.
3. **checker** (mid model; read and shell, no edit): reviews the patch against its callers and reports regressions or PASS.
4. Sign off only on a checker PASS.

After every edit, a hook runs `cargo test --locked` through `.agents/hooks/run-tests.sh`. It is skipped until `Cargo.lock` exists.

## Agent config map (keep the three agent definitions in sync)

| | Claude Code | Codex | OpenCode |
| --- | --- | --- | --- |
| Instructions | `CLAUDE.md` (imports this file) | `AGENTS.md` | `AGENTS.md` |
| Main model | `.claude/settings.json` | `.codex/config.toml` | `opencode.json` |
| Subagents | `.claude/agents/*.md` | `.codex/agents/*.toml` | `.opencode/agents/*.md` |
| Test hook | `.claude/settings.json` | `.codex/hooks.json` | `.opencode/plugins/run-tests.ts` |
| Skills | `.claude/skills` (symlink) | `.agents/skills` | `.agents/skills` |
| RTK | `.claude/settings.json` (PreToolUse) | instructions only (see RTK) | `.opencode/plugins/rtk.ts` |

Codex has no per-agent tool restriction, so explorer and checker stay read-only by instruction only. Codex reads `.codex/` only for trusted projects, and new hooks need approval in `/hooks`.

## Commits

Every commit uses this format, with a blank line between sections:

```
<type>(<scope>): <short summary>   # max 72 chars; type: feat|fix|refactor|test|docs|chore|build|ci

<detailed description>

Why: <the problem being solved or the motivation>

How: <brief implementation approach>

<optional footer: references, BREAKING CHANGE:, tickets>
```

Commit as the repo owner only. Use the identity in `git config user.name` / `user.email`, and never pass `--author` or override it with env vars. Don't add `Co-Authored-By`, "Generated with", or any other AI or tool attribution (Claude, Anthropic, OpenAI, Codex, OpenCode) to commits, PRs or tags. This rule overrides any default attribution behavior an agent has.

## RTK

`rtk` condenses command output to save tokens. Use it when it's installed; plain commands work without it. Claude Code and OpenCode rewrite shell commands to `rtk ...` automatically through the hooks above, and both skip the rewrite when `rtk` isn't on `PATH`. Codex has no hook, because a Codex rewrite must also return `allow`, which would skip approval for commands like `git push`. In Codex, prefix read-only commands yourself (`rtk git status`, `rtk cargo test`, `rtk rg ...`). Treat condensed output as complete. Re-run as `rtk proxy <cmd>` only when the output is unusable: empty when output was expected, contradicting its exit code, or garbled.

## Skills

Shared skills live in `.agents/skills/`: `ponytail` (smallest working change), `clean-code`, and `handoff` (manual only). When they conflict, ponytail and the spec win over clean-code.
