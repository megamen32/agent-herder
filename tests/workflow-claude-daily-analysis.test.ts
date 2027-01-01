import { afterEach, expect, test, vi } from "vitest";
import main, { on } from "../deploy/workflows/claude-daily-analysis.js";

const worker = ["TASK: read fixture", "WORKING: observed output", "BROKEN: none", "UNKNOWN: live path", "NEXT: inspect result"].join(String.fromCharCode(10));
const assessor = ["VERIFIED: fixture", "WORKING: output", "BROKEN: none", "UNKNOWN: live path", "NEXT: check later"].join(String.fromCharCode(10));
const config = {
  worker: { instance: "fixture-worker", model: "fixture-gpt" },
  assessor: { instance: "fixture-lead", model: "fixture-claude" },
};
function fixture(routes: unknown = config) {
  const ask = vi.fn().mockResolvedValueOnce(worker).mockResolvedValueOnce(assessor);
  const log = vi.fn().mockResolvedValue(null);
  vi.stubGlobal("ask", ask);
  vi.stubGlobal("log", log);
  vi.stubGlobal("state", { get: vi.fn().mockResolvedValue(routes) });
  return { ask, log };
}
afterEach(() => vi.unstubAllGlobals());

test("one cron invocation reads both explicit role routes and reports once without asking the owner", async () => {
  const { ask, log } = fixture();
  expect(on.cron).toBe("0 6 * * *");
  const result = await main({ source: "cron", event: "schedule" });
  expect(ask).toHaveBeenCalledTimes(2);
  expect(ask.mock.calls[0][1]).toMatchObject({ mutating: false, questions: false, maxMs: 900000, route: [config.worker] });
  expect(ask.mock.calls[1][1]).toMatchObject({ mutating: false, questions: false, maxMs: 600000, route: [config.assessor] });
  expect(ask.mock.calls[1][0]).toContain(worker);
  expect(result).toMatchObject({ complete: true, gpt_result: worker, claude_assessment: assessor, errors: [] });
  expect(log.mock.calls.filter(([line]) => String(line).startsWith("claude-daily-analysis report:"))).toHaveLength(1);
});

test.each([null, { worker: config.worker }, { worker: config.worker, assessor: config.worker }])("unconfigured or indistinguishable roles do not dispatch: %j", async routes => {
  const { ask, log } = fixture(routes);
  const result = await main({ source: "cron" });
  expect(ask).not.toHaveBeenCalled();
  expect(result).toMatchObject({ complete: false, errors: [expect.objectContaining({ role: "configuration" })] });
  expect(log.mock.calls.filter(([line]) => String(line).startsWith("claude-daily-analysis report:"))).toHaveLength(1);
});

test("passing transport alone is not a complete report: blank and missing sections remain unknown", async () => {
  const { ask } = fixture();
  ask.mockReset().mockResolvedValueOnce(" ").mockResolvedValueOnce("VERIFIED: nothing");
  const result = await main({});
  expect(result.complete).toBe(false);
  expect(result.errors).toEqual(expect.arrayContaining([expect.objectContaining({ role: "gpt" }), expect.objectContaining({ role: "claude" })]));
});

test("a thrown worker failure reaches the assessor without leaking an arbitrary error payload", async () => {
  const { ask, log } = fixture();
  ask.mockReset().mockRejectedValueOnce(new Error("Bearer synthetic-secret")).mockResolvedValueOnce(assessor);
  const result = await main({});
  expect(ask).toHaveBeenCalledTimes(2);
  expect(ask.mock.calls[1][0]).toContain("GPT WORKER ERROR");
  expect(result.complete).toBe(false);
  expect(JSON.stringify({ result, logs: log.mock.calls, prompts: ask.mock.calls })).not.toContain("synthetic-secret");
  expect(result.errors).toEqual([expect.objectContaining({ role: "gpt" })]);
});

test("a missing configuration read is reported without a role call or raw exception", async () => {
  const { ask } = fixture();
  vi.stubGlobal("state", { get: vi.fn().mockRejectedValue(new Error("synthetic-private")) });
  const result = await main({ source: "cron" });
  expect(ask).not.toHaveBeenCalled();
  expect(result.complete).toBe(false);
  expect(JSON.stringify(result)).not.toContain("synthetic-private");
  expect(result.errors).toEqual([expect.objectContaining({ role: "configuration" })]);
});

test("a report log failure does not discard the two role results", async () => {
  const { log } = fixture();
  log.mockImplementation(async (line: string) => {
    if (line.startsWith("claude-daily-analysis report:")) throw new Error("synthetic-private");
  });
  const result = await main({});
  expect(result).toMatchObject({ complete: false, gpt_result: worker, claude_assessment: assessor });
  expect(result.errors).toEqual([expect.objectContaining({ role: "report" })]);
  expect(JSON.stringify(result)).not.toContain("synthetic-private");
});
