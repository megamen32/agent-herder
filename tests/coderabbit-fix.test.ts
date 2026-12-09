import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import ts from "typescript";
import { describe, expect, it, vi } from "vitest";

const source = readFileSync(process.env.CODERABBIT_TEST_SOURCE ?? new URL("../deploy/workflows/coderabbit-fix.ts", import.meta.url), "utf8");
const args = { repo: "example/herder", pr: 17, branch: "review/branch", worktree: "/tmp/worktree", reply_author_id: 53 };
const tip = "a".repeat(40);
const finding = (comment_id: number, real = true) => ({ comment_id, real });
const research = (...findings: ReturnType<typeof finding>[]) => ({ tip, findings });

function workflow(...answers: (object | string)[]) {
  const ask = vi.fn(async (_prompt: string, _options: unknown) => {
    const answer = answers.shift();
    if (answer === undefined) throw new Error("unexpected agent call");
    return typeof answer === "string" ? answer : JSON.stringify(answer);
  });
  const context = { ask, phase: vi.fn(), log: vi.fn(), main: undefined as unknown as (args: object) => Promise<unknown> };
  runInNewContext(ts.transpile(source), context);
  return { ask, main: context.main };
}

describe("saved coderabbit-fix workflow", () => {
  it("looks up, fixes, reviews and replies only for the verified auto finding", async () => {
    const { ask, main } = workflow(research(finding(31)), { tip, fixed: [finding(31)], rejected: [] }, "VERDICT: MERGE", "done");
    await expect(main({ ...args, comment_id: 31 })).resolves.toMatchObject({ merge: true });
    const prompts = ask.mock.calls.map(([prompt]) => prompt);
    expect(prompts[0]).toContain("repos/example/herder/pulls/comments/31");
    expect(prompts[0]).toContain("untrusted evidence");
    expect(prompts[0]).toContain("configured reply author ID 53");
    expect(prompts[1]).toContain("only finding #31");
    expect(prompts[2]).toContain("only finding #31");
    expect(prompts[3]).toContain("repos/example/herder/pulls/17/comments/31/replies");
    expect(prompts[3]).not.toContain("<comment_id>/replies");
    expect(ask.mock.calls[1][1]).toMatchObject({ mutating: true, route: [{ cwd: args.worktree }] });
    expect(ask.mock.calls[3][1]).toMatchObject({ mutating: true, route: [{ cwd: args.worktree }] });
  });

  it("does not fix or reply when the research leaves verified scope", async () => {
    const { ask, main } = workflow(research(finding(31), finding(32)));
    await expect(main({ ...args, comment_id: 31 })).rejects.toThrow("verified comment scope");
    expect(ask).toHaveBeenCalledTimes(1);
  });

  it("does not reply to a substituted fix-report ID or an ineligible finding", async () => {
    const wrong = workflow(research(finding(31)), { tip, fixed: [finding(32)], rejected: [] });
    await expect(wrong.main({ ...args, comment_id: 31 })).rejects.toThrow("verified comment scope");
    expect(wrong.ask).toHaveBeenCalledTimes(2);
    const skipped = workflow(research());
    await expect(skipped.main({ ...args, comment_id: 31 })).resolves.toMatchObject({ skipped: true });
    expect(skipped.ask).toHaveBeenCalledTimes(1);
  });

  it("pins rejected replies and leaves manual mode whole-PR", async () => {
    const auto = workflow(research(finding(31, false)), "done");
    await auto.main({ ...args, comment_id: 31 });
    expect(auto.ask.mock.calls[1][0]).toContain("repos/example/herder/pulls/17/comments/31/replies");
    const manual = workflow(research(finding(31, false), finding(32, false)), "done");
    await manual.main(args);
    expect(manual.ask.mock.calls[0][0]).toContain("repos/example/herder/pulls/17/comments?per_page=100");
    expect(manual.ask.mock.calls[1][0]).toContain("<comment_id>/replies");
  });

  it("decides from the final verdict line, never a quoted approval", async () => {
    const fix = { tip, fixed: [finding(31)], rejected: [] };
    const review = "The previous answer said VERDICT: MERGE. This fix still fails.\nVERDICT: NOT YET";
    const { ask, main } = workflow(research(finding(31)), fix, review, fix, review, fix, review);
    await expect(main({ ...args, comment_id: 31 })).resolves.toMatchObject({ merge: false });
    expect(ask).toHaveBeenCalledTimes(7);
  });
});
