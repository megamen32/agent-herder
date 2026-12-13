import { readFileSync } from "node:fs";
import { PassThrough } from "node:stream";
import ts from "typescript";
import { serveClaudeAhap } from "../src/ahap-claude-runner.js";
import { serveOpenCodeAhap } from "../src/ahap-opencode-runner.js";
import { serveCodexAhap } from "../src/ahap-codex-runner.js";
import { serveZcodeAhap } from "../src/ahap-zcode-runner.js";
import { serveBrowserChatAhap } from "../src/ahap-browser-runner.js";
import { OpenCodeAdapter } from "../src/adapters/opencode.js";
import { ClaudeSDKAdapter } from "../src/adapters/claude-sdk.js";
import { CodexAppServerAdapter } from "../src/adapters/codex-app-server.js";
import { ZcodeAdapter } from "../src/adapters/zcode.js";
import { BrowserChatAdapter } from "../src/adapters/browser-chat.js";
import { expect, it, vi } from "vitest";
import { activeOptions, extraMethods, extraRequest, extraResponse, extraSurface, eventBatch, extraMutation, sessionReadArgs } from "../src/ahap-surface.js";

it.each([
  ["opencode", OpenCodeAdapter.prototype, []],
  ["codex", CodexAppServerAdapter.prototype, ["terminate"]],
  ["claude", ClaudeSDKAdapter.prototype, ["setPermissions"]],
  ["zcode", ZcodeAdapter.prototype, ["forkSession"]],
  ["chatgpt", BrowserChatAdapter.prototype, ["setPermissions", "respondPermission"]],
] as const)("%s exposes every usable native method and dispatches only the negotiated set", async (harness, prototype, stubs) => {
  const input = new PassThrough(), output = new PassThrough();
  const scope = "a".repeat(64), id = "f95175d5-337e-4f25-aacd-fdec6c920f3d";
  const source = ts.createSourceFile("common.ts", readFileSync("src/types/common.ts", "utf8"), ts.ScriptTarget.Latest, true);
  const iface = source.statements.find(node => ts.isInterfaceDeclaration(node) && node.name.text === "HarnessAdapter") as ts.InterfaceDeclaration;
  const names = iface.members.filter(ts.isMethodSignature).map(m => m.name.getText()).filter(name => name in prototype);
  const fns = Object.fromEntries(names.map(name => [name, vi.fn(async () => ({ ok: true }))]));
  const mock = { ...fns, type: harness, dispose: vi.fn(), getAccountScope: () => scope,
    controlCapabilities: { cancelTurn: true, modelSwitch: true, events: true, fork: harness !== "zcode", terminate: harness !== "codex" } } as never;
  const serving = harness === "claude" ? serveClaudeAhap(mock, input, output)
    : harness === "codex" ? serveCodexAhap(mock, input, output)
    : harness === "zcode" ? serveZcodeAhap(mock, input, output)
    : harness === "chatgpt" ? serveBrowserChatAhap(mock, input, output, scope)
    : serveOpenCodeAhap(mock, input, output, "v2");
  const calls = [
    ["initialize", { harness, ahapVersion: "0.1" }], ["init", {}], ["findNamedSessions", { name: "n", cwd: "/dev" }],
    ["renameSession", { id, options: { title: "t" } }], ["setPermissions", { id, options: { mode: "plan" } }],
    ["sendActiveMessage", { id, options: { inputId: "input", message: "hello" } }], ["dispose", {}],
  ];
  input.end(calls.map(([method, params], i) => JSON.stringify({ jsonrpc: "2.0", id: i, method, params })).join("\n") + "\n");
  await serving;
  const replies = output.read().toString().trim().split("\n").map((s: string) => JSON.parse(s));
  const methods = replies[0].result.capabilities.methods as string[];
  expect(new Set(methods).size).toBe(methods.length);
  for (const name of names) expect(methods.includes(name), name).toBe(!(stubs as readonly string[]).includes(name));
  for (const [i, [method]] of calls.entries()) {
    if (i < 2) continue;
    if (methods.includes(String(method))) {
      expect(replies[i], String(method)).toHaveProperty("result");
      expect(fns[String(method)]).toHaveBeenCalledTimes(1);
    } else expect(replies[i].error.code).toBe(-32601);
  }
});

it("documents every HarnessAdapter method and event kind", () => {
  const doc = readFileSync("docs/external-adapter-protocol.md", "utf8");
  const source = ts.createSourceFile("common.ts", readFileSync("src/types/common.ts", "utf8"), ts.ScriptTarget.Latest, true);
  const adapter = source.statements.find(node => ts.isInterfaceDeclaration(node) && node.name.text === "HarnessAdapter") as ts.InterfaceDeclaration;
  const kinds = source.statements.find(node => ts.isTypeAliasDeclaration(node) && node.name.text === "HarnessEventKind") as ts.TypeAliasDeclaration;
  for (const member of adapter.members.filter(ts.isMethodSignature)) {
    const line = doc.split("\n").find(row => row.startsWith(`| \`${member.name.getText()}\` |`));
    expect(line, member.name.getText()).toContain(member.questionToken ? "| O |" : "| R |");
    expect(extraMutation(member.name.getText()), member.name.getText()).toBe(line?.endsWith("| once |"));
  }
  for (const kind of (kinds.type as ts.UnionTypeNode).types) expect(doc).toContain(`| \`${JSON.parse(kind.getText())}\` |`);
});

