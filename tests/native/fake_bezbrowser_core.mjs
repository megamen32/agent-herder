// Pure decisions for the fake bezbrowser MCP server. No I/O, no clock, no
// randomness: `now`, fresh lease ids and tab listings arrive as arguments.
// The effectful shell is fake_bezbrowser.mjs.

export const TAB_LIMIT = 8;
const KEY_CODES = { Enter: { code: "Enter", keyCode: 13, text: "\r" } };

export function initialState() {
  return { nextTabId: 1, tabs: {} };
}

/** Make tabs match the browser's page targets: keep ids, add new, drop gone. */
export function syncTargets(state, targetIds) {
  const kept = {};
  for (const [tabId, tab] of Object.entries(state.tabs)) {
    if (targetIds.includes(tab.targetId)) kept[tabId] = tab;
  }
  let nextTabId = state.nextTabId;
  const known = new Set(Object.values(kept).map(tab => tab.targetId));
  for (const targetId of targetIds) {
    if (known.has(targetId)) continue;
    kept[nextTabId] = { targetId, lease: null };
    nextTabId += 1;
  }
  return { nextTabId, tabs: kept };
}

export function tabIdFor(state, targetId) {
  const entry = Object.entries(state.tabs).find(([, tab]) => tab.targetId === targetId);
  return entry ? Number(entry[0]) : undefined;
}

export function targetIdFor(state, tabId) {
  return state.tabs[tabId]?.targetId;
}

export function openTabCount(state) {
  return Object.keys(state.tabs).length;
}

/** Herder fails open at capacity: the create is refused, nothing is opened. */
export function admitCreate(state, limit = TAB_LIMIT) {
  return openTabCount(state) < limit ? { ok: true } : { ok: false, code: "TAB_LIMIT" };
}

/** A lease that has not run out at `now`, else null. */
export function liveLease(lease, now) {
  return lease && lease.expiresAt > now ? lease : null;
}

/**
 * Grant or renew the lease on a tab, as the real bezbrowser does (its
 * src/leases.mjs, acquire): the holder's lease id renews the lease; the same
 * named owner without it (a restarted herder) gets a new lease and the old id
 * is void; any other owner is refused.
 */
export function claimTab(state, { tabId, owner, requestedLeaseId, newLeaseId, now, ttlMs }) {
  const tab = state.tabs[tabId];
  if (!tab) return { ok: false, code: "NO_SUCH_TAB" };
  const current = liveLease(tab.lease, now);
  const same = current && current.owner === owner && requestedLeaseId === current.leaseId;
  if (current && !same && (!owner || current.owner !== owner)) return { ok: false, code: "TAB_LEASED" };
  const lease = same
    ? { leaseId: current.leaseId, owner, expiresAt: now + ttlMs }
    : { leaseId: newLeaseId, owner, expiresAt: now + ttlMs };
  return { ok: true, state: withLease(state, tabId, lease), lease };
}

/** Release is idempotent for a free tab; a live lease needs its exact id. */
export function releaseTab(state, { tabId, leaseId, now }) {
  const tab = state.tabs[tabId];
  if (!tab) return { ok: false, code: "NO_SUCH_TAB" };
  const current = liveLease(tab.lease, now);
  if (current && current.leaseId !== leaseId) return { ok: false, code: "LEASE_INVALID" };
  return { ok: true, state: withLease(state, tabId, null), released: Boolean(current) };
}

/** Every input and script command needs the tab's current live lease. */
export function commandGate(state, { tabId, leaseId, now }) {
  const tab = state.tabs[tabId];
  if (!tab) return { ok: false, code: "NO_SUCH_TAB" };
  const current = liveLease(tab.lease, now);
  if (!current || current.leaseId !== leaseId) return { ok: false, code: "LEASE_INVALID" };
  return { ok: true, targetId: tab.targetId };
}

/**
 * The tab listing herder reads: `tabs` and `leases` with numeric tab ids.
 * `hidden` models a window where no page is mounted: the tabs vanish from the
 * list while the leases the browser still holds stay visible.
 */
export function tabListing(state, { browserId, urls, now, hidden = false }) {
  const tabs = [];
  const leases = [];
  for (const [id, tab] of Object.entries(state.tabs)) {
    const tabId = Number(id);
    const lease = liveLease(tab.lease, now);
    if (hidden) {
      if (lease) leases.push({ tabId, owner: lease.owner, leaseId: lease.leaseId });
      continue;
    }
    tabs.push({
      tabId,
      browserId,
      url: urls[tab.targetId] ?? "about:blank",
      leased: Boolean(lease),
      ...(lease ? { owner: lease.owner } : {}),
    });
    if (lease) leases.push({ tabId, owner: lease.owner, leaseId: lease.leaseId });
  }
  return { browserId, tabs, leases };
}

