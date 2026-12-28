// Carries the items of a plan to the models of their size and the answers back. herder decides
// what starts, with which words, and what an answer means (application/coordination/hand_out.rs).
// Save a copy under your own name to run it every minute.
// Every topic participates unless handOut is false. Project parallel overrides the common limit.
// Workers use the configured folder, the item cwd or a unique matching OpenChamber project.
export const on = { cron: "* * * * *" };

const SCHEMA = {
  type: "object", required: ["outcome", "result"], additionalProperties: false,
  properties: {
    outcome: { enum: ["done", "not_done"] }, result: { type: "string", minLength: 1 },
    pr: { type: "string", minLength: 1 },
  },
};

const interval = 3 * 60000;

type Follower = { deadlineMs: number; delayMs: number; errors: number; repairs: number; base: string };

type Seen =
  | { kind: "woke"; nowMs: number }
  | { kind: "read"; pull: GitPull }
  | { kind: "read"; error: string }
  | { kind: "repaired"; outcome: string; result: string };

type Move =
  | { move: "read"; next: Follower }
  | { move: "sleep"; next: Follower }
  | { move: "repair"; note: string; next: Follower }
  | { move: "finish"; outcome: string; result: string };

const finish = (base: string, note: string, outcome = "done"): Move => ({ move: "finish", outcome, result: `${base}${note}` });

// Pure: what a follower does next after the clock moved, a check read or the
// worker's repair. followChecks below only runs the returned action.
export function advance(f: Follower, seen: Seen): Move {
  if (seen.kind === "woke") {
    if (seen.nowMs >= f.deadlineMs) return finish(f.base, "checks were not followed: 90 minutes elapsed");
    return { move: "read", next: f };
  }
  if (seen.kind === "repaired") {
    if (seen.outcome !== "done") return { move: "finish", outcome: seen.outcome, result: seen.result };
    return { move: "sleep", next: { ...f, repairs: f.repairs + 1, delayMs: interval } };
  }
  if ("error" in seen) {
    const errors = f.errors + 1;
    if (errors === 3) return finish(f.base, `checks were not followed: ${seen.error}`);
    return { move: "sleep", next: { ...f, errors, delayMs: interval } };
  }
  const { state, checks } = seen.pull;
  if (state === "CLOSED") return finish(f.base, "the PR was closed");
  if (state === "MERGED") return finish(f.base, "all checks green");
  if (seen.pull.conflict === true) {
    const decision = `The PR conflicts with ${seen.pull.base}: merge origin/${seen.pull.base} into the branch, keep both sides, push`;
    if (f.repairs === 2) return finish(f.base, `PR conflicts with ${seen.pull.base}`, "not_done");
    return { move: "repair", note: decision, next: { ...f, errors: 0 } };
  }
  if (seen.pull.conflict == null) return { move: "sleep", next: { ...f, errors: 0, delayMs: interval } };
  if (checks.pending.length || (!checks.passed && !checks.failed.length)) {
    return { move: "sleep", next: { ...f, errors: 0, delayMs: interval } };
  }
  if (!checks.failed.length) return finish(f.base, "all checks green");
  const decision = checks.failed.map(check => `${check.name}: ${check.detailsUrl || "no link"}`).join("\n");
  if (f.repairs === 2) return finish(f.base, `Failed checks:\n${decision}`, "not_done");
  return { move: "repair", note: decision, next: { ...f, errors: 0 } };
}

type Held = { topic: string; id: string; me: string; run_id: string };
export function deadRunNote(item: Held, run: any): string | undefined {
  if (!item.me.startsWith("herder-hands-") || item.me !== `herder-hands-${item.run_id}`
      || !["failed", "cancelled"].includes(run?.state)) return;
  const error = run.error || run.result?.error || "no error recorded";
  const text = typeof run.result === "string" ? run.result : JSON.stringify(run.result ?? "");
  const pr = text.match(/https:\/\/github\.com\/[^\s)]+\/pull\/\d+/)?.[0];
  return `Hand-out run ${item.run_id} ended ${run.state}: ${error}${pr ? `; PR ${pr}` : ""}`;
}

async function followChecks(answer: any, prompt: string, run: (text: string) => Promise<any>) {
  const pr = answer.pr;
  const minute = 60000;
  const started = await now();
  let follower: Follower = { deadlineMs: started + 90 * minute, delayMs: 5 * minute, errors: 0, repairs: 0, base: `${answer.result}\n${pr}\n` };
  for (;;) {
    const remaining = follower.deadlineMs - await now();
    if (remaining > 0) await sleep(Math.min(follower.delayMs, remaining));
    let move = advance(follower, { kind: "woke", nowMs: await now() });
    while (move.move !== "sleep") {
      if (move.move === "finish") return { outcome: move.outcome, result: move.result };
      if (move.move === "repair") {
        const said = await run(`${prompt}\n\n${pr}\n${move.note.startsWith("The PR conflicts with ") ? "PR conflict:" : "Failed checks:"}\n${move.note}\nFix it on the same branch of the same PR, push, answer again.`);
        move = advance(move.next, { kind: "repaired", outcome: said.outcome, result: said.result });
      } else {
        let seen: Seen;
        try {
          seen = { kind: "read", pull: await git({ op: "pull", url: pr }) };
        } catch (error) {
          seen = { kind: "read", error: error instanceof Error ? error.message : String(error) };
        }
        move = advance(move.next, seen);
      }
    }
    follower = move.next;
  }
}

export default async function main() {
  const call = (tool: string, args: unknown): Promise<any> => retry(5, async (attempt) => {
    if (attempt > 1) await sleep(30000);
    return herder(tool, args as Record<string, unknown>);
  });
  const work = async (topic: string, start: any) => {
    const item = { topic, me: start.me, id: start.id };
    const taken = await call("goal_set", { ...item, state: "active" });
    if (taken.heldBy) return { id: start.id, heldBy: taken.heldBy };
    const route = start.route.map((place: any) => ({ ...place, cwd: start.folder, retries: 2 }));
    const run = (prompt: string) => ask<any>(prompt, { route, schema: SCHEMA, maxMs: 6 * 3600000, questions: false });
    let answer: any;
    try {
      answer = await run(start.prompt);
      if (answer.outcome !== "done") answer = await run(start.prompt + "\n\nThe previous try did not finish it: " + answer.result);
      if (answer.outcome === "done" && answer.pr) answer = await followChecks(answer, start.prompt, run);
    } catch (error) { answer = { outcome: "lost", result: String(error).slice(0, 600) }; }
    await call("goal_set", { ...item, answer: { outcome: answer.outcome, result: answer.result } });
    return { id: start.id, outcome: answer.outcome };
  };
  const list = await call("goal_list", { start: 100, followsChecks: true });
  for (const item of list.held ?? []) {
    const run = (await call("workflow_status", { run_id: item.run_id }))?.run;
    const note = deadRunNote(item, run);
    if (note) await call("goal_set", { topic: item.topic, id: item.id, me: item.me, state: "open", note });
  }
  return Promise.all(list.start.map((start: any) => work(start.topic, start)));
}
