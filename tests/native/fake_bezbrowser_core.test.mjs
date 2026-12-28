// Table-driven unit tests for the pure fake bezbrowser core. No I/O.
import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { conversationRequestBody } from "./browser_fixture_event_stream.mjs";
import {
  admitCreate, auditRecord, claimTab, clearScript, commandGate, focusScript, initialState,
  keyEventParams, liveLease, openTabCount, parseCall, releaseTab, syncTargets, tabIdFor,
  tabListing, targetIdFor, toolError, toolResult, classifyTool, TAB_LIMIT, themeScript,
  conversationIdFromUrl, historyRefetchScript, parseHoldTabs, busyRefusal, savedScriptRead, savedScript,
} from "./fake_bezbrowser_core.mjs";

const TTL = 1000;
const withTabs = (...targets) => syncTargets(initialState(), targets);

describe("syncTargets", () => {
  it("assigns increasing ids and keeps the id of a surviving target", () => {
    const cases = [
      { before: [], targets: ["a", "b"], want: { a: 1, b: 2 } },
      { before: ["a", "b"], targets: ["b"], want: { b: 2 } },
      { before: ["a"], targets: ["a", "c"], want: { a: 1, c: 2 } },
      { before: ["a", "b"], targets: ["x"], want: { x: 3 } },
    ];
    for (const { before, targets, want } of cases) {
      const state = syncTargets(initialState(), before);
      const next = syncTargets(state, targets);
      const got = Object.fromEntries(targets.map(t => [t, tabIdFor(next, t)]).filter(([, id]) => id !== undefined));
      assert.deepEqual(got, want, `before=${before} targets=${targets}`);
    }
  });

  it("does not reuse the id of a removed target", () => {
    const state = syncTargets(withTabs("a", "b"), ["b"]);
    assert.equal(tabIdFor(state, "a"), undefined);
    assert.equal(tabIdFor(syncTargets(state, ["b", "c"]), "c"), 3);
  });
});

describe("admitCreate", () => {
  const cases = [
    { tabs: 0, want: { ok: true } },
    { tabs: TAB_LIMIT - 1, want: { ok: true } },
    { tabs: TAB_LIMIT, want: { ok: false, code: "TAB_LIMIT" } },
  ];
  for (const { tabs, want } of cases) {
    it(`admits with ${tabs} open tabs as ${JSON.stringify(want)}`, () => {
      const targets = Array.from({ length: tabs }, (_, i) => `t${i}`);
      assert.deepEqual(admitCreate(withTabs(...targets)), want);
    });
  }
});

