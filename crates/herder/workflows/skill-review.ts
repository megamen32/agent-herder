// Saved-workflow I/O shim. Review decisions, snapshots and receipt checks live in Rust.
// Run on the host of the inventory. For cron, set workflow state `destination` to
// {target: <Herder MCP target>, instance_ref: <local skill instance>}.
export const on = { cron: "0 7 * * 0", enabled: false }; // 10:00 Moscow; enable only after configuring the owner instance.
const topic = "agent-herder", me = "skill-review";
const again = { onCut: "repeat" as const };
const toolValue = (value: any) => typeof value === "string" ? JSON.parse(value) : value;

async function adapter(flags: string[], input: unknown) {
  const script = `set -eu
bin="${'${HERDER_HTTP:-}'}"
if [ -z "$bin" ]; then bin="$(command -v herder-http || true)"; fi
if [ -z "$bin" ]; then
  worker="$(command -v herder_process_worker || true)"
  if [ -n "$worker" ]; then bin="$(dirname "$(readlink -f "$worker")")/herder-http"; fi
fi
[ -x "$bin" ] || { echo "herder-http not found beside the running worker" >&2; exit 127; }
exec "$bin" "$@"`;
  const result = await exec({
    argv: ["bash", "-c", script, "skill-review", ...flags], stdin: JSON.stringify(input),
    timeoutMs: 120000, ...again,
  });
  if (result.exitCode !== 0 || result.truncated) {
    throw Error(`skill review failed: ${result.stderr.trim() || `exit ${result.exitCode}, truncated=${result.truncated}`}`);
  }
  return JSON.parse(result.stdout);
}

const step = (input: unknown) => adapter(["--skill-review-step"], input);
const goal = (args: object) => herder("goal_set", { topic, me, ...args });

async function readTask(id: string) {
  try {
    const found = await herder("goal_list", { topic, id });
    if (found?.item?.id !== id) throw Error(`Missing goal_list receipt for ${id}`);
    return found.item;
  } catch (error) {
    if (String(error).includes("goal_list was refused: task_not_found")) return null;
    throw error;
  }
}

export default async function main(args: { days?: number; manual?: boolean; target?: string; instance_ref?: string } = {}) {
  const at = await now();
  const entries = await state.list();
  const entry = entries.find(item => item.key === "review");
  const stored = entry?.value ?? {};
  let revision = entry?.revision ?? 0;
  async function save(value: any) {
    revision = (await state.set("review", value, { expectedRevision: revision })).revision;
  }
  async function close(value: any, note: string) {
    const id = value.pending.id;
    const receipt = await goal({ id, state: "done", note });
    if ((receipt?.task ?? receipt?.item)?.state !== "done") throw Error(`Missing close receipt for ${id}`);
    await save({ ...value, pending: null });
  }
  if (stored.pending) {
    const id = stored.pending.id;
    const task = await readTask(id);
    const plan = await step({ step: "resume", stored, task });
    if (plan.action === "clear") {
      await save({ ...stored, pending: null });
      return { id, waiting: false };
    }
    if (plan.action === "close") {
      await close(stored, plan.note);
      return { id, waiting: false };
    }
    if (plan.action === "ask") await goal(plan.question);
    if (plan.action === "ask" || plan.action === "wait") return { id, waiting: true };

    const receipts = [];
    // extension_set is a desired-state switch. Repeating it reads/confirms state,
    // including changed:false for a skill that was already switched.
    for (const call of plan.mutations ?? []) {
      try {
        receipts.push(toolValue(await mcp(call.target, call.tool, call.args, again)));
      } catch (error) {
        receipts.push({ error: String(error).slice(0, 300) });
      }
    }
    const result = await step({ step: "finish", now: at, stored, task, receipts });
    await save(result.stored);
    await close(result.stored, result.note);
    return { id, decision: plan.action, failed: result.failed, waiting: false };
  }

  const configured = entries.find(item => item.key === "destination")?.value;
  const target = args.target ?? configured?.target;
  const instance_ref = args.instance_ref ?? configured?.instance_ref;
  if (typeof target !== "string" || !target.trim() || typeof instance_ref !== "string" || !instance_ref.trim()) {
    throw Error("Configure skill-review with the Herder MCP target and a local instance_ref before scheduling.");
  }
  const listing = toolValue(await mcp(target, "extension_list", { instance_ref, kind: "skill" }, again));
  const projects = toolValue(await mcp(target, "discover_instances", { kind: "projects", instance_ref }, again));
  const days = Math.max(1, Math.min(3650, Math.floor(args.days ?? 35)));
  const report = await adapter(["--skill-review", String(days)], {
    now: at, kept: stored.kept ?? {}, instance_ref, listing, projects,
  });
  await state.set("last", report);
  const plan = await step({
    step: "prepare", now: at, stored, destination: { target, instance_ref }, proposals: report.proposals,
  });
  if (!plan.question) return { report, proposals: [], waiting: false };
  if (!args.manual) {
    // Save before asking so even an interrupted send can be reconciled by id.
    await save(plan.stored);
    await goal(plan.question);
  }
  return { report, proposals: plan.stored.pending.proposals, question: plan.question, waiting: !args.manual };
}
