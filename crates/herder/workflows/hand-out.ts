// Carries the items of a plan to the models of their size and the answers back. herder decides
// what starts, with which words, and what an answer means (application/coordination/hand_out.rs).
// Save a copy under your own name to run it every minute.
// Every topic participates unless handOut is false. Project parallel overrides the common limit.
// Workers use the configured folder, the item cwd or a unique matching OpenChamber project.
// A place of members of the mail (ChatGPT Dots) gets the item by one letter (hand_out_member.rs).
export const on = { cron: "* * * * *" };

const SCHEMA = {
  type: "object", required: ["outcome", "result"], additionalProperties: false,
  properties: {
    outcome: { enum: ["done", "not_done"] }, result: { type: "string", minLength: 1 },
    pr: { type: "string", minLength: 1 },
  },
};

const interval = 3 * 60000;
const quotaWaitMs = 60 * 60000;
const quotaHoldMarker = /\[hand-out-quota-until:(\d+)\]/;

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

function quotaResetAt(error: unknown): number | undefined {
  const text = String(error);
  const numeric = text.match(/(?:reset_at_ms|resetAtMs|resets_at_ms|resetsAtMs|reset_at|resetAt|resets_at|resetsAt)["']?\s*[:=]\s*["']?(\d{10,13})/i);
  if (numeric) {
    const value = Number(numeric[1]);
    return Number.isFinite(value) ? (numeric[1].length <= 10 ? value * 1000 : value) : undefined;
  }
  const date = text.match(/reset(?:s)?(?:\s+at|_at)?[^0-9]*(\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:?\d\d)?)/i)?.[1];
  if (!date) return undefined;
  const parts = date.match(/^(\d{4})-(\d\d)-(\d\d)[T ](\d\d):(\d\d):(\d\d)(?:\.(\d+))?(Z|[+-]\d\d:?\d\d)?$/);
  if (!parts) return undefined;
  const year = Number(parts[1]);
  const month = Number(parts[2]);
  const day = Number(parts[3]);
  const y = year - (month <= 2 ? 1 : 0);
  const era = Math.floor(y / 400);
  const yearOfEra = y - era * 400;
  const dayOfYear = Math.floor((153 * (month + (month > 2 ? -3 : 9)) + 2) / 5) + day - 1;
  const dayOfEra = yearOfEra * 365 + Math.floor(yearOfEra / 4) - Math.floor(yearOfEra / 100) + dayOfYear;
  const days = era * 146097 + dayOfEra - 719468;
  let value = days * 86400000 + Number(parts[4]) * 3600000 + Number(parts[5]) * 60000 + Number(parts[6]) * 1000;
  if (parts[8] && parts[8] !== "Z") {
    const offset = parts[8].match(/^([+-])(\d\d):?(\d\d)$/);
    if (offset) value -= (Number(offset[2]) * 60 + Number(offset[3])) * 60000 * (offset[1] === "+" ? 1 : -1);
  }
  return value;
}

function longQuotaHold(error: unknown, route: any[], nowMs: number): { until: number; note: string } | undefined {
  const text = String(error);
  if (!/(quota|usage limit|plan window|limit exhausted)/i.test(text)) return undefined;
  const until = quotaResetAt(text);
  if (until === undefined || until <= nowMs || until - nowMs <= quotaWaitMs) return undefined;
  const models = route.filter(place => place.model).map(place => String(place.model));
  const names = models.length ? models.join(", ") : "the configured route";
  const label = text.match(/\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:?\d\d)?/)?.[0] ?? `${until} ms since Unix epoch`;
  return { until, note: `Quota hold for ${names} until ${label} [hand-out-quota-until:${until}]` };
}

function heldUntil(note: unknown): number | undefined {
  const value = String(note ?? "").match(quotaHoldMarker)?.[1];
  return value ? Number(value) : undefined;
}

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

type Part = { members: string[] } | { models: any[] };

// The route in parts: a place of members of the mail alone, the models next to each other together.
export function parts(route: any[]): Part[] {
  const out: Part[] = [];
  for (const place of route) {
    const last = out[out.length - 1];
    if (place.members) out.push({ members: place.members });
    else if (last && "models" in last) last.models.push(place);
    else out.push({ models: [place] });
  }
  return out;
}

