import { describe, expect, it, vi } from "vitest";
import { controlMethods, controlMutation, controlRequest, controlResponse, runControl } from "../src/ahap-control.js";
import { PassThrough } from "node:stream";
import { serveOpenCodeAhap } from "../src/ahap-opencode-runner.js";
import { serveCodexAhap } from "../src/ahap-codex-runner.js";
import { serveBrowserChatAhap } from "../src/ahap-browser-runner.js";
import { serveClaudeAhap } from "../src/ahap-claude-runner.js";

describe("AHAP controls", () => {
  it.each(["opencode", "v22", "codex", "chatgpt", "claude"])("enforces negotiated %s methods on the wire", async family => {
    const harness = family === "v22" ? "opencode" : family;
    const pinned = harness === "opencode" ? "provider/pinned" : "pinned";
    const input = new PassThrough(), output = new PassThrough();
    const scope = "a".repeat(64), id = "f95175d5-337e-4f25-aacd-fdec6c920f3d";
    const adapter = {
      type: harness, controlCapabilities: { cancelTurn: true, modelSwitch: true },
      getAccountScope: () => scope, init: vi.fn(), dispose: vi.fn(),
      cancelTurn: vi.fn(async () => ({ ok: true })), changeModel: vi.fn(async () => ({ ok: true })),
      respondPermission: vi.fn(async () => ({ ok: true })), getPermissionState: vi.fn(async () => null),
      listActiveSessions: vi.fn(async () => []),
    };
    const mock = adapter as never;
    const serving = family === "claude" ? serveClaudeAhap(mock, input, output)
      : family === "codex" ? serveCodexAhap(mock, input, output, "pinned")
      : family === "chatgpt" ? serveBrowserChatAhap(mock, input, output, scope)
      : serveOpenCodeAhap(mock, input, output, family === "v22" ? "v22" : "v2", pinned);
    const controls = ["stopTurn", "changeModel", "respondPermission", "getPermissionState", "listActiveSessions"];
    const expected = family === "v22" ? [] : family === "chatgpt" ? controls.slice(0, 2)
      : family === "claude" ? controls.slice(1, 4) : controls;
    input.end(["initialize", "init", ...controls, "changeModel"].map((method, index) => JSON.stringify({
      jsonrpc: "2.0", id: index, method, params: index === 0 ? { harness, ahapVersion: "0.1" }
        : { id, model: index === 7 ? "other" : pinned, permissionId: "p", response: "deny", remember: false },
    })).join("\n") + "\n");
    await serving;
    const replies = output.read().toString().trim().split("\n").map((line: string) => JSON.parse(line));
    expect(replies[0].result.capabilities.methods.filter((m: string) => controls.includes(m)).sort()).toEqual([...expected].sort());
    controls.forEach((method, i) => {
      if (expected.includes(method)) expect(replies[i + 2]).toHaveProperty("result");
      else expect(replies[i + 2].error.code).toBe(-32601);
    });
    if (family === "codex" || family === "opencode") {
      expect(replies[7].error.code).toBe(-32602);
      expect(adapter.changeModel).toHaveBeenCalledExactlyOnceWith(id, pinned);
    }
    if (expected.includes("respondPermission")) expect(adapter.respondPermission).toHaveBeenCalledExactlyOnceWith(id, "p", "deny", false);
    else expect(adapter.respondPermission).not.toHaveBeenCalled();
    expect(adapter.cancelTurn).toHaveBeenCalledTimes(expected.includes("stopTurn") ? 1 : 0);
  });
  it("advertises only implemented and enabled methods", () => {
    expect(controlMethods({ cancelTurn: async () => ({ ok: true }), changeModel: async () => ({ ok: true }) }, { cancelTurn: true, modelSwitch: false })).toEqual(["stopTurn"]);
    expect(controlMethods({}, {})).toEqual([]);
  });
  it("validates and maps arguments without losing remember", () => {
    expect(controlRequest("respondPermission", { sessionId: "s", permissionId: "p", response: "deny" }).args).toEqual(["s", "p", "deny", undefined]);
    expect(() => controlRequest("respondPermission", { id: "s", sessionId: "t", permissionId: "p", response: "allow" })).toThrow();
    expect(controlRequest("respondPermission", { id: "s", permissionId: "p", response: "allow", remember: true })).toEqual({ method: "respondPermission", args: ["s", "p", "allow", true] });
    expect(controlRequest("listActiveSessions", {})).toEqual({ method: "listActiveSessions", args: [] });
    expect(() => controlRequest("changeModel", { id: "s", model: "" })).toThrow();
    expect(() => controlRequest("respondPermission", { id: "s", permissionId: "p", response: "allow", remember: "yes" })).toThrow();
  });
  it("delegates once and returns the unchanged result", async () => {
    const cancelTurn = vi.fn(async () => ({ ok: true }));
    expect(await runControl({ cancelTurn }, controlRequest("stopTurn", { id: "s" }))).toEqual({ ok: true });
    expect(cancelTurn).toHaveBeenCalledTimes(1);
    expect(cancelTurn).toHaveBeenCalledWith("s");
  });
  it("preserves nullable reads, session rows and protected models", () => {
    expect(controlResponse("getPermissionState", null)).toBeNull();
    expect(controlResponse("listActiveSessions", [{ id: "s" }])).toEqual([{ id: "s" }]);
    expect(() => controlRequest("changeModel", { id: "s", model: "other" }, ["pinned"])).toThrow();
    expect(controlRequest("changeModel", { id: "s", model: "pinned" }, ["pinned"])).toEqual({ method: "changeModel", args: ["s", "pinned"] });
    expect(controlRequest("getPermissionState", { id: "s" })).toEqual({ method: "getPermissionState", args: ["s"] });
    expect(controlMutation("getPermissionState")).toBe(false);
  });
  it.each(["stopTurn", "respondPermission", "changeModel"] as const)("never replays failed %s", async method => {
    const fail = vi.fn(async () => { throw new Error("unknown"); });
    expect(controlMutation(method)).toBe(true);
    const call = controlRequest(method, { id: "s", model: "m", permissionId: "p", response: "deny" });
    await expect(runControl({ cancelTurn: fail, respondPermission: fail, changeModel: fail }, call)).rejects.toThrow("unknown");
    expect(fail).toHaveBeenCalledTimes(1);
  });
});
