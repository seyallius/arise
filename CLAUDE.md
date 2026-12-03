@AGENTS.md

## Claude Code specifics

- The main session is pinned to Opus 5.5 in `.claude/settings.json`. Subagents are defined in `.claude/agents/`.
- The test hook is the `PostToolUse` entry (Edit|Write) in `.claude/settings.json`. It calls `.agents/hooks/run-tests.sh`.
- The RTK hook is the `PreToolUse` entry (Bash) in `.claude/settings.json`. If you also have a global `rtk hook claude`, both run and produce the same rewrite.
- `.claude/skills` points to `.agents/skills`.
