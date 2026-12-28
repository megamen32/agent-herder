#!/usr/bin/env node
// Fake bezbrowser: a stdio MCP server that drives an already running Chrome
// over CDP. Usage (herder appends --client-id itself):
//   node fake_bezbrowser.mjs --cdp ws://127.0.0.1:PORT/devtools/browser/ID \
//     --context BROWSER_CONTEXT_ID --browser-id fixture-browser \
//     --account-id ACCOUNT --audit /abs/audit.jsonl [--hold N] [--hold-tabs JSON] [--flag-dir DIR]
// --hold-tabs opens chatgpt.com tabs before serving, as [{url, owner, ttlMs}].
// --flag-dir DIR is read on every call: a file `hide-tabs` unmounts every page
// from the tab list, a file `busy` refuses every lease claim (scope held elsewhere).
// Decisions live in fake_bezbrowser_core.mjs; this file only does I/O.
import { randomUUID } from "node:crypto";
import { appendFileSync, existsSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createInterface } from "node:readline";
import {
  conversationIdFromUrl, historyRefetchScript,
  admitCreate, auditRecord, busyRefusal, claimTab, classifyTool, clearScript, commandGate, focusScript,
  initialState, keyEventParams, openTabCount, parseCall, parseHoldTabs, releaseTab, syncTargets,
  tabIdFor, tabListing, targetIdFor, themeScript, toolError, toolResult, uploadScript, loseClickAck, recoveryObservation, savedScriptRead, savedScript,
} from "./fake_bezbrowser_core.mjs";

const DEFAULT_TTL_MS = 5 * 60 * 1000;
const TOOLS = [
  "browser_status", "browser_tabs", "browser_tab_claim", "browser_tab_release", "browser_cdp",
  "browser_evaluate", "browser_type", "browser_key", "browser_files_upload", "browser_script_save",
  "browser_script_events", "browser_script_get", "browser_script_list",
].map(name => ({ name, description: "fake bezbrowser", inputSchema: { type: "object" } }));

function parseArgv(argv) {
  const options = {};
  for (let i = 0; i < argv.length; i += 2) {
    const flag = argv[i];
    const value = argv[i + 1];
    if (!flag?.startsWith("--") || value === undefined) throw new Error(`bad flag: ${flag}`);
    options[flag.slice(2)] = value;
  }
  for (const key of ["cdp", "context", "browser-id", "account-id", "audit"]) {
    if (!options[key]) throw new Error(`missing --${key}`);
  }
  return {
    cdpUrl: options.cdp,
    context: options.context,
    browserId: options["browser-id"],
    accountId: options["account-id"],
    audit: options.audit,
    hold: Number(options.hold ?? 0),
    holdTabs: options["hold-tabs"] ?? "[]",
    flagDir: options["flag-dir"] ?? null,
  };
}

function connect(url, onEvent = () => {}) {
  const ws = new WebSocket(url);
  const pending = new Map();
  let nextId = 1;
  const opened = new Promise((resolve, reject) => {
    ws.onopen = resolve;
    ws.onerror = () => reject(new Error("CDP connection failed"));
  });
  ws.onmessage = event => {
    const message = JSON.parse(event.data);
    if (message.method) onEvent(message);
    const waiter = pending.get(message.id);
    if (!waiter) return;
    pending.delete(message.id);
    if (message.error) waiter.reject(new Error(message.error.message));
    else waiter.resolve(message.result);
  };
  const send = (method, params = {}, sessionId) => {
    const id = nextId;
    nextId += 1;
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      ws.send(JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) }));
    });
  };
  return { opened, send, close: () => ws.close() };
}

