// Post-edit test hook: runs the shared script and appends failures to the tool result the model sees.
import type { Plugin } from "@opencode-ai/plugin"

const EDIT_TOOLS = new Set(["edit", "write", "patch", "apply_patch", "multiedit"])

export const RunTests: Plugin = async ({ $, worktree }) => ({
  "tool.execute.after": async (input, output) => {
    if (!EDIT_TOOLS.has(input.tool)) return
    const r = await $`sh ${worktree}/.agents/hooks/run-tests.sh`.nothrow().quiet()
    if (r.exitCode === 2) output.output += `\n\n[post-edit cargo test FAILED]\n${r.stderr.toString()}`
  },
})
