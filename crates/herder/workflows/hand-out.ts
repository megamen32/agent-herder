// Carries the items of a plan to the models of their size and the answers back. herder decides
// what starts, with which words, and what an answer means (application/coordination/hand_out.rs).
// Save a copy under your own name to run it every minute.
// State: config { enabled, topics, parallel? }.
export const on = { cron: "* * * * *" };

const PR = /^https:\/\/github\.com\/([\w-]+)\/([\w.-]+)\/pull\/([1-9]\d*)$/;
const SCHEMA = {
  type: "object", required: ["outcome", "result"], additionalProperties: false,
  properties: {
    outcome: { enum: ["done", "not_done"] }, result: { type: "string", minLength: 1 },
    pr: { type: "string", pattern: PR.source },
  },
};
const parsed = (value: any): any => (typeof value === "string" ? JSON.parse(value) : value);

type Check = { id: number; name: string; status: string; conclusion: string | null; details_url: string | null };

export function decideChecks(runs: Check[]) {
  const newest = new Map<string, Check>();
  for (const run of runs) {
    if (run.id > (newest.get(run.name)?.id ?? -1)) newest.set(run.name, run);
  }
  const checks = Array.from(newest.values());
  if (!checks.length || checks.some(check => check.status !== "completed")) return "wait";
  return checks.filter(check => !["success", "neutral", "skipped"].includes(check.conclusion ?? ""))
    .map(check => `${check.name}: ${check.details_url ?? "no link"}`).join("\n") || "green";
}

type Follower = { deadlineMs: number; delayMs: number; errors: number; repairs: number; base: string };

type Seen =
  | { kind: "woke"; nowMs: number }
  | { kind: "read"; runs?: Check[]; error?: string }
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
    return { move: "sleep", next: { ...f, repairs: f.repairs + 1, delayMs: 10 * 60000 } };
  }
  if (seen.error !== undefined) {
    const errors = f.errors + 1;
    if (errors === 3) return finish(f.base, `checks were not followed: ${seen.error}`);
    return { move: "sleep", next: { ...f, errors, delayMs: 5 * 60000 } };
  }
  const decision = decideChecks(seen.runs ?? []);
  if (decision === "wait") return { move: "sleep", next: { ...f, errors: 0, delayMs: 5 * 60000 } };
  if (decision === "green") return finish(f.base, "all checks green");
  if (f.repairs === 2) return finish(f.base, `Failed checks:\n${decision}`, "not_done");
  return { move: "repair", note: decision, next: { ...f, errors: 0 } };
}

async function followChecks(answer: any, prompt: string, run: (text: string) => Promise<any>) {
  const pr = answer.pr;
  const match = PR.exec(pr);
  if (!match) return { ...answer, result: `${answer.result}\nchecks were not followed: invalid PR address` };
  const [, owner, repo, number] = match;
  const url = `https://api.github.com/repos/${owner}/${repo}/commits/refs%2Fpull%2F${number}%2Fhead/check-runs?per_page=100`;
  const minute = 60000;
  const started = await now();
  let follower: Follower = { deadlineMs: started + 90 * minute, delayMs: 10 * minute, errors: 0, repairs: 0, base: `${answer.result}\n${pr}\n` };
  for (;;) {
    const remaining = follower.deadlineMs - await now();
    if (remaining > 0) await sleep(Math.min(follower.delayMs, remaining));
    let move = advance(follower, { kind: "woke", nowMs: await now() });
    while (move.move !== "sleep") {
      if (move.move === "finish") return { outcome: move.outcome, result: move.result };
      if (move.move === "repair") {
        const said = await run(`${prompt}\n\n${pr}\nFailed checks:\n${move.note}\nFix it on the same branch of the same PR, push, answer again.`);
        move = advance(move.next, { kind: "repaired", outcome: said.outcome, result: said.result });
      } else {
        let seen: Seen;
        try {
          const response = await http({ method: "GET", url, headers: { "User-Agent": "agent-herder" }, retries: 0, redirects: 0 });
          if (response.status !== 200) throw new Error(`HTTP ${response.status}`);
          if (!Array.isArray(response.json?.check_runs)) throw new Error("missing check runs");
          seen = { kind: "read", runs: response.json.check_runs };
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
  const config = parsed(await state.get("config"));
  if (!config?.enabled) return "disabled";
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
  const topics = await Promise.all((config.topics ?? []).map(async (topic: string) =>
    ((await call("goal_list", { topic, start: config.parallel ?? 4, followsChecks: true })).start ?? []).map((start: any) => ({ topic, start }))));
  return Promise.all(topics.flat().map(({ topic, start }: any) => work(topic, start)));
}
