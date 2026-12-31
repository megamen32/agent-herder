import { afterEach, expect, test, vi } from "vitest";
import main, { after, attachments, call, controls, dense, failed, fresh, listenUntil, opening, requested, said, sameView, seated, utf8 } from "../crates/herder/workflows/bezbrowser-chat.js";

afterEach(() => vi.unstubAllGlobals());

test.each([
  ['<escape>{"actions":[{"do":"click","n":1}],"reply":""}</escape>', { reply: "", actions: [{ do: "click", n: 1 }] }],
  ['Here: {"actions":[],"reply":"Готово"}', { reply: "Готово", actions: [] }],
  ["Просто текст", { reply: "Просто текст", actions: [] }],
  ['{"actions":"x","reply":""}', { reply: '{"actions":"x","reply":""}', actions: [] }],
])("the answer %s is understood", (answer, expected) => expect(said(answer)).toEqual(expected));

test("only visible enabled elements are listed, and a password is never told", () => {
  const seen = controls([
    { ref: "a", visible: true, interactive: true, role: "textbox", name: "Name", editable: true, value: "Ann" },
    { ref: "b", visible: false, interactive: true, role: "link", name: "Hidden" },
    { ref: "c", visible: true, interactive: true, role: "textbox", name: "Password", editable: true, type: "password", value: "x1" },
  ]);
  expect(seen).toEqual([{ ref: "a", line: '1 textbox "Name" = "Ann"' }, { ref: "c", line: '2 textbox "Password"' }]);
});

test("only known actions on known elements reach the browser", () => {
  const seen = [{ ref: "r1", line: "1 button" }];
  expect(call({ do: "click", n: 1 }, seen)).toEqual({ tool: "browser_locator", args: { locator: { ref: "r1" }, action: "click" } });
  for (const action of [{ do: "click", n: 2 }, { do: "open", text: "javascript:alert(1)" }, { do: "press", text: "F5" }, { do: "evaluate", text: "1" }])
    expect(call(action, seen)).toHaveProperty("no");
});

test("page text loses the indents and empty lines of its markup", () => expect(dense("\n\t a \t b\n\n\t\n  c ")).toBe("a b\nc"));

test("base64 parts become text, and a letter cut at the end is dropped", () => {
  const text = `Привет ёж 🦔 ${"я".repeat(20000)}`, bytes = Buffer.from(text);
  let parts = "";
  for (let at = 0; at < bytes.length; at += 16384) parts += bytes.subarray(at, at + 16384).toString("base64");
  expect(utf8(parts)).toBe(text);
  expect(utf8(Buffer.from("ab🦔").subarray(0, 5).toString("base64"))).toBe("ab");
});

test("of a message with too big attachments the text stays", () => {
  expect(requested('{"text":"a\\"b","context":{"images":["data', true).text).toBe('a"b');
  expect(requested('{"text":"a","context":null}', false)).toEqual({ text: "a", context: null });
});

test("attachments are told as text and pictures only as not seen", () => {
  expect(attachments(null)).toBe("");
  expect(attachments({ selection: "x", images: ["data:"] })).toMatch(/"selection": "x"[^]*cannot see/);
});

test("an answer counts when it is finished, newest and not told before", () => {
  const read = (id: string, role: string, ended: string[]) => ({ page: { ended_message_ids: ended, messages: [{ id, role, text: "x" }] } });
  expect(fresh(read("a2", "assistant", ["a2"]), "a1")).toEqual({ id: "a2", text: "x" });
  expect(fresh(read("a1", "assistant", ["a1"]), "a1")).toBeUndefined();
  expect(fresh(read("a2", "assistant", []), "a1")).toBeUndefined();
  expect(fresh(read("u2", "user", []), "a1")).toBeUndefined();
  expect(fresh({}, undefined)).toBeUndefined();
});