describe("claimTab and releaseTab", () => {
  const base = () => withTabs("a");
  const claim = (state, overrides) => claimTab(state, {
    tabId: 1, owner: "herder-chatgpt", requestedLeaseId: undefined, newLeaseId: "L1",
    now: 100, ttlMs: TTL, ...overrides,
  });

  it("grants a lease on a free tab", () => {
    const got = claim(base());
    assert.equal(got.ok, true);
    assert.deepEqual(got.lease, { leaseId: "L1", owner: "herder-chatgpt", expiresAt: 1100 });
  });

  const refusals = [
    { name: "unknown tab", state: base, overrides: { tabId: 9 }, code: "NO_SUCH_TAB" },
    {
      name: "live lease of another owner",
      state: () => claim(base()).state,
      overrides: { owner: "someone-else", newLeaseId: "L2" },
      code: "TAB_LEASED",
    },
  ];
  for (const { name, state, overrides, code } of refusals) {
    it(`refuses: ${name}`, () => {
      assert.deepEqual(claim(state(), overrides), { ok: false, code });
    });
  }

  it("gives a restarted herder its own tab back under a new lease, the old one is void", () => {
    for (const requestedLeaseId of [undefined, "stale"]) {
      const again = claim(claim(base()).state, { requestedLeaseId, newLeaseId: "L2", now: 500 });
      assert.deepEqual(again.lease, { leaseId: "L2", owner: "herder-chatgpt", expiresAt: 1500 });
      assert.equal(commandGate(again.state, { tabId: 1, leaseId: "L1", now: 500 }).ok, false);
    }
  });

  it("renews a live lease held with its own id and owner", () => {
    const first = claim(base());
    const renewed = claim(first.state, { requestedLeaseId: "L1", now: 500, newLeaseId: "ignored" });
    assert.deepEqual(renewed.lease, { leaseId: "L1", owner: "herder-chatgpt", expiresAt: 1500 });
  });

  it("grants a new lease after the old one expired", () => {
    const first = claim(base());
    const later = claim(first.state, { now: 1100, newLeaseId: "L2", requestedLeaseId: "L1" });
    assert.equal(later.lease.leaseId, "L2");
  });

  const releases = [
    { name: "free tab is a no-op", lease: null, leaseId: "any", now: 100, ok: true, released: false },
    { name: "exact live lease is released", lease: { leaseId: "L1", owner: "o", expiresAt: 999 }, leaseId: "L1", now: 100, ok: true, released: true },
    { name: "wrong live lease is refused", lease: { leaseId: "L1", owner: "o", expiresAt: 999 }, leaseId: "L2", now: 100, ok: false, code: "LEASE_INVALID" },
    { name: "expired lease counts as free", lease: { leaseId: "L1", owner: "o", expiresAt: 50 }, leaseId: "L2", now: 100, ok: true, released: false },
  ];
  for (const row of releases) {
    it(`release: ${row.name}`, () => {
      const state = { nextTabId: 2, tabs: { 1: { targetId: "a", lease: row.lease } } };
      const got = releaseTab(state, { tabId: 1, leaseId: row.leaseId, now: row.now });
      assert.equal(got.ok, row.ok);
      if (row.ok) assert.equal(got.released, row.released);
      else assert.equal(got.code, row.code);
    });
  }
});

describe("commandGate", () => {
  const leased = claimTab(withTabs("a"), {
    tabId: 1, owner: "o", newLeaseId: "L1", now: 0, ttlMs: TTL,
  }).state;
  const cases = [
    { name: "live lease", state: leased, tabId: 1, leaseId: "L1", now: 500, want: { ok: true, targetId: "a" } },
    { name: "no tab", state: leased, tabId: 2, leaseId: "L1", now: 500, want: { ok: false, code: "NO_SUCH_TAB" } },
    { name: "wrong lease", state: leased, tabId: 1, leaseId: "L9", now: 500, want: { ok: false, code: "LEASE_INVALID" } },
    { name: "expired lease", state: leased, tabId: 1, leaseId: "L1", now: 1000, want: { ok: false, code: "LEASE_INVALID" } },
    { name: "free tab", state: withTabs("a"), tabId: 1, leaseId: "L1", now: 0, want: { ok: false, code: "LEASE_INVALID" } },
  ];
  for (const { name, state, tabId, leaseId, now, want } of cases) {
    it(name, () => assert.deepEqual(commandGate(state, { tabId, leaseId, now }), want));
  }
});

describe("tabListing and lease view", () => {
  it("reports only live leases and the page URL of each tab", () => {
    const state = claimTab(withTabs("a", "b"), {
      tabId: 2, owner: "herder-chatgpt", newLeaseId: "L1", now: 0, ttlMs: TTL,
    }).state;
    const listing = tabListing(state, {
      browserId: "fixture", urls: { a: "https://example.test/", b: "https://chatgpt.com/" }, now: 10,
    });
    assert.deepEqual(listing.tabs, [
      { tabId: 1, browserId: "fixture", url: "https://example.test/", leased: false },
      { tabId: 2, browserId: "fixture", url: "https://chatgpt.com/", leased: true, owner: "herder-chatgpt" },
    ]);
    assert.deepEqual(listing.leases, [{ tabId: 2, owner: "herder-chatgpt", leaseId: "L1" }]);
    const expired = tabListing(state, { browserId: "fixture", urls: {}, now: 1000 });
    assert.deepEqual(expired.leases, []);
  });

  it("liveLease is strict about the expiry instant", () => {
    const lease = { leaseId: "x", owner: "o", expiresAt: 10 };
    assert.equal(liveLease(lease, 9), lease);
    assert.equal(liveLease(lease, 10), null);
    assert.equal(liveLease(null, 0), null);
  });
});

