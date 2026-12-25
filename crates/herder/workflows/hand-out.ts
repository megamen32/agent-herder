// Carries the items of a plan to the models of their size and the answers back. herder decides
// what starts, with which words, and what an answer means (application/coordination/hand_out.rs).
// Save a copy under your own name to run it every minute.
// State: config { enabled, target, topics, parallel? }; target is herder's own MCP address.
export const on = { cron: "* * * * *" };

const SCHEMA = {
  type: "object", required: ["outcome", "result"], additionalProperties: false,
  properties: { outcome: { enum: ["done", "not_done"] }, result: { type: "string", minLength: 1 } },
};
const parsed = (value: any): any => (typeof value === "string" ? JSON.parse(value) : value);

export default async function main() {
  const config = parsed(await state.get("config"));
  if (!config?.enabled) return "disabled";
  const call = (tool: string, args: unknown): Promise<any> => retry(5, async (attempt) => {
    if (attempt > 1) await sleep(30000);
    return parsed(await mcp(config.target, tool, args));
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
    } catch (error) { answer = { outcome: "lost", result: String(error).slice(0, 600) }; }
    await call("goal_set", { ...item, answer });
    return { id: start.id, outcome: answer.outcome };
  };
  const topics = await Promise.all((config.topics ?? []).map(async (topic: string) =>
    ((await call("goal_list", { topic, start: config.parallel ?? 4 })).start ?? []).map((start: any) => ({ topic, start }))));
  return Promise.all(topics.flat().map(({ topic, start }: any) => work(topic, start)));
}