test("a new chat hears the rules once, and the last turn is told to answer", () => {
  expect(opening(true, "hi", "", null)).toContain("JSON object");
  expect(opening(false, "hi", "", null)).not.toContain("JSON object");
  expect(after(["1 button: done"], null, 1)).toContain("no actions, only reply");
});

test("a run listens until its ten minutes end", () => {
  expect(listenUntil(0)).toBe(610000);
  expect(listenUntil(600000)).toBe(1210000);
});

// The clock moves only when the workflow sleeps or waits.
function world(answers: string[], loading = 0) {
  let at = 1000, sent = 0, failures = 1;
  const row = { messageId: "m1", conversationId: "c1", tabId: 7, createdAt: 900, status: "pending", browserId: "b1" };
  const calls: any[] = [], kept = new Map<string, any>();
  const tools: Record<string, (args: any) => any> = {
    browser_chat: args => {
      if (args.action === "wait") { if (!calls.some(c => c.args.action === "claim")) return { requests: [row] }; at += args.waitMs; return { requests: [] }; }
      if (args.action === "get") return { data: Buffer.from(JSON.stringify({ text: "Найди Байкал", context: null })).toString("base64"), nextOffset: null };
      return args.action === "poll" ? { requests: [{ ...row, status: "claimed" }] } : {};
    },
    browser_dom_snapshot: () => { if (calls.some(c => c.name === "browser_locator") && loading-- > 0) throw "no document"; return { url: "https://example.com", title: "Page", nodes: [{ ref: "r1", visible: true, interactive: true, role: "link", name: "Байкал" }] }; },
    browser_content: () => ({ text: "text of the page" }),
    browser_locator: () => ({}),
    // The first call outlasts its 30 seconds; the same key then gives the outcome.
    session_create: () => { if (failures-- > 0) throw Error("gptadmin_tool_failed"); sent = 1; return { create: { session_ref: "s1" }, prompt: { native_receipt_id: '{"native_id":"u1"}' } }; },
    deliver_message: () => { sent++; return { native_receipt_id: `{"native_id":"u${sent}"}` }; },
  };
  vi.stubGlobal("now", async () => at);
  vi.stubGlobal("sleep", async (ms: number) => { at += ms; });
  vi.stubGlobal("log", async () => {});
  vi.stubGlobal("state", { get: async (key: string) => kept.get(key) ?? null, set: async (key: string, value: any, options?: any) => {
    if (options?.expectedRevision === 0 && kept.has(key)) throw Error("conflict"); kept.set(key, value); } });
  vi.stubGlobal("mcp", async (target: string, name: string, args: any, options?: any) => { calls.push({ target, name, args, onCut: options?.onCut }); return tools[name](args); });
  tools.session_messages = () => ({ page: { ended_message_ids: [`a${sent}`], messages: [{ id: `a${sent}`, role: "assistant", text: answers[sent - 1] }] } });
  return { calls, kept };
}

test("a message is claimed, worked on in its tab and answered once, although opening the chat was slow", async () => {
  const { calls, kept } = world(['{"actions":[{"do":"click","n":1}],"reply":""}', '{"actions":[],"reply":"1642 метра"}']);
  expect(await main({ browsers: ["b"], accounts: ["fixture-account"], listenMs: 60000 })).toEqual(["1642 метра"]);
  const creates = calls.filter(c => c.name === "session_create");
  expect(creates).toHaveLength(2);
  expect(creates[0].args.request_key).toBe(creates[1].args.request_key);
  expect(calls.find(c => c.name === "browser_locator").args).toEqual({ browserId: "b1", tabId: 7, locator: { ref: "r1" }, action: "click" });
  expect(calls.filter(c => c.args.action === "reply").map(c => c.args.text)).toEqual(["1642 метра"]);
  expect(kept.get("chat:c1").session).toBe("s1");
});