describe("tool envelopes and call parsing", () => {
  it("success carries the same payload as text and structuredContent", () => {
    const got = toolResult({ tab: { tabId: 3 } });
    assert.equal(got.isError, false);
    assert.deepEqual(got.structuredContent, { tab: { tabId: 3 } });
    assert.deepEqual(JSON.parse(got.content[0].text), { tab: { tabId: 3 } });
  });

  it("errors are marked isError with a code in structuredContent", () => {
    const got = toolError("TAB_LIMIT", "too many tabs");
    assert.equal(got.isError, true);
    assert.deepEqual(got.structuredContent, { error: { code: "TAB_LIMIT", message: "too many tabs" } });
  });

  const calls = [
    { params: { name: "browser_status", arguments: {} }, want: { ok: true, name: "browser_status", args: {} } },
    { params: { name: "browser_tabs" }, want: { ok: true, name: "browser_tabs", args: {} } },
    { params: { name: 7, arguments: {} }, want: { ok: false, code: "INVALID_PARAMS" } },
    { params: { name: "x", arguments: [] }, want: { ok: false, code: "INVALID_PARAMS" } },
    { params: undefined, want: { ok: false, code: "INVALID_PARAMS" } },
  ];
  for (const { params, want } of calls) {
    it(`parses ${JSON.stringify(params)}`, () => assert.deepEqual(parseCall(params), want));
  }

  const kinds = [
    ["browser_tabs", "tabs"], ["browser_tab_claim", "claim"], ["browser_tab_release", "release"],
    ["browser_cdp", "cdp"], ["browser_evaluate", "evaluate"], ["browser_type", "type"],
    ["browser_key", "key"], ["browser_files_upload", "upload"], ["browser_script_save", "script"],
    ["browser_script_get", "script"], ["browser_script_list", "script"],
    ["browser_tab_label_set", null], ["browser_unknown", null],
  ];
  for (const [name, kind] of kinds) {
    it(`classifies ${name} as ${kind}`, () => assert.equal(classifyTool(name), kind));
  }
});

describe("key and script builders", () => {
  it("Enter is a keyDown with carriage return followed by keyUp", () => {
    const [down, up] = keyEventParams("Enter", "Enter", 8);
    assert.deepEqual(down, {
      type: "keyDown", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, modifiers: 8, text: "\r",
    });
    assert.deepEqual(up, { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, modifiers: 8 });
  });

  it("a printable character carries its text; a named key without text does not", () => {
    const [down] = keyEventParams("a", undefined, 0);
    assert.equal(down.text, "a");
    assert.equal(down.windowsVirtualKeyCode, 65);
    const [arrow] = keyEventParams("ArrowLeft", undefined, 0);
    assert.equal("text" in arrow, false);
    assert.equal(arrow.code, "ArrowLeft");
  });

  it("scripts quote the selector and do not interpolate raw text", () => {
    const selector = 'a[aria-label="x\\"y"]';
    assert.ok(focusScript(selector).includes(JSON.stringify(selector)));
    assert.ok(clearScript(selector).includes(JSON.stringify(selector)));
    assert.ok(focusScript(selector).includes("document.querySelector("));
  });
});

describe("themeScript", () => {
  it("writes both ids JSON-quoted, so quotes in ids cannot break the script", () => {
    const script = themeScript('local-"x"', "fixture-user");
    assert.ok(script.includes(JSON.stringify('local-"x"')));
    assert.ok(script.includes(JSON.stringify("fixture-user")));
  });
  it("does not overwrite the actual fixture page's account identity", async () => {
    const { runInNewContext } = await import("node:vm");
    const dataset = {themeAccountId:"other-account",themeUserId:"other-user"};
    runInNewContext(themeScript("a","b"),{document:{documentElement:{dataset}}});
    assert.deepEqual(dataset,{themeAccountId:"other-account",themeUserId:"other-user"});
  });
  it("defers to DOMContentLoaded when the document root is not there yet", () => {
    assert.ok(themeScript("a", "b").includes('"DOMContentLoaded"'));
  });
});

