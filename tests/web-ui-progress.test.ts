import { describe, expect, it } from "vitest";
import { boardContext, boardRequest, boardStep, failureText, planAddress } from "../src/web-ui/session-metadata.js";

const context = boardContext("light", (name) => ` ${name}-value `);
const step = (method: string, params: Record<string, unknown> = {}, id?: number) => boardStep({ jsonrpc: "2.0", id, method, params }, context);

describe("the progress board inside herder", () => {
  it("gets herder's theme and colours under its own names", () => {
    expect(context.theme).toBe("light");
    expect(context.styles.variables).toMatchObject({ "--ink": "--text-value", "--hot": "--accent-value" });
    expect(boardContext(undefined, () => "")).toEqual({ theme: "dark", styles: { variables: {} } });
    expect(step("ui/initialize", { protocolVersion: "2026-01-26" }, 1)).toMatchObject({ kind: "reply", id: 1, result: { protocolVersion: "2026-01-26", hostContext: context } });
  });
  it("reads with GET and sends only the owner's answer with POST", () => {
    const read = boardRequest("workflow_runs", { state: "waiting" });
    expect(read.init.method).toBeUndefined();
    expect(new URL(read.url, "https://h").searchParams.get("arguments")).toBe('{"state":"waiting"}');
    const said = boardRequest("goal_set", { id: "x" });
    expect([said.url, said.init.method, said.init.body]).toEqual(["/api/progress", "POST", '{"id":"x"}']);
    expect(step("tools/call", { name: "goal_list", arguments: {} }, 2)).toMatchObject({ kind: "call", id: 2 });
  });
  it("opens only web links, follows the height and refuses the rest", () => {
    expect(step("ui/open-link", { url: "https://github.com/o/r/pull/1" }, 3)).toEqual({ kind: "open", id: 3, url: "https://github.com/o/r/pull/1" });
    expect(step("ui/open-link", { url: "javascript:alert(1)" }, 4).kind).toBe("refuse");
    expect(step("ui/notifications/size-changed", { height: 512.4 })).toEqual({ kind: "height", height: 513 });
    expect(step("ui/notifications/size-changed", { height: "x" }).kind).toBe("none");
    expect(step("ui/message", {}, 5).kind).toBe("refuse");
    expect(boardStep({ method: "ui/initialize", id: 1 }, context).kind).toBe("none");
  });
  it("keeps the plan of the chosen project in the address", () => {
    expect(step("herder/plan", { topic: "vpn-panel", view: "row" })).toEqual({ kind: "plan", topic: "vpn-panel", view: "row", waits: false });
    expect(step("herder/plan", { waits: true })).toEqual({ kind: "plan", topic: "", view: "", waits: true });
    expect(planAddress("https://h/unfinished?plan=a", "", true)).toBe("https://h/unfinished?view=waits");
    expect(planAddress("https://h/unfinished#x", "vpn-panel")).toBe("https://h/unfinished?plan=vpn-panel#x");
    expect(planAddress("https://h/unfinished?plan=a", "")).toBe("https://h/unfinished");
  });
  it("deep-links to a single item and clears it when returning to the plan", () => {
    expect(step("herder/plan", { topic: "p", item: "one/two" })).toMatchObject({ item: "one/two" });
    const detail = planAddress("https://h/unfinished", "p", false, "one/two");
    expect(detail).toBe("https://h/unfinished?plan=p&item=one%2Ftwo");
    expect(planAddress(detail, "p")).toBe("https://h/unfinished?plan=p");
  });
  it("says when a sign-in is needed", () => {
    expect(failureText(401)).toContain("вход владельца");
    expect(failureText(502)).toBe("ошибка 502");
  });
});