test("a cron tick uses the permitted accounts from saved workflow state", async () => {
  const { calls, kept } = world(['{"actions":[],"reply":"готово"}']);
  kept.set("accounts", ["saved-account"]);
  const tick = { source: "cron", event: "schedule", payload: { scheduled_at_ms: 0 }, browsers: ["b"] };
  expect(await main(tick)).toEqual(["готово"]);
  expect(new Set(calls.filter(c => c.name === "session_create").map(c => c.args.instance_ref))).toEqual(new Set(["saved-account"]));
});

test("a page that is still loading after a click is read again", async () => {
  const { calls } = world(['{"actions":[{"do":"click","n":1}],"reply":""}', '{"actions":[],"reply":"ок"}'], 2);
  expect(await main({ browsers: ["b"], accounts: ["fixture-account"], listenMs: 60000 })).toEqual(["ок"]);
  expect(calls.find(c => c.name === "deliver_message").args.message).toContain("text of the page");
});

test.each([
  [["type", "type", "click"], 3, 0],
  [["type", "press", "click"], 2, 1],
  [["click", "click", "type"], 1, 2],
  [["scroll", "read"], 2, 0],
  [[], 0, 0],
])("%j: only what fits the page seen is done", (dos, now, later) => {
  const got = sameView((dos as string[]).map(d => ({ do: d })));
  expect([got.now.length, got.later]).toEqual([now, later]);
});

test("a second click waits for a new look at the page", async () => {
  const { calls } = world(['{"actions":[{"do":"click","n":1},{"do":"click","n":1}],"reply":""}', '{"actions":[],"reply":"ок"}']);
  await main({ browsers: ["b"], accounts: ["fixture-account"], listenMs: 60000 });
  expect(calls.filter(c => c.name === "browser_locator")).toHaveLength(1);
  expect(calls.find(c => c.name === "deliver_message").args.message).toContain("1 more not done");
});

test("a conversation begun on an account no longer used goes on in a new chat on pro100", async () => {
  const { calls, kept } = world(['{"actions":[],"reply":"ок"}']);
  kept.set("chat:c1", { session: "old", account: "chatgpt-maha-srv", had: "x" });
  expect(await main({ browsers: ["b"], accounts: ["fixture-account"], listenMs: 60000 })).toEqual(["ок"]);
  expect(calls.filter(c => c.name === "deliver_message")).toEqual([]);
  expect(new Set(calls.filter(c => c.name === "session_create").map(c => c.args.instance_ref))).toEqual(new Set(["fixture-account"]));
});

test("a step on the page cut by a restart is not repeated: the model looks and goes on, and reads may be asked again", async () => {
  const { calls } = world(['{"actions":[{"do":"click","n":1}],"reply":""}', '{"actions":[],"reply":"уже открыто"}']);
  const plain = (globalThis as any).mcp;
  vi.stubGlobal("mcp", async (target: string, name: string, args: any, options?: any) => {
    const got = await plain(target, name, args, options);
    if (name === "browser_locator") throw "workflow_call_cut: herder stopped";
    return got;
  });
  expect(await main({ browsers: ["b"], accounts: ["fixture-account"], listenMs: 60000 })).toEqual(["уже открыто"]);
  expect(calls.filter(c => c.name === "browser_locator").map(c => c.onCut)).toEqual(["throw"]);
  expect(calls.find(c => c.name === "deliver_message").args.message).toContain("it may have happened or not");
  const reads = calls.filter(c => ["browser_chat", "browser_dom_snapshot", "browser_content"].includes(c.name));
  expect(new Set(reads.map(c => c.onCut))).toEqual(new Set(["repeat"]));
});

test("a step that failed keeps its reason", () => expect(failed("no element")).toBe("did not work, no element"));

test("a kept chat counts only on an account in use", () => {
  const kept = { session: "s", account: "a" };
  expect([seated(kept, ["a"]), seated(kept, ["b"]), seated(null, ["a"])]).toEqual([kept, null, null]);
});