describe("audit records", () => {
  it("keeps identifiers and outcome, never payload text", () => {
    const record = auditRecord("browser_type", { tabId: 4, leaseId: "L", text: "secret" }, { ok: false, code: "LEASE_INVALID" });
    assert.deepEqual(record, {
      tool: "browser_type", tabId: 4, leaseId: "L", owner: null, action: null, method: null,
      head: null, value: null, ok: false, code: "LEASE_INVALID",
    });
    assert.equal(JSON.stringify(record).includes("secret"), false);
  });

  it("counts open tabs for the limit", () => {
    assert.equal(openTabCount(withTabs("a", "b")), 2);
    assert.equal(targetIdFor(withTabs("a"), 1), "a");
  });
});

describe("conversationIdFromUrl", () => {
  it("accepts only an exact chat route", () => {
    const cases = [
      ["https://chatgpt.com/c/abc-123", "abc-123"],
      ["https://chatgpt.com/", null],
      ["https://chatgpt.com/c/abc?x=1", null],
      ["https://example.com/c/abc", null],
      [undefined, null],
    ];
    for (const [url, want] of cases) assert.equal(conversationIdFromUrl(url), want, String(url));
  });
});

describe("historyRefetchScript", () => {
  it("fetches the conversation path and never rejects", () => {
    const script = historyRefetchScript("abc-123");
    assert.match(script, /"\/backend-api\/conversation\/abc-123"/);
    assert.match(script, /then\(\(\) => true, \(\) => false\)/);
  });
});

describe("parseHoldTabs", () => {
  const hold = { url: "https://chatgpt.com/c/abc-123", owner: "herder-chatgpt", ttlMs: 1000 };
  const cases = [
    { text: "[]", want: { ok: true, tabs: [] } },
    { text: JSON.stringify([hold]), want: { ok: true, tabs: [hold] } },
    { text: JSON.stringify([{ ...hold, url: "https://chatgpt.com/" }]), want: { ok: true, tabs: [{ ...hold, url: "https://chatgpt.com/" }] } },
    { text: "{not json", want: { ok: false, code: "HOLD_TABS_JSON" } },
    { text: JSON.stringify({ ...hold }), want: { ok: false, code: "HOLD_TABS_SHAPE" } },
    { text: JSON.stringify([{ ...hold, url: "https://example.org/" }]), want: { ok: false, code: "HOLD_TABS_SHAPE" } },
    { text: JSON.stringify([{ ...hold, url: "https://chatgpt.com/c/abc?x=1" }]), want: { ok: false, code: "HOLD_TABS_SHAPE" } },
    { text: JSON.stringify([{ ...hold, owner: "" }]), want: { ok: false, code: "HOLD_TABS_SHAPE" } },
    { text: JSON.stringify([{ ...hold, ttlMs: 0 }]), want: { ok: false, code: "HOLD_TABS_SHAPE" } },
    { text: JSON.stringify([{ ...hold, ttlMs: 1.5 }]), want: { ok: false, code: "HOLD_TABS_SHAPE" } },
    { text: JSON.stringify([{ ...hold, ttlMs: 60 * 60 * 1000 + 1 }]), want: { ok: false, code: "HOLD_TABS_SHAPE" } },
    { text: JSON.stringify([null]), want: { ok: false, code: "HOLD_TABS_SHAPE" } },
    { text: JSON.stringify(Array(TAB_LIMIT + 1).fill(hold)), want: { ok: false, code: "HOLD_TABS_SHAPE" } },
  ];
  for (const { text, want } of cases) {
    it(`parses ${text.slice(0, 60)} as ${JSON.stringify(want)}`, () => {
      assert.deepEqual(parseHoldTabs(text), want);
    });
  }
});