/**
 * A claim while another tenant holds the scope is refused, as bezbrowser does
 * for a busy profile. `busy` is decided by the shell from a flag file.
 */
export function busyRefusal(busy) {
  return busy ? { ok: false, code: "TAB_LEASED" } : { ok: true };
}

export function toolResult(payload) {
  return {
    content: [{ type: "text", text: JSON.stringify(payload) }],
    structuredContent: payload,
    isError: false,
  };
}

export function toolError(code, message = code) {
  const payload = { error: { code, message } };
  return {
    content: [{ type: "text", text: JSON.stringify(payload) }],
    structuredContent: payload,
    isError: true,
  };
}

/** The real bridge returns full script metadata for get, but no code for list.
 * Array-valued MCP structured content is wrapped under value. No real account data. */
export function savedScriptRead(rows, name, args) {
  if (name === "browser_script_get") {
    const row = rows.find(script => script.name === args.name);
    return row ? toolResult(row) : toolError("SCRIPT_NOT_FOUND", `No saved page script named ${args.name}.`);
  }
  const value = [...rows].sort((a, b) => a.name < b.name ? -1 : a.name > b.name ? 1 : 0)
    .map(({ code, ...row }) => ({ ...row, bytes: Buffer.byteLength(code), deliveredTo: [] }));
  return { ...toolResult(value), structuredContent: { value } };
}

export function savedScript(args, browserId, { id, revision, now }) {
  const requested = args.scope;
  const scope = { browserId, tabId: requested.tabId, ...(requested.tabId === undefined ? { leaseId: requested.leaseId } : {}) };
  return { id, name: args.name, code: args.code, matches: args.matches,
    excludeMatches: args.excludeMatches ?? [], runAt: args.runAt ?? "document_idle", allFrames: args.allFrames ?? false,
    profiles: args.profiles ?? ["*"], enabled: args.enabled ?? true, world: args.world ?? "USER_SCRIPT",
    ...(args.webhook ? { webhook: args.webhook } : {}), scope, revision, updatedAt: now };
}

/** The tool name and argument object of a `tools/call` request. */
export function parseCall(params) {
  const args = params?.arguments ?? {};
  if (typeof params?.name !== "string" || typeof args !== "object" || Array.isArray(args)) {
    return { ok: false, code: "INVALID_PARAMS" };
  }
  return { ok: true, name: params.name, args };
}

/** Which effect a tool name needs. Unknown names get no effect at all. */
export function classifyTool(name) {
  const kinds = {
    browser_status: "status",
    browser_tabs: "tabs",
    browser_tab_claim: "claim",
    browser_tab_release: "release",
    browser_cdp: "cdp",
    browser_evaluate: "evaluate",
    browser_type: "type",
    browser_key: "key",
    browser_files_upload: "upload",
    browser_script_save: "script",
    browser_script_get: "script",
    browser_script_list: "script",
    browser_script_events: "script",
  };
  return kinds[name] ?? null;
}

/**
 * Tabs to open before serving, from `--hold-tabs`: `[{url, owner, ttlMs}]`.
 * Only chatgpt.com pages count toward herder's limit, so only those are accepted.
 */
export function parseHoldTabs(text) {
  let value;
  try {
    value = JSON.parse(text);
  } catch {
    return { ok: false, code: "HOLD_TABS_JSON" };
  }
  const valid = Array.isArray(value) && value.length <= TAB_LIMIT && value.every(validHold);
  return valid ? { ok: true, tabs: value } : { ok: false, code: "HOLD_TABS_SHAPE" };
}

function validHold(hold) {
  return hold !== null && typeof hold === "object" && !Array.isArray(hold)
    && (hold.url === "https://chatgpt.com/" || conversationIdFromUrl(hold.url) !== null)
    && typeof hold.owner === "string" && hold.owner.length > 0 && hold.owner.length <= 64
    && Number.isInteger(hold.ttlMs) && hold.ttlMs > 0 && hold.ttlMs <= 60 * 60 * 1000;
}

/** CDP parameters for one key press: keyDown then keyUp. Shift is a modifier bit. */
export function keyEventParams(key, code, modifiers = 0) {
  const named = KEY_CODES[key];
  const text = named ? named.text : key.length === 1 ? key : undefined;
  const base = {
    key,
    code: code ?? named?.code ?? key,
    windowsVirtualKeyCode: named?.keyCode ?? (key.length === 1 ? key.toUpperCase().charCodeAt(0) : 0),
    modifiers,
  };
  const down = text === undefined ? { type: "keyDown", ...base } : { type: "keyDown", ...base, text };
  return [down, { type: "keyUp", ...base }];
}

