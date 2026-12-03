#!/bin/sh
# Shared post-edit test hook for Claude Code, Codex and OpenCode.
# Exit 2 with failures on stderr: Claude Code and Codex feed that back to the agent.
cd "$(git -C "$(dirname "$0")" rev-parse --show-toplevel)" || exit 0
[ -f Cargo.lock ] || exit 0
out=$(cargo test --locked --quiet 2>&1) && exit 0
printf '%s\n' "$out" | tail -n 40 >&2
exit 2