describe("hidden tab listing (no mounted page)", () => {
  it("drops every tab from the list but keeps live leases visible", () => {
    const state = claimTab(withTabs("a", "b"), {
      tabId: 2, owner: "herder-chatgpt", newLeaseId: "L1", now: 0, ttlMs: TTL,
    }).state;
    const hidden = tabListing(state, { browserId: "fixture", urls: { b: "https://chatgpt.com/c/x" }, now: 10, hidden: true });
    assert.deepEqual(hidden.tabs, []);
    assert.deepEqual(hidden.leases, [{ tabId: 2, owner: "herder-chatgpt", leaseId: "L1" }]);
    const shown = tabListing(state, { browserId: "fixture", urls: { b: "https://chatgpt.com/c/x" }, now: 10 });
    assert.equal(shown.tabs.length, 2);
  });
});

describe("busyRefusal (scope held by another tenant)", () => {
  it("refuses every claim only while the scope is busy", () => {
    assert.deepEqual(busyRefusal(true), { ok: false, code: "TAB_LEASED" });
    assert.deepEqual(busyRefusal(false), { ok: true });
  });
});

describe("synthetic file input", () => {
  it("reports a successful file selection even when the page synchronously clears the shared FileList", async () => {
    const { uploadScript } = await import("./fake_bezbrowser_core.mjs");
    const { runInNewContext } = await import("node:vm");
    let observed = [], events = 0;
    const input = {type:"file",files:[],dispatchEvent(){events++; observed=[...this.files].map(f=>f.name); this.files.splice(0);}};
    const context = {document:{querySelector:()=>input},File,Uint8Array,atob,Event,
      DataTransfer:class{constructor(){this.files=[];this.items={add:file=>this.files.push(file)}}}};
    const result = runInNewContext(uploadScript("#picker",[{name:"fixture.txt",mimeType:"text/plain",data:"aGVsbG8="}]),context);
    assert.equal(result,1,"fixture acknowledgement counts assigned files, not the cleared input");
    assert.deepEqual(observed,["fixture.txt"]); assert.equal(events,1);
  });
  it("passes the literal filename, MIME type and original bytes to the selected input once", async () => {
    const { uploadScript } = await import("./fake_bezbrowser_core.mjs");
    const { runInNewContext } = await import("node:vm");
    const selected = { type: "file", files: [], events: [], dispatchEvent(event) { this.events.push(event.type); } };
    const other = { type: "file", files: [] };
    const context = {
      document: { querySelector: selector => selector === "#selected" ? selected : other },
      File, Uint8Array, atob, Event,
      DataTransfer: class { constructor() { this.files = []; this.items = { add: file => this.files.push(file) }; } },
    };
    const files = [{name: 'fixture-"binary".bin', mimeType:"application/octet-stream", data:"AAH/gA=="}];
    assert.equal(runInNewContext(uploadScript("#selected", files), context), 1);
    assert.equal(selected.files.length, 1);
    assert.equal(selected.files[0].name, files[0].name);
    assert.equal(selected.files[0].type, files[0].mimeType);
    assert.deepEqual([...new Uint8Array(await selected.files[0].arrayBuffer())], [0, 1, 255, 128]);
    assert.deepEqual(selected.events, ["change"]);
    assert.deepEqual(other.files, []);
    const absent = { ...context, document: { querySelector: () => null } };
    assert.throws(() => runInNewContext(uploadScript("#missing", files), absent), /FIXTURE_FILE_INPUT_NOT_FOUND/);
    const invalid = [{ ...files[0], data: "!" }];
    assert.throws(() => runInNewContext(uploadScript("#selected", invalid), context));
    assert.deepEqual(selected.events, ["change"], "failure must not replace or dispatch again");
    assert.equal(selected.files.length, 1);
  });
});