it("filters provider stubs, disabled capabilities and arbitrary properties", () => {
  const adapter = { setPermissions: vi.fn(), subscribeEvents: vi.fn(), forkSession: vi.fn(), terminate: vi.fn(), listModels: vi.fn(),
    controlCapabilities: { fork: false, events: false, terminate: false }, dispose: vi.fn() };
  expect(extraMethods(adapter, "browser")).toEqual([]);
  expect(extraMethods(adapter, "claude")).toEqual(["listModels"]);
  expect(extraMethods(adapter, "codex").sort()).toEqual(["listModels", "setPermissions"]);
});

it("maps parameters, optional values, read and void results", () => {
  expect(sessionReadArgs({ id: "s" })).toEqual(["s"]);
  expect(sessionReadArgs({ id: "s", options: { includeMetrics: false } })).toEqual(["s", { includeMetrics: false }]);
  expect(() => sessionReadArgs({ id: "s", options: { includeMetrics: "false" } })).toThrow();
  expect(activeOptions({ message: "hey" }, "pinned")).toEqual({ message: "hey", model: "pinned" });
  expect(activeOptions({}, "pinned", ["pinned", "second"], "second")).toEqual({ model: "second" });
  expect(() => activeOptions({}, "pinned", ["pinned"], "other")).toThrow();
  expect(() => activeOptions({ model: "other" }, "pinned")).toThrow();
  expect(() => extraRequest("sendActiveMessage", { id: "s", options: { message: "hey", inputId: "x", origin: "automation" } }, "v2")).toThrow();
  const options = { inputId: "x", message: "hey", reasoningEffort: "high", latencySensitive: false };
  expect(extraRequest("sendActiveMessage", { id: "s", options })).toEqual(["s", options]);
  expect(() => extraRequest("getTranscript", { id: "invalid" }, "claude")).toThrow();
  expect(() => extraRequest("constructor", {})).toThrow();
  expect(extraRequest("findNamedSessions", { name: "n", cwd: "/dev" })).toEqual(["n", "/dev"]);
  expect(extraRequest("renameSession", { id: "s", options: { title: "t" } })).toEqual(["s", { title: "t" }]);
  expect(extraRequest("setSessionPinned", { id: "s", pinned: false })).toEqual(["s", false]);
  expect(extraRequest("setPermissions", { id: "s", options: { mode: "plan" } })).toEqual(["s", { mode: "plan" }]);
  expect(extraRequest("getMessageAdmission", { id: "s", inputId: "i" })).toEqual(["s", "i", undefined]);
  expect(extraResponse("listChildren", [{ id: "s" }])).toEqual([{ id: "s" }]);
  expect(extraResponse("invalidateHistory", undefined)).toBeNull();
  expect(extraResponse("isReady", false)).toBe(false);
  for (const method of ["setPermissions", "renameSession", "setServiceTier", "getCodexHistoryPage", "setSessionPinned", "compactSession", "sendActiveMessage"]) {
    expect(() => extraRequest(method, { id: "s", options: {} })).toThrow();
  }
});

it("uses pull-only delivery when the MCP supervisor requests it", async () => {
  const output = new PassThrough();
  vi.stubEnv("AHAP_EVENT_DELIVERY", "poll");
  try {
    const surface = extraSurface({ subscribeEvents(handler) {
      handler({ kind: "turn.started", harness: "codex" });
      handler({ kind: "turn.completed", harness: "codex", data: { text: "large".repeat(12000) } });
      return () => {};
    } }, "codex", output);
    await surface.call("subscribeEvents", {});
    expect(output.read()).toBeNull();
    expect(await surface.call("pollEvents", {})).toEqual({ events: [{ kind: "turn.started", harness: "codex" }], dropped: 1 });
    surface.close();
  } finally { vi.unstubAllEnvs(); }
});

it("rejects unadvertised calls, binds this and never replays a failed mutation", async () => {
  const adapter = { renameSession: vi.fn(async function (this: unknown) {
    expect(this).toBe(adapter);
    throw new Error("unknown");
  }) };
  const surface = extraSurface(adapter, "codex", new PassThrough());
  await expect(surface.call("dispose", {})).rejects.toMatchObject({ code: -32601 });
  await expect(surface.call("renameSession", { id: "s", options: { title: "new" } })).rejects.toThrow("unknown");
  expect(adapter.renameSession).toHaveBeenCalledExactlyOnceWith("s", { title: "new" });
});

it("subscribes once, forwards notifications, drains bounded events and cleans up", async () => {
  const event = { kind: "turn.completed", harness: "codex", sessionId: "s" } as const;
  const off = vi.fn(), subscribeEvents = vi.fn(handler => { handler(event); return off; });
  const output = new PassThrough();
  const surface = extraSurface({ subscribeEvents }, "codex", output);
  expect(surface.methods).toEqual(["subscribeEvents", "pollEvents"]);
  await surface.call("subscribeEvents", {});
  await surface.call("subscribeEvents", {});
  expect(subscribeEvents).toHaveBeenCalledTimes(1);
  expect(JSON.parse(output.read().toString())).toEqual({ jsonrpc: "2.0", method: "event", params: event });
  expect(await surface.call("pollEvents", {})).toEqual({ events: [event], dropped: 0 });
  expect(await surface.call("pollEvents", {})).toEqual({ events: [], dropped: 0 });
  expect(eventBatch({ events: Array(64).fill(event), dropped: 0 }, event).dropped).toBe(1);
  surface.close(); surface.close();
  expect(off).toHaveBeenCalledTimes(1);
});