/** Script that focuses the selector. Returns false when nothing matches it. */
export function focusScript(selector) {
  const selectorJson = JSON.stringify(selector);
  return `(()=>{const e=document.querySelector(${selectorJson});if(!e)return false;e.focus();return document.activeElement===e})()`;
}

/** Script that empties the focused editor, so typed text replaces the draft. */
export function clearScript(selector) {
  const selectorJson = JSON.stringify(selector);
  return `(()=>{const e=document.querySelector(${selectorJson});if(!e)return false;e.focus();document.execCommand("selectAll");document.execCommand("delete");return true})()`;
}

/**
 * Script that sets the account and user on the document root, as the real
 * ChatGPT document does. Without it the passive read is cache-only and denied.
 * Runs now and again after each DOMContentLoaded (the script is also registered
 * for future documents).
 */
export function themeScript(accountId, userId) {
  const account = JSON.stringify(accountId);
  const user = JSON.stringify(userId);
  return `(()=>{const set=()=>{const d=document.documentElement;d.dataset.themeAccountId??=${account};d.dataset.themeUserId??=${user}};if(document.documentElement)set();else document.addEventListener("DOMContentLoaded",set,{once:true})})()`;
}

/** One JSONL audit record of a tool call, without any payload. */
export function auditRecord(name, args, outcome) {
  return {
    tool: name,
    tabId: args.tabId ?? null,
    leaseId: args.leaseId ?? null,
    owner: args.owner ?? null,
    action: args.action ?? null,
    method: args.method ?? null,
    head: typeof args.params?.expression === "string" ? args.params.expression.slice(0, 60) : null,
    value: outcome.value ?? null,
    ok: outcome.ok,
    code: outcome.code ?? null,
  };
}

function withLease(state, tabId, lease) {
  const tab = state.tabs[tabId];
  return { ...state, tabs: { ...state.tabs, [tabId]: { ...tab, lease } } };
}

/// The conversation a chat tab shows, from its URL. Anything else is not a chat.
export function conversationIdFromUrl(url) {
  const match = /^https:\/\/chatgpt\.com\/c\/([\w-]{1,128})$/.exec(String(url ?? ""));
  return match ? match[1] : null;
}

/// What the real page does on its own: it re-fetches its conversation history while it
/// is mounted. The herder read observes this GET through the page's own fetch.
export function historyRefetchScript(conversationId) {
  const path = "/backend-api/conversation/" + encodeURIComponent(conversationId);
  return `fetch(${JSON.stringify(path)}, {credentials: "same-origin"}).then(r => r.text()).then(() => true, () => false)`;
}

// Fixture only: put the supplied synthetic bytes into the exact selected file input.
export function uploadScript(selector, files) {
  return `(()=>{const input=document.querySelector(${JSON.stringify(selector)});
    if(!input||input.type!=="file")throw Error("FIXTURE_FILE_INPUT_NOT_FOUND");
    const data=new DataTransfer();
    for(const file of ${JSON.stringify(files)}) {
      const bytes=Uint8Array.from(atob(file.data),c=>c.charCodeAt(0));
      data.items.add(new File([bytes],file.name,{type:file.mimeType}));
    }
    const count=data.files.length; // A fixture may consume and clear the shared FileList in its handler.
    input.files=data.files;
    input.dispatchEvent(new Event("change",{bubbles:true}));
    return count;
  })()`;
}

// Inject a lost acknowledgement only after the fixture executed a successful click.
export function loseClickAck(armed, args, result) {
  return armed && args.method === "Runtime.evaluate" &&
    args.params?.expression?.startsWith("/* herder.chatgpt.click */") === true &&
    result.result?.value?.origin === "https://chatgpt.com" && result.result.value.value === true;
}

// Fixture-only proof of what the adapter saw before a recovery admission.
export function recoveryObservation(args, result) {
  if (args.method !== "Runtime.evaluate") return;
  const op = /^\/\* herder\.chatgpt\.(activity|recovery) \*\//.exec(args.params?.expression ?? "")?.[1];
  if (!op) return;
  const answer=result.structuredContent?.result?.value;
  if (typeof answer?.error === "string") return {op,error:answer.error.slice(0,60)};
  if (op==="activity" && ["idle","busy","unknown"].includes(answer?.value?.activity))
    return {op,activity:answer.value.activity};
  if (op==="recovery") return {op,status:answer?.value===null?"none":answer?.value?.status==="failed"?"failed":"unknown"};
  return {op,status:"unknown"};
}
