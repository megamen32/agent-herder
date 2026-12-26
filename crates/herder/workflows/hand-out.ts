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

async function followChecks(answer: any, prompt: string, run: (text: string) => Promise<any>) {
  const pr = answer.pr;
  const match = PR.exec(pr);
  if (!match) return { ...answer, result: `${answer.result}\nchecks were not followed: invalid PR address` };
  const [, owner, repo, number] = match;
  const url = `https://api.github.com/repos/${owner}/${repo}/commits/refs%2Fpull%2F${number}%2Fhead/check-runs?per_page=100`;
  const minute = 60000;
  const deadline = await now() + 90 * minute;
  let delay = 10 * minute;
  let errors = 0;
  let repairs = 0;
  const finish = (note: string, outcome = "done") => ({ outcome, result: `${answer.result}\n${pr}\n${note}` });
  for (;;) {
    const remaining = deadline - await now();
    if (remaining > 0) await sleep(Math.min(delay, remaining));
    if (await now() >= deadline) return finish("checks were not followed: 90 minutes elapsed");
    delay = 5 * minute;
    let decision: string;
    try {
      const response = await http({ method: "GET", url, headers: { "User-Agent": "agent-herder" }, retries: 0, redirects: 0 });
      if (response.status !== 200) throw new Error(`HTTP ${response.status}`);
      if (!Array.isArray(response.json?.check_runs)) throw new Error("missing check runs");
      decision = decideChecks(response.json.check_runs);
      errors = 0;
    } catch (error) {
      if (++errors === 3) return finish(`checks were not followed: ${error instanceof Error ? error.message : String(error)}`);
      continue;
    }
    if (decision === "wait") continue;
    if (decision === "green") return finish("all checks green");
    if (repairs === 2) return finish(`Failed checks:\n${decision}`, "not_done");
    answer = await run(`${prompt}\n\n${pr}\nFailed checks:\n${decision}\nFix it on the same branch of the same PR, push, answer again.`);
    if (answer.outcome !== "done") return answer;
    repairs++;
    delay = 10 * minute;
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
    ((await call("goal_list", { topic, start: config.parallel ?? 4 })).start ?? []).map((start: any) => ({ topic, start }))));
  return Promise.all(topics.flat().map(({ topic, start }: any) => work(topic, start)));
}
