// Hides keys in what a tool prints from the model, and puts them back where the
// model uses their marks. A plugin of OpenCode 2 in one file, without imports
// from this repository, so it can be copied into ~/.config/opencode/plugins.
// What is a key, and which mark stands for it, is decided by the herder of this
// machine, as for Codex and Claude Code (docs/agent-plugin.md). Without herder
// everything goes on as if there were no plugin.
import { spawn } from "node:child_process"

/** Tools of OpenCode itself. Any other may be of an MCP server, which can know marks of its own. */
const OWN_TOOLS = new Set(["bash", "shell", "read", "edit", "multiedit", "write", "patch", "apply_patch", "grep", "glob", "list"])

const EDIT_TOOLS = new Set(["edit", "multiedit", "write", "patch", "apply_patch"])

const RUN_HERDER = `
if [ -n "$AGENT_HERDER_HOOK_BINARY" ]; then exec timeout 5 "$AGENT_HERDER_HOOK_BINARY" --hook; fi
export XDG_RUNTIME_DIR="\${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
pid=$(systemctl --user show agent-herder.service -p MainPID --value 2>/dev/null)
exec timeout 5 "/proc/\${pid:-0}/exe" --hook 2>/dev/null`

/** What the hook of herder answers to one event; {} on any fault. */
export function askHerder(event, script = RUN_HERDER) {
  return new Promise((resolve) => {
    const child = spawn("sh", ["-c", script], { stdio: ["pipe", "pipe", "ignore"] })
    const parts = []
    child.on("error", () => resolve({}))
    child.stdin.on("error", () => {})
    child.stdout.on("data", (part) => parts.push(part))
    child.on("close", () => {
      try { resolve(JSON.parse(Buffer.concat(parts).toString("utf8")).hookSpecificOutput ?? {}) } catch { resolve({}) }
    })
    child.stdin.end(JSON.stringify(event))
  })
}

/** Before a tool: a new input with the keys in place of their marks. */
export async function fillKeys(event, ask = askHerder) {
  if (!JSON.stringify(event.input ?? null).includes("<secret:found-")) return
  const toolName = OWN_TOOLS.has(event.tool) ? event.tool : `mcp__${event.tool}`
  const answer = await ask({ hook_event_name: "PreToolUse", tool_name: toolName, tool_input: event.input })
  if (answer.permissionDecision === "deny") throw new Error(answer.permissionDecisionReason)
  if (answer.updatedInput) event.input = answer.updatedInput
}

const isFile = (item) => item?.type === "file"

/** A result without its pictures and files: their data is no text to look for keys in. */
export const withoutFiles = (result) =>
  Array.isArray(result?.content) ? { ...result, content: result.content.filter((item) => !isFile(item)) } : result

/** The changed result with the pictures and files of the first one in their places. */
export function withFiles(changed, first) {
  if (!Array.isArray(first?.content) || !Array.isArray(changed?.content)) return changed
  const texts = [...changed.content]
  return { ...changed, content: first.content.map((item) => (isFile(item) ? item : texts.shift())) }
}

/** After a tool, a failed one too: marks in place of the keys. */
export async function hideKeys(event, ask = askHerder) {
  const part = event.status === "error" ? "error" : "result"
  const answer = await ask({ hook_event_name: "PostToolUse", tool_name: event.tool, tool_response: withoutFiles(event[part]) })
  if (answer.updatedToolOutput) event[part] = withFiles(answer.updatedToolOutput, event[part])
}

// Preserve the native delivery evidence outside the compacted context window.
const handOutKey = sessionID => `hand-out-input:${sessionID}`
async function rememberHandOut(ctx, event) {
  const inputId = event.metadata?.agentHerderInputId
  const firstLine = event.prompt?.text?.split("\n", 1)[0]
  if (!inputId || !firstLine?.includes(": you do this one item of the shared list ")) return
  try {
    const session = await ctx.session.get({ sessionID: event.sessionID })
    if (session?.parentID || !session?.title?.startsWith("hand-out · ")) return
    const key = handOutKey(event.sessionID)
    if (!await ctx.storage.get(key)) await ctx.storage.set(key, { firstLine, inputId })
  } catch {} // No native proof: the tool hook can still read the un-compacted prompt.
}

// Pass only the title and prompt provenance to Herder; OpenCode returns the tool rejection.
async function handOutWatch(ctx, event) {
  if (event.tool !== "shell" || typeof event.input?.command !== "string"
    || !event.input.command.includes("gh")) return
  let answer
  try {
    const session = await ctx.session.get({ sessionID: event.sessionID })
    if (session?.parentID || !session?.title?.startsWith("hand-out · ")) return
    let origin = await ctx.storage.get(handOutKey(event.sessionID)).catch(() => undefined)
    if (!origin) {
      const history = await ctx.session.context({ sessionID: event.sessionID })
      const first = history.find(message => message.type === "user")
      origin = { firstLine: first?.text?.split("\n", 1)[0], inputId: first?.metadata?.agentHerderInputId }
    }
    answer = await askHerder({
      agent_herder_hand_out_watch: 1,
      title: session.title,
      firstLine: origin.firstLine,
      inputId: origin.inputId,
      tool_input: event.input,
    })
  } catch { return } // A missing native receipt or unavailable Herder is not a reason to block.
  if (answer.permissionDecision === "deny") throw new Error(answer.permissionDecisionReason)
}

// Admit the advice before executing the edit. Steer delivers it on the next
// model step; resume:false does not wake an idle session or start a new turn.
async function adviseEdit(ctx, event) {
  if (!EDIT_TOOLS.has(event.tool)) return
  const cwd = ctx.location?.directory
  if (!cwd) return
  try {
    const { additionalContext: text } = await askHerder({
      agent_herder_opencode_edit: 1,
      hook_event_name: "PreToolUse",
      cwd,
      tool_name: event.tool,
      tool_input: event.input,
    })
    if (text) await ctx.session.synthetic({
      sessionID: event.sessionID, text, delivery: "steer", resume: false,
    }, { signal: AbortSignal.timeout(250) })
  } catch {} // No advice or unconfirmed admission is never a reason to block or re-send.
}

export default {
  id: "agent-herder-keys",
  async setup(ctx) {
    await ctx.session.hook("prompt", event => rememberHandOut(ctx, event))
    await ctx.tool.hook("execute.before", async event => {
      await handOutWatch(ctx, event)
      await adviseEdit(ctx, event)
      await fillKeys(event)
    })
    await ctx.tool.hook("execute.after", (event) => hideKeys(event))
  },
}