async function main() {
  const options = parseArgv(process.argv.slice(2));
  auditPath = options.audit;
  const sharedPath = options.audit + ".state.json";
  const holds = parseHoldTabs(options.holdTabs);
  if (!holds.ok) throw new Error(holds.code);
  // The page scripts of the real bridge: a saved script runs in the tab's page, and what it emits is kept in a ring that
  // `browser_script_events` reads. The page's own events are the receipt of a send, so the fixture must have them.
  const sessions = new Map();
  const events = [];
  let seq = 0;
  const scripts = new Map();
  let scriptRevision = 0;
  const cdp = connect(options.cdpUrl, message => {
    if (message.method !== "Runtime.bindingCalled" || message.params?.name !== "__bzEmit") return;
    const targetId = [...sessions].find(([, sessionId]) => sessionId === message.sessionId)?.[0];
    const emitted = JSON.parse(message.params.payload);
    events.push({ seq: ++seq, script: emitted.script, name: emitted.name, data: emitted.data, ts: Date.now(),
      tabId: targetId === undefined ? undefined : tabIdFor(state, targetId), browserId: options.browserId });
  });
  await cdp.opened;
  let state = initialState();
  let urls = {};

  // The real ChatGPT document carries its account and user on <html>; the fixture
  // page does not, so the passive read would be denied without them.
  const theme = themeScript(options.accountId, "fixture-user");
  const sessionFor = async targetId => {
    if (!sessions.has(targetId)) {
      const { sessionId } = await cdp.send("Target.attachToTarget", { targetId, flatten: true });
      await cdp.send("Page.enable", {}, sessionId);
      await cdp.send("Runtime.enable", {}, sessionId);
      await cdp.send("Runtime.addBinding", { name: "__bzEmit" }, sessionId);
      await cdp.send("Page.addScriptToEvaluateOnNewDocument", { source: theme }, sessionId);
      await cdp.send("Runtime.evaluate", { expression: theme, returnByValue: true }, sessionId);
      sessions.set(targetId, sessionId);
    }
    return sessions.get(targetId);
  };
  const evaluate = async (targetId, expression) => {
    const sessionId = await sessionFor(targetId);
    return cdp.send("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true }, sessionId);
  };
  // Every call starts from Chrome's own page list, so tabs closed by hand disappear.
  const refresh = async () => {
    const { targetInfos } = await cdp.send("Target.getTargets");
    const pages = targetInfos.filter(t => t.type === "page" && t.browserContextId === options.context);
    urls = Object.fromEntries(pages.map(p => [p.targetId, p.url]));
    state = syncTargets(state, pages.map(p => p.targetId));
  };

  // The real page keeps re-fetching its history; the cache-only read needs that GET.
  const refetch = setInterval(() => {
    for (const [targetId, sessionId] of sessions) {
      const id = conversationIdFromUrl(urls[targetId]);
      if (!id) continue;
      cdp.send("Runtime.evaluate", { expression: historyRefetchScript(id), awaitPromise: true }, sessionId).catch(() => {});
    }
  }, 500);
  refetch.unref();

  const handleTab = async (args, flags) => {
    if (args.action === "list") {
      return toolResult(tabListing(state, { browserId: options.browserId, urls, now: Date.now(), hidden: flags.hidden }));
    }
    if (args.action === "create") {
      const admit = admitCreate(state);
      if (!admit.ok) return toolError(admit.code, "tab limit reached for this browser");
      const { targetId } = await cdp.send("Target.createTarget", {
        url: args.url ?? "about:blank", browserContextId: options.context, background: true,
      });
      await refresh();
      const tabId = tabIdFor(state, targetId);
      const claim = claimTab(state, {
        tabId, owner: args.owner ?? "unowned", requestedLeaseId: undefined, newLeaseId: randomUUID(),
        now: Date.now(), ttlMs: args.ttlMs ?? DEFAULT_TTL_MS,
      });
      state = claim.state;
      return toolResult({ tab: { tabId, browserId: options.browserId }, lease: { leaseId: claim.lease.leaseId,
        owner: claim.lease.owner, tabId }, sessionId: "" });
    }
    if (args.action === "close") {
      const gate = commandGate(state, { tabId: args.tabId, leaseId: args.leaseId, now: Date.now() });
      if (!gate.ok) return toolError(gate.code, "close refused");
      await cdp.send("Target.closeTarget", { targetId: gate.targetId });
      sessions.delete(gate.targetId);
      await refresh();
      return toolResult({ closed: true });
    }
    return toolError("UNSUPPORTED_ACTION", String(args.action));
  };

  const handleClaim = (args, flags) => {
    const refusal = busyRefusal(flags.busy);
    if (!refusal.ok) return toolError(refusal.code, "scope held by another lease");
    const claim = claimTab(state, {
      tabId: args.tabId, owner: args.owner, requestedLeaseId: args.leaseId, newLeaseId: randomUUID(),
      now: Date.now(), ttlMs: args.ttlMs ?? DEFAULT_TTL_MS,
    });
    if (!claim.ok) return toolError(claim.code, "claim refused");
    state = claim.state;
    return toolResult({ lease: { leaseId: claim.lease.leaseId, owner: claim.lease.owner, tabId: args.tabId },
      sessionId: "" });
  };

  const handleRelease = args => {
    const released = releaseTab(state, { tabId: args.tabId, leaseId: args.leaseId, now: Date.now() });
    if (!released.ok) return toolError(released.code, "release refused");
    state = released.state;
    return toolResult({ released: released.released });
  };

  // Every browser command is gated on the tab's current live lease, as bezbrowser does.
  const gated = async (args, run) => {
    const gate = commandGate(state, { tabId: args.tabId, leaseId: args.leaseId, now: Date.now() });
    if (!gate.ok) return toolError(gate.code, "lease check failed");
    try {
      return toolResult(await run(gate.targetId));
    } catch (error) {
      return toolError("CDP_ERROR", error.message);
    }
  };

  const typeText = async (args, targetId) => {
    if (args.selector) {
      const focus = await evaluate(targetId, args.clear ? clearScript(args.selector) : focusScript(args.selector));
      if (focus.result?.value !== true) throw new Error("SELECTOR_NOT_FOUND");
    }
    if (args.text) {
      const sessionId = await sessionFor(targetId);
      await cdp.send("Input.insertText", { text: args.text }, sessionId);
    }
    return { typed: String(args.text ?? "").length };
  };

  const pressKeys = async (args, targetId) => {
    const sessionId = await sessionFor(targetId);
    for (const event of keyEventParams(args.key, args.code, args.modifiers ?? 0)) {
      await cdp.send("Input.dispatchKeyEvent", event, sessionId);
    }
    return { sent: true };
  };

  const script = async (name, args) => {
    if (name === "browser_script_get" || name === "browser_script_list") return savedScriptRead([...scripts.values()], name, args);
    if (name === "browser_script_events") {
      const hit = events.filter(e => e.seq > (args.since ?? 0) && (!args.script || e.script === args.script)
        && (args.tabId === undefined || e.tabId === args.tabId)).slice(0, args.limit ?? 100);
      return toolResult({ events: hit, next: hit.length ? hit.at(-1).seq : Math.max(args.since ?? 0, 0) });
    }
    const targetId = targetIdFor(state, args.scope?.tabId);
    if (targetId === undefined) return toolError("INVALID_SCOPE", "the tab of the script is not open");
    const sessionId = await sessionFor(targetId);
    const source = `(()=>{const bezbrowser={emit:(name,data)=>globalThis.__bzEmit?.(JSON.stringify({script:${JSON.stringify(args.name)},name,data}))};` +
      `if(location.origin!=="https://chatgpt.com")return;${args.code}\n})()`;
    await cdp.send("Page.addScriptToEvaluateOnNewDocument", { source }, sessionId);
    await cdp.send("Runtime.evaluate", { expression: source, returnByValue: true }, sessionId).catch(() => {});
    scripts.set(args.name, savedScript(args, options.browserId, { id: scripts.get(args.name)?.id ?? randomUUID(), revision: ++scriptRevision, now: Date.now() }));
    return toolResult({ revision: scriptRevision, armed: args.scope.leaseId !== undefined });
  };

  const callTool = async (name, args) => {
    const kind = classifyTool(name);
    if (!kind) return toolError("UNKNOWN_TOOL", name);
    if (args.browserId !== undefined && args.browserId !== options.browserId) {
      return toolError("ROUTE_MISMATCH", "browser id does not match this fixture");
    }
    await refresh();
    const flags = readFlags(options.flagDir);
    switch (kind) {
      case "status":
        return toolResult({ browsers: [{ browserId: options.browserId, userScripts: "available" }] });
      case "tabs":
        return handleTab(args, flags);
      case "claim":
        return handleClaim(args, flags);
      case "release":
        return handleRelease(args);
      case "cdp":
        return gated(args, async targetId => {
          const result = await cdp.send(args.method, args.params ?? {}, await sessionFor(targetId));
          if (loseClickAck(flags.loseClickAck, args, result)) {
            renameSync(join(options.flagDir,"lose-click-ack"), join(options.flagDir,"lost-click-ack"));
            throw Error("fixture click executed; acknowledgement lost");
          }
          return result;
        });
      case "evaluate":
        return gated(args, async targetId => evaluate(targetId, args.expression));
      case "type":
        return gated(args, targetId => typeText(args, targetId));
      case "key":
        return gated(args, targetId => pressKeys(args, targetId));
      case "upload":
        return gated(args, async targetId => {
          const result = await evaluate(targetId, uploadScript(args.selector, args.files));
          if (result.exceptionDetails || result.result?.value !== args.files.length) throw Error("fixture upload failed");
          return { uploaded: result.result.value };
        });
      case "script":
        return script(name, args);
      default:
        return toolError("UNKNOWN_TOOL", name);
    }
  };

  const reply = message => process.stdout.write(JSON.stringify(message) + "\n");
  const handleMessage = async message => {
    trace(options.audit, { event: "received", method: message.method ?? null });
    if (message.id === undefined) return;
    if (message.method === "initialize") {
      return reply({ jsonrpc: "2.0", id: message.id, result: {
        protocolVersion: message.params?.protocolVersion ?? "2025-06-18",
        capabilities: { tools: { listChanged: false } },
        serverInfo: { name: "fake-bezbrowser", version: "0.0.0" },
      } });
    }
    if (message.method === "tools/list") {
      return reply({ jsonrpc: "2.0", id: message.id, result: { tools: TOOLS } });
    }
    if (message.method === "tools/call") {
      const parsed = parseCall(message.params);
      if (!parsed.ok) {
        return reply({ jsonrpc: "2.0", id: message.id, error: { code: -32602, message: parsed.code } });
      }
      // Herder keeps a second bridge client for listings; the real server shares one tab world.
      state = loadShared(sharedPath, state);
      const result = await callTool(parsed.name, parsed.args).catch(error =>
        toolError("FAKE_INTERNAL", error.message));
      saveShared(sharedPath, state);
      const tabId = parsed.args.tabId ?? result.structuredContent?.tab?.tabId;
      // `open` is the profile's tab count after the call, the number herder's limit is about.
      const record = auditRecord(parsed.name, { ...parsed.args, tabId }, {
        ok: !result.isError, code: result.isError ? result.structuredContent.error.code : null,
        value: JSON.stringify(result.structuredContent?.result?.value ?? result.structuredContent?.error ?? null).slice(0, 120),
      });
      appendFileSync(options.audit, JSON.stringify({ ...record, observation: recoveryObservation(parsed.args,result), open: openTabCount(state) }) + "\n", { mode: 0o600 });
      return reply({ jsonrpc: "2.0", id: message.id, result });
    }
    if (message.method === "ping") return reply({ jsonrpc: "2.0", id: message.id, result: {} });
    return reply({ jsonrpc: "2.0", id: message.id, error: { code: -32601, message: "method not found" } });
  };

  // Hold tabs for another owner before serving, to exercise the tab limit. Only the first client
  // of a run makes them: later clients share its tab world through the state file.
  const firstClient = !existsSync(sharedPath);
  state = loadShared(sharedPath, state);
  for (let i = 0; firstClient && i < options.hold; i += 1) {
    await handleTab({ action: "create", url: "about:blank", owner: "foreign-holder", ttlMs: 60 * 60 * 1000 }, { hidden: false, busy: false });
  }
  for (const hold of firstClient ? holds.tabs : []) {
    await handleTab({ action: "create", url: hold.url, owner: hold.owner, ttlMs: hold.ttlMs }, { hidden: false, busy: false });
  }

  saveShared(sharedPath, state);
  let queue = Promise.resolve();
  const lines = createInterface({ input: process.stdin });
  lines.on("line", line => {
    if (!line.trim()) return;
    queue = queue.then(() => handleMessage(JSON.parse(line)));
  });
  lines.on("close", () => {
    queue.finally(() => {
      cdp.close();
      process.exit(0);
    });
  });
}

// herder discards this process's stderr, so fatal errors go to the audit file.
let auditPath;
process.on("uncaughtException", error => {
  if (auditPath) trace(auditPath, { event: "fatal", message: error.message });
  process.exit(1);
});
main().catch(error => {
  if (auditPath) trace(auditPath, { event: "fatal", message: error.message });
  process.stderr.write(`fake bezbrowser failed: ${error.message}\n`);
  process.exit(1);
});

// Flags are edge reads: the pure core only sees the booleans.
function readFlags(dir) {
  const has = name => dir !== null && existsSync(join(dir, name));
  return { hidden: has("hide-tabs"), busy: has("busy"), loseClickAck: has("lose-click-ack") };
}

function trace(path, event) {
  appendFileSync(path, JSON.stringify(event) + "\n", { mode: 0o600 });
}

function loadShared(path, fallback) {
  try { return JSON.parse(readFileSync(path, "utf8")); } catch { return fallback; }
}

function saveShared(path, state) {
  const temp = path + "." + process.pid + ".tmp";
  writeFileSync(temp, JSON.stringify(state), { mode: 0o600 });
  renameSync(temp, path);
}