// `args` may shorten the member limits and the look interval (tests); herder keeps the usual ones.
export default async function main(args: { takeMs?: number; quietMs?: number; lookMs?: number } = {}) {
  const call = (tool: string, args: unknown): Promise<any> => retry(5, async (attempt) => {
    if (attempt > 1) await sleep(30000);
    return herder(tool, args as Record<string, unknown>);
  });
  const work = async (topic: string, start: any) => {
    const item = { topic, me: start.me, id: start.id };
    const taken = await call("goal_set", { ...item, state: "active" });
    if (taken.heldBy) return { id: start.id, heldBy: taken.heldBy };
    let asked = 0;
    const run = (prompt: string, places: any[]) => {
      asked += 1;
      const route = places.map((place: any) => ({ ...place, cwd: start.folder, retries: 2 }));
      return ask<any>(prompt, { route, schema: SCHEMA, maxMs: 6 * 3600000, questions: false, releaseLongQuota: true });
    };
    // A member of the mail gets the item and one letter; herder decides who and what its answers mean.
    const give = async (members: string[], prompt: string): Promise<any> => {
      const hand = { topic, id: start.id, members, prompt, folder: start.folder };
      const rooms: Record<string, unknown> = {};
      for (const seen of (await call("goal_list", { hand })).hand.seen) {
        if (seen.why || !seen.session) continue;
        try { rooms[seen.id] = await herder("session_messages", { session_ref: seen.session, last: 100 }); } catch (_) { /* an unread room holds nothing back */ }
      }
      const chosen = (await call("goal_list", { hand: { ...hand, rooms } })).hand;
      if (!chosen.pick) return { back: true, note: `No member of ${members.join(", ")} was free: ${chosen.seen.map((s: any) => `${s.id} ${s.why}`).join("; ")}.` };
      const member = chosen.pick.id;
      asked += 1;
      // Written in the member's name, so that herder sends no letter of its own: the one below is the only one.
      await call("goal_set", { topic, me: member, id: start.id, state: "open", assignee: member });
      const givenMs = await now();
      const nonce = `${start.me}-${start.id}-${givenMs}`;
      let reminded = false;
      const sent = await call("mailbox_post", { topic: chosen.pick.topic, me: start.me, to: [member], tag: "important", text: chosen.letter, nonce });
      const watch = { topic, id: start.id, member, givenMs, letterTopic: chosen.pick.topic, letterSeq: sent.post?.seq, takeMs: args.takeMs, quietMs: args.quietMs };
      for (;;) {
        await sleep(args.lookMs ?? 60000);
        const seen = (await call("goal_list", { watch: { ...watch, reminded } })).watch;
        if (seen.step === "remind") {
          await call("mailbox_post", { topic: chosen.pick.topic, me: start.me, to: [member], tag: "important", text: seen.text, nonce: `${nonce}-remind` });
          reminded = true;
          continue;
        }
        if (seen.step === "wait") continue;
        if (seen.step === "gone") return { gone: true };
        await call("goal_set", { ...item, state: "active", assignee: start.me, note: seen.note });
        if (seen.step === "done") return { outcome: "done", result: seen.note, pr: seen.pr, member };
        await call("mailbox_post", { topic: chosen.pick.topic, me: start.me, to: [member], tag: "log", text: seen.late, nonce: `${nonce}-late` });
        return { back: true, note: seen.note };
      }
    };
    let answer: any;
    let prompt = start.prompt;
    try {
      const all = parts(start.route);
      for (let n = 0; n < all.length && !answer; n++) {
        const part = all[n];
        if ("members" in part) {
          const said = await give(part.members, prompt);
          if (said.gone) return { id: start.id, outcome: "gone" };
          if (said.back) { prompt += `\n\nA member of the mail had this item before you: ${said.note}`; continue; }
          answer = said;
          // One repair goes to the same member by the same way, the next ones to the models after it.
          const after = all.slice(n + 1).flatMap(rest => "models" in rest ? rest.models : []);
          let repairs = 0;
          const repair = async (text: string) => {
            repairs += 1;
            const again = repairs === 1 ? await give([said.member], text) : { back: true };
            if (again.gone) throw new Error("the item was given to somebody else");
            if (!again.back) return again;
            if (!after.length) return { outcome: "not_done", result: again.note ?? "no place left for the repair" };
            return run(text, after);
          };
          if (answer.pr) answer = await followChecks(answer, prompt, repair);
        } else {
          answer = await run(prompt, part.models);
          if (!start.planner && answer.outcome !== "done") answer = await run(prompt + "\n\nThe previous try did not finish it: " + answer.result, part.models);
          if (answer.outcome === "done" && answer.pr) answer = await followChecks(answer, prompt, text => run(text, part.models));
        }
      }
      if (!answer) answer = { outcome: "not_done", result: prompt.slice(start.prompt.length).trim() };
    } catch (error) {
      const hold = longQuotaHold(error, start.route, await now());
      if (hold) {
        await call("goal_set", { ...item, state: "open", assignee: "", note: hold.note });
        return { id: start.id, outcome: "quota_wait", until: hold.until };
      }
      // Herder proved that nothing was sent (the node stayed busy): the item is open for the next run.
      const busy = (error as any)?.unsent === true && (error as any)?.busy === true;
      answer = { outcome: busy ? "unsent" : "lost", result: String(error).slice(0, 600) };
    }
    await call("goal_set", { ...item, answer: { outcome: answer.outcome, result: answer.result, again: Math.max(0, asked - 1) } });
    return { id: start.id, outcome: answer.outcome };
  };
  const list = await call("goal_list", { start: 100, followsChecks: true });
  // A place whose sign-in was refused is passed over for an hour; its coordinator gets one letter (same nonce, one letter).
  for (const letter of list.letters ?? []) {
    try { await herder("mailbox_post", { ...letter, tag: "important" }); } catch (_) { /* the next run writes it */ }
  }
  const nowMs = await now();
  const started = Promise.all(list.start.filter((start: any) => {
    const until = heldUntil(start.note);
    return until === undefined || until <= nowMs;
  }).map((start: any) => work(start.topic, start)));
  for (const item of list.held ?? []) {
    try {
      const run = (await herder("workflow_status", { run_id: item.run_id }))?.run;
      const note = deadRunNote(item, run);
      if (note) await call("goal_set", { topic: item.topic, id: item.id, me: item.me, state: "open", note });
    } catch (_) { /* Unknown run state is not evidence that its item is abandoned. */ }
  }
  return started;
}