describe("one lost click acknowledgement", () => {
  it("selects only an executed successful synthetic click", async () => {
    const { loseClickAck } = await import("./fake_bezbrowser_core.mjs");
    const click={method:"Runtime.evaluate",params:{expression:"/* herder.chatgpt.click */\nfixture"}};
    const success={result:{value:{origin:"https://chatgpt.com",value:true}}};
    for(const [armed,args,result,want] of [
      [true,click,success,true], [false,click,success,false],
      [true,click,{result:{value:{value:false}}},false],
      [true,{...click,params:{expression:"/* herder.chatgpt.receipt */"}},success,false],
      [true,{...click,method:"Page.navigate"},success,false],
    ]) assert.equal(loseClickAck(armed,args,result),want);
  });
});

describe("recovery observation audit", () => {
  it("records only the typed activity or failure, without native message text", async () => {
    const { recoveryObservation }=await import("./fake_bezbrowser_core.mjs");
    const args=op=>({method:"Runtime.evaluate",params:{expression:`/* herder.chatgpt.${op} */\nfixture`}});
    const wrap=value=>({structuredContent:{result:{value}}});
    assert.deepEqual(recoveryObservation(args("activity"),wrap({value:{id:"fixture-a",activity:"unknown",text:"not logged"}})),{op:"activity",activity:"unknown"});
    assert.deepEqual(recoveryObservation(args("recovery"),wrap({value:{status:"failed",turnId:"t",inputItemId:"u",text:"not logged"}})),{op:"recovery",status:"failed"});
    assert.deepEqual(recoveryObservation(args("recovery"),wrap({value:null})),{op:"recovery",status:"none"});
    assert.deepEqual(recoveryObservation(args("activity"),wrap({error:"cache_miss",text:"not logged"})),{op:"activity",error:"cache_miss"});
    assert.equal(recoveryObservation(args("read"),wrap({value:{text:"not logged"}})),undefined);
  });
});

// page-scripts.mjs PageScriptStore.get/list and mcp-wire.mjs toolResult (bezbrowser).
describe("saved script read projection", () => {
  const a = { id: "id-a", name: "a", code: "é", matches: ["https://example.test/*"], excludeMatches: [], runAt: "document_start", allFrames: false, profiles: ["*"], enabled: true, world: "MAIN", scope: { browserId: "fixture", tabId: 3 }, revision: 2, updatedAt: 5 };
  const z = { ...a, id: "id-z", name: "z", code: "x", revision: 1 };
  const rows = [z, a];
  const read = (name, args) => savedScriptRead(rows, name, args);
  it("returns an exact saved script including code and scope", () => {
    assert.deepEqual(read("browser_script_get", { name: "a" }), toolResult(a));
  });
  it("returns sorted metadata, UTF-8 bytes and no code, with the real structured envelope", () => {
    const expected = [a, z].map(({ code, ...row }) => ({ ...row, bytes: Buffer.byteLength(code), deliveredTo: [] }));
    assert.deepEqual(read("browser_script_list", {}), { ...toolResult(expected), structuredContent: { value: expected } });
  });
  it("stores tab scope even when the save carries a lease to authorize it", () => {
    const args = { ...a, scope: { tabId: 3, leaseId: "fixture-lease" } };
    assert.deepEqual(savedScript(args, "fixture", { id: a.id, revision: 2, now: 5 }), a);
  });
  it("refuses an unknown script with the real error code", () => {
    assert.equal(read("browser_script_get", { name: "missing" }).structuredContent.error.code, "SCRIPT_NOT_FOUND");
  });
});

it("a deliberately lost receipt does not leak the accepted prompt through the stream request", () => {
  const result = {id:"fixture-chat", rows:[{id:"fixture-input",text:"synthetic prompt"}]};
  const ordinary=conversationRequestBody("fixture-chat",result);
  assert.deepEqual(ordinary.messages,[{id:"fixture-input",author:{role:"user"},content:{content_type:"text",parts:["synthetic prompt"]}}]);
  const hidden=conversationRequestBody("fixture-chat",{...result,withholdVisibleReceipt:true});
  assert.equal(hidden.conversation_id,"fixture-chat");
  assert.equal(hidden.fixture_chat,"fixture-chat");
  assert.deepEqual(hidden.messages,[],"the lost-receipt mode must not supply a valid prompt id to the observer");
});
