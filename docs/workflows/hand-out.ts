// Hands out shared items by itself, so whoever wrote the plan spends no tokens on it.
// A program without a model: every minute it takes the items that may start, gives each to the
// models of its size (goal_list: route), and closes it with the answer.
// It starts only items that have a size, in topics listed in its state, whose project has a folder
// and whose models have a place («Модели по размеру дела» in Settings).
// State: config { enabled, target, topics, parallel? }.

export type Place = { instance: string; model?: string };
export type Item = {
  id: string; from: string; text: string; check?: string; note?: string; state: string; standing: string; assignee?: string;
  size?: "S" | "M" | "L"; after?: string[]; route?: Place[]; folder?: string | null;
};
export type Answer = { done: boolean; result: string };

const ME = "herder-hands";
const TRIES = 2;
const PARALLEL = 4;
const ASK_LIMIT_MS = 6 * 60 * 60000;
const SCHEMA = {
  type: "object", required: ["done", "result"], additionalProperties: false,
  properties: { done: { type: "boolean" }, result: { type: "string", minLength: 1 } },
};

/** Items to start now. goal_list is not ordered by the plan, so items that others wait for go first. */
export function startable(tasks: Item[], parallel: number): Item[] {
  const busy = tasks.filter((task) => task.assignee === ME && task.standing === "held").length;
  const waited = (id: string) => tasks.filter((task) => (task.after ?? []).some((before) => before.toLowerCase() === id.toLowerCase())).length;
  return tasks
    .filter((task) => task.standing === "free" && !!task.size && !!task.folder && !!task.route?.length)
    .sort((a, b) => waited(b.id) - waited(a.id))
    .slice(0, Math.max(0, parallel - busy));
}

/** What the worker needs and nothing else: the item, its check, and what the items before it left. */
export function brief(topic: string, item: Item, tasks: Item[], refused: string | null): string {
  const before = tasks.filter((task) => (item.after ?? []).some((id) => id.toLowerCase() === task.id.toLowerCase()) && task.note);
  return [
    `You do one item of the shared list "${topic}": ${item.id}.\n\n${item.text}`,
    item.check ? `Done when: ${item.check}` : "",
    before.length ? `Results of the items before it:\n${before.map((task) => `- ${task.id}: ${task.note}`).join("\n")}` : "",
    item.note ? `Said about this item earlier: ${item.note}` : "",
    refused ? `The previous try did not finish it: ${refused}` : "",
    "Work in the current folder and follow its AGENTS.md. Do only this item. Other agents work beside you: use your own git worktree and branch for changes. One check of the result is enough. Do not ask the owner and do not change the shared list; that is done for you.",
    "Answer done: true with a result others can build on (what changed, where, the output of the check). If you could not finish, answer done: false and say in result what stopped you.",
  ].filter(Boolean).join("\n\n");
}

/** What to write to the list after the tries: closed, given to stronger models, or left for the author. */
export function outcome(item: Item, answer: Answer): Record<string, unknown> {
  if (answer.done) return { state: "done", note: answer.result };
  const next = item.size === "S" ? "M" : item.size === "M" ? "L" : null;
  const note = `Not finished as ${item.size}: ${answer.result}`;
  return next ? { state: "open", size: next, note } : { state: "blocked", assignee: item.from, note };
}

const parsed = (value: any): any => (typeof value === "string" ? JSON.parse(value) : value);

export default async function main() {
  const config = parsed(await state.get("config"));
  if (!config?.enabled) return "disabled";
  const call = async (tool: string, args: unknown): Promise<any> => parsed(await mcp(config.target, tool, args));

  const work = async (topic: string, item: Item, tasks: Item[]) => {
    const set = (change: Record<string, unknown>) => retry(5, async (attempt) => {
      if (attempt > 1) await sleep(30000);
      return call("goal_set", { topic, me: ME, id: item.id, ...change });
    });
    const taken = await set({ state: "active", assignee: ME });
    if (taken?.heldBy) return { id: item.id, heldBy: taken.heldBy };
    const route = item.route!.map((place) => ({ ...place, cwd: item.folder!, retries: 2 }));
    let answer: Answer = { done: false, result: "" };
    for (let attempt = 0; attempt < TRIES && !answer.done; attempt++) {
      try { answer = await ask<Answer>(brief(topic, item, tasks, answer.result || null), { route, schema: SCHEMA, maxMs: ASK_LIMIT_MS, questions: false }); }
      catch (error) { answer = { done: false, result: String(error).slice(0, 600) }; }
    }
    const change = outcome(item, answer);
    await set(change);
    return { id: item.id, ...change };
  };

  const results: unknown[] = [];
  for (const topic of config.topics ?? []) {
    try {
      const tasks: Item[] = (await call("goal_list", { topic, all: true }))?.tasks ?? [];
      const chosen = startable(tasks, config.parallel ?? PARALLEL);
      // The next run a minute later sees what this one has taken, so topics may wait for each other.
      results.push(...await Promise.all(chosen.map((item) => work(topic, item, tasks).catch((error) => ({ id: item.id, error: String(error).slice(0, 300) })))));
    } catch (error) { results.push({ topic, error: String(error).slice(0, 300) }); }
  }
  return results;
}
