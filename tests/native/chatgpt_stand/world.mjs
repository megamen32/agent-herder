// One process: a fake chatgpt.com whose page sends like the real one (POST /backend-api/f/conversation, SSE
// delta), the Chrome that shows it, and a bezbrowser bridge with leases and page-script events. Every herder
// process reaches the same bridge through proxy.mjs, so they share tabs, leases and events as in production.
// Usage: node world.mjs <state dir>. Flag files in the state dir: drop-events (the end of a turn is lost),
// drop-start (the start of a turn is lost: the chat and the prompt),
// net-error (the next page of the site does not load, once: Chrome shows its own error page),
// lost-reply (the site takes the question and answers it, but the page's request fails: Failed to fetch),
// drop-notice (and the bridge says that it dropped events), drop-output-answer (the answer to a block output, and later
// nudges, never appears),
// page-history-429 (Retry-After seconds: the next chat document's own history GET fails once, leaving the page empty),
// long-turn (seconds the first words of an answer take: the page's query cache has nothing of a new chat until the turn ends),
// stale (the page's query cache no longer gets new turns), old-reads (N: after the next send into a chat, the next N reads of its
// data, the page's own and herder's, still give the messages from before that send, as the live site did 29.12), cut / cut-half (the site cuts the stream of an answer after
// its last line or in the middle, and nothing names the end of the turn), busy (tab ids another program holds), offline (Chrome is closed). stdin: {"tab":103,"js":"..."} evaluates in a tab,
// {"open":url} opens a tab nobody leases, {"close":103} closes one, {"close_chat":id} the tabs of a chat, {"reload_chat":id} loads them again, {"only":[id]} every other tab,
// {"fill":20} opens
// old chats until the browser has that many tabs,
// {"lease_over":103} the script of the tab belongs to a lease that is over (another process read the chat).
// README.md describes the chain run.
import { execFileSync } from "node:child_process";
import { createHash, randomUUID, X509Certificate } from "node:crypto";
import { mkdtempSync, readFileSync, appendFileSync, existsSync, rmSync } from "node:fs";
import { createServer as https } from "node:https";
import { createServer as net } from "node:net";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { servePlugins } from "./plugins.mjs";
import * as deepseek from "./deepseek.mjs";
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const dir = process.argv[2];            // state directory
const other = process.env.SITE === "deepseek" ? deepseek : null; // the site of the world: chatgpt.com, or this one
const HOST = other?.HOST ?? "chatgpt.com";
const MODE = process.env.BRIDGE ?? "0.8.4"; // or 0.8.3: a claim always makes a new lease; no lease = events lost
const BROWSER_ID = process.env.BROWSER_ID;
const flag = name => existsSync(join(dir, name));
const log = (kind, data) => appendFileSync(join(dir, "world.jsonl"), JSON.stringify({ t: Date.now(), kind, ...data }) + "\n");
const account = "acct-fixture", user = "user-fixture";
const scope = createHash("sha256").update(other?.ACCOUNT ?? account).digest("hex");
const chats = new Map(); // id -> rows
let sends = 0;
let longRounds = 0;
const pageHistory = new Map(); // chat id -> Retry-After for the first GET, null for subsequent loads
const held = new Map(); // chat id -> {rows, left}: the old messages its data still give (`old-reads`)

// ---- the model
function reply(text) {
  // A chat that works through commands it writes (`@run`): one block, and the end once its output has come.
  if (text.startsWith("[Output of your block]")) {
    if (text.startsWith("[Output of your block]\nGitHub checks for ")) return "DONE: проверки получены";
    if (text.includes("\nexit 124\n")) return "Блок остановлен.\n\nDONE: блок остановлен";
    if (flag("seven-rounds")) { longRounds++; return longRounds >= 7 ? "DONE: семь раундов" : "Ещё один шаг.\n\n```run\necho text-commands-ok\necho ran >> runs.txt\n```"; }
    return text.includes("text-commands-ok") ? "Вывод пришёл.\n\nDONE: блок выполнен" : "Вывода нет.";
  }
  if (text.startsWith("@run ")) {
    if (text.endsWith("Дождись проверок PR.")) return "Жду проверки.\n\nWAIT: checks fixture/repo#1931";
    if (text.includes("Зависни")) return "Жду.\n\n```run\necho begun >> began.txt\necho partial-output\nsleep 120\necho ran >> runs.txt\n```";
    const slow = text.includes("медленно") ? "echo begun >> began.txt\nsleep 8\n" : "";
    return "Посмотрю, где я.\n\n```run\n" + slow + "echo text-commands-ok\npwd\necho ran >> runs.txt\n```";
  }
  if (text.includes("Извлеки из данных цель")) return "Выполнить три шага, по одному за ответ: река, дерево, планета. После третьего шага написать «ГОТОВО».";
  if (text.includes("Проверь последний результат")) {
    const result = /"executor_model_result":"((?:[^"\\]|\\.)*)"/.exec(text)?.[1] ?? "";
    if (result.includes("ГОТОВО")) return '<escape>{"verdict":"done","next_prompt":null,"reason":null}</escape>';
    const next = result.includes("ШАГ 2") ? 3 : 2;
    return `<escape>{"verdict":"continue","next_prompt":"Выполни только шаг ${next}.","reason":null}</escape>`;
  }
  if (/шаг 3/.test(text) && !text.includes("/autopilot")) return "Марс.\n\nШАГ 3 ГОТОВ\n\nГОТОВО";
  if (/шаг 2/.test(text) && !text.includes("/autopilot")) return "Дуб.\n\nШАГ 2 ГОТОВ";
  if (text.includes("/autopilot")) return "Волга.\n\nШАГ 1 ГОТОВ";
  return "ГОТОВ";
}
function shown(id) {
  const old = held.get(id); if (!old) return chats.get(id);
  if (--old.left <= 0) held.delete(id);
  return old.rows;
}
function conversation(id) {
  const mapping = {}; let parent = null;
  const rows = flag("short-window") ? shown(id).slice(-10) : shown(id);
  for (const r of rows) {
    if (parent) mapping[parent].children.push(r.id);
    mapping[r.id] = { id: r.id, parent, children: [], message: { id: r.id, author: { role: r.role }, create_time: r.time, channel: r.role === "assistant" ? "final" : null,
      content: { content_type: "text", parts: [r.text] }, metadata: { model_slug: "gpt-6-2" }, status: "finished_successfully", end_turn: r.role === "assistant" ? true : null, recipient: "all" } };
    parent = r.id;
  }
  return { conversation_id: id, id, title: "Fixture " + id.slice(0, 4), current_node: parent, mapping, is_generating: false };
}
const inventory = () => ({ offset: 0, total: chats.size, items: [...chats].map(([id, rows]) => ({ id, title: "Fixture " + id.slice(0, 4), create_time: rows[0].time, update_time: rows.at(-1).time, async_status: 0 })).reverse() });

// ---- the page (runs in Chrome)
function pageMain(initial, sidebar, account, hydrate, newMarkup, rendered, unanswered, fetchHistory) {
  const form = document.querySelector("form"), main = document.querySelector("main");
  let box = document.querySelector("#prompt-textarea");
  const send = form.querySelector("[data-testid=send-button]"), stop = form.querySelector("[data-stop]");
  // Like the site: the button is in the page only while an answer runs.
  const running = on => { stop.hidden = !on; if (on) form.append(stop); else stop.remove(); }; running(false);
  const chatId = () => location.pathname.split("/")[2] || null;
  // The page's query cache: filled when the chat loads, NOT when a turn arrives (as the live held tab did).
  // Like the site (live 30.12): a chat whose last message has no answer shows Stop for a while after each load.
  const gives_up = () => { running(true); setTimeout(() => running(false), 3000); };
  if (unanswered && initial?.mapping[initial.current_node]?.message?.author.role === "user") gives_up();
  let cached = initial ? { data: initial, at: Date.now() } : null;
  const client = { getQueryCache: () => ({ getAll: () => cached ? [{ queryKey: ["chatgpt-conversation", cached.data.conversation_id], isActive: () => true, state: { status: "success", fetchStatus: "idle", isInvalidated: false, dataUpdatedAt: cached.at, data: cached.data } }] : [] }) };
  main["__reactFiber$fixture"] = { memoizedProps: { client }, return: null };
  window.__reactRouterDataRouter = { state: { loaderData: { root: { sidebarHistory: { accountId: account, chats: Promise.resolve(sidebar) } } } } };
  const append = (role, id, text) => {
    // The site changed its markup (24.12): no `data-message-author-role`; a user turn is a bubble, an assistant turn a response.
    const el = document.createElement(newMarkup ? "div" : "article");
    if (!newMarkup) { el.dataset.messageAuthorRole = role; el.dataset.messageId = id; }
    else if (role === "user") el.dataset.messageId = id; else el.dataset.chatgptAssistantResponse = "";
    if (role === "user") {
      // With `rendered-prompt` the bubble shows the prompt as markup: a word in angle brackets is taken for a tag and is gone.
      // Like the site: a long prompt is folded under a button, whose label is part of the bubble's text.
      const bubble = document.createElement("div"); bubble.dataset.userMessageBubble = ""; bubble.style.whiteSpace = "pre-wrap"; bubble.append(rendered ? text.replace(/<[^<>]+>/g, "") : text);
      if (text.length > 300) { const more = document.createElement("button"); more.type = "button"; more.style.display = "block"; more.textContent = "Показать ещё"; bubble.append(more); }
      el.append(bubble);
    } else {
      // Like the site: the text sits in a response body that names its message.
      const body = document.createElement("div"), named = document.createElement("div");
      body.dataset.responseBody = ""; named.dataset.dilMessageId = id; named.textContent = text; body.append(named); el.append(body);
    }
    if (role === "user") el.dataset.acceptedPromptId = id; else el.dataset.finalResponse = "";
    main.append(el); return el;
  };
  const draw = data => { const path = []; for (let c = data.current_node; c; c = data.mapping[c].parent) path.unshift(data.mapping[c].message); for (const m of path) append(m.author.role, m.id, m.content.parts[0]); };
  if (initial) draw(initial);
  if (fetchHistory) void fetch("/backend-api/conversation/" + chatId() + "?fixture-document-load=1").then(async response => {
    if (!response.ok) return;
    const data = await response.json(); cached = { data, at: Date.now() }; draw(data);
  });
  // Like the site's editor: one paragraph per line.
  document.execCommand("defaultParagraphSeparator", false, "p");
  const blank = () => { box.innerHTML = "<p><br></p>"; }; blank();
  // The site sends what was typed as markdown: marks are escaped and an address is written twice. Only a text it took as
  // pasted literally (its own `span[data-prompt-literal-paste]`) is sent as it is. Measured on pro100 25.12.
  let taken = "";
  const literal = "span[data-prompt-literal-paste]";
  const markdown = t => t.replace(/[\\*_`#<|~](?!\w)|[*_`#<|~]{2,}|^([-#]|\d+\.)(?= )|`|<|\|/gm, m => [...m].map(c => "\\" + c).join(""))
    .replace(/https?:\/\/[^\s\\]+/g, u => `[${u}](${u})`);
  const typed = () => box.querySelector(literal) ? taken.trim() : markdown([...box.childNodes].map(n => n.textContent).join("\n").trim());
  const controls = () => { send.disabled = !box.innerText.trim(); };
  // The site's editor redraws whatever the browser inserted as its own paragraphs.
  const normalize = () => {
    if (box.querySelector(literal)) return;
    const nodes = [...box.childNodes]; const plain = n => n.tagName === "P" && [...n.childNodes].every(c => c.nodeType === 3 || c.tagName === "BR" && n.childNodes.length === 1);
    if (nodes.length && nodes.every(plain)) return;
    const lines = [[]]; const walk = n => { if (n.nodeType === 3) lines.at(-1).push(n.data); else if (n.tagName === "BR") lines.push([]); else { const block = n.tagName !== "SPAN"; if (block && lines.at(-1).length) lines.push([]); [...n.childNodes].forEach(walk); } };
    for (const n of nodes) { const only = n.childNodes?.length === 1 && n.firstChild.tagName === "BR"; if (n.nodeType === 1 && n.tagName !== "BR" && lines.at(-1).started) lines.push([]); if (!only) walk(n); lines.at(-1).started = true; }
    box.replaceChildren(...lines.map(l => { const p = document.createElement("p"); const t = l.join(""); t ? p.append(t) : p.append(document.createElement("br")); return p; }));
    const sel = getSelection(); sel.selectAllChildren(box.lastChild); sel.collapseToEnd();
  };
  // What is pasted the site takes itself, as literal text in one paragraph, its lines divided by breaks and with no input
  // event; a paste of 5,000 characters or more it turns into a file. Measured on pro100 25.12.
  const literally = (...parts) => { const span = document.createElement("span"); span.setAttribute("data-prompt-literal-paste", ""); span.append(...parts); return span; };
  // An address gets the site's own link around it, with an icon in front that is not text. DOM of maha, 26.12.
  const linked = url => {
    const link = document.createElement("span"), inner = document.createElement("span"), icon = document.createElement("span");
    link.setAttribute("text-link-href", url); link.setAttribute("data-rich-text-generated-autolink", "");
    icon.className = "ProseMirror-widget"; icon.setAttribute("data-inline-url-icon", ""); icon.setAttribute("aria-hidden", "true"); icon.contentEditable = "false"; icon.append(document.createElement("span"));
    inner.append(literally(icon, url)); link.append(inner); return link;
  };
  const pasted = event => {
    event.preventDefault(); const text = event.clipboardData.getData("text/plain"); if (text.length >= 5000) return;
    const p = document.createElement("p"); const whole = (box.querySelector(literal) ? taken : "") + text; taken = whole;
    whole.split("\n").forEach((line, i) => { if (i) p.append(document.createElement("br")); for (const part of line.split(/(https?:\/\/\S+)/)) if (part) p.append(/^https?:/.test(part) ? linked(part) : literally(part)); });
    if (whole.endsWith("\n")) { const last = document.createElement("br"); last.className = "ProseMirror-trailingBreak"; p.append(last); }
    box.replaceChildren(p); const sel = getSelection(); sel.selectAllChildren(p); sel.collapseToEnd(); controls();
  };
  const wire = el => { el.addEventListener("input", normalize, { capture: true }); el.addEventListener("paste", pasted); el.oninput = controls; };
  wire(box); controls();
  // The model picker is part of the page. With the flag `hydrate` (ms) the page is still loading from the first thing the
  // runner asks it (`window.__hydrate()`, called by the bridge): until then the page draws its message box again at the first
  // thing typed into it, and the picker is there only when the loading is over (the box is drawn once more then).
  const addPicker = () => { const picker = document.createElement("button"); picker.type = "button"; picker.setAttribute("data-selected-reasoning-effort", "low"); picker.textContent = "Instant"; form.before(picker); };
  const redraw = () => {
    const fresh = document.createElement("div"); fresh.id = box.id; fresh.setAttribute("contenteditable", "true"); fresh.setAttribute("role", "textbox");
    fresh.setAttribute("data-composer-markdown", ""); fresh.style.cssText = box.style.cssText;
    box.replaceWith(fresh); box = fresh; blank(); wire(box); controls();
  };
  if (!hydrate) addPicker();
  else window.__hydrate = () => {
    if (window.__hydrating) return; window.__hydrating = true; let loading = true;
    box.addEventListener("input", () => { if (loading) { loading = false; redraw(); } }, { once: true });
    setTimeout(() => { if (loading && !typed()) redraw(); loading = false; addPicker(); }, hydrate);
  };
  form.onsubmit = async event => {
    event.preventDefault(); if (send.disabled) return;
    const text = typed(), id = crypto.randomUUID();
    blank(); controls(); append("user", id, text); running(true);
    // Like the site after a failed request: the page shows the answer it gets another way, its data do not get the turn.
    const lost = async () => { const answer = await (await fetch("/fixture/answer/" + chatId())).json(); append("assistant", answer.id, answer.text); running(false); };
    const response = await window.fetch("/backend-api/f/conversation", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ action: "next", ...(chatId() ? { conversation_id: chatId() } : {}), messages: [{ id, author: { role: "user" }, content: { content_type: "text", parts: [text] } }] }) }).catch(() => null);
    if (!response) return lost();
    // A stream the site cut is read as far as it came.
    // Like the site, a new chat gets its address as soon as the stream names it, long before the end of a long turn.
    let body = ""; const named = () => /"conversation_id":"([^"]+)"/.exec(body)?.[1];
    try { for await (const part of response.body.pipeThrough(new TextDecoderStream())) { body += part; if (named() && !chatId()) history.replaceState({}, "", "/c/" + named()); } } catch {}
    const fixture = body.split("\n").filter(l => l.includes('"type":"fixture"')).map(l => JSON.parse(l.slice(6)))[0];
    const answer = fixture.fixture_answer; if (fixture.fresh) cached = { data: fixture.fresh, at: Date.now() };
    if (!answer) return gives_up();
    append("assistant", answer.id, answer.text); running(false);
  };
}
function render(id) {
  if (id && flag("page-history-429")) {
    pageHistory.set(id, readFileSync(join(dir, "page-history-429"), "utf8"));
    rmSync(join(dir, "page-history-429"));
  }
  const fetchHistory = pageHistory.has(id);
  const args = JSON.stringify([id && !fetchHistory && chats.has(id) ? conversation(id) : null, inventory(), account, flag("hydrate") ? Number(readFileSync(join(dir, "hydrate"), "utf8")) || 3000 : 0, flag("new-markup"), flag("rendered-prompt"), flag("drop-output-answer"), fetchHistory]).replaceAll("<", "\\u003c");
  return `<!doctype html><html data-theme-account-id="${account}" data-theme-user-id="${user}"><meta charset="utf-8"><title>Fixture</title><main></main>
  <form><div id="prompt-textarea" contenteditable="true" role="textbox" data-composer-markdown style="min-height:20px;white-space:pre-wrap"></div>
  <input id="upload-files" type="file" multiple hidden><button id="composer-submit-button" data-testid="send-button" aria-label="Send message" type="submit">Send</button>
  <button type="button" data-stop data-composer-primary-action="" aria-label="Stop" hidden>Stop</button></form><script>(${pageMain})(...${args})</script></html>`;
}
const requests = {};
// A reply Chrome refuses (it repeats a dropped connection by itself).
const BROKEN = "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n";
async function serve(q, s) {
  if (other) return other.serve(q, s, { flag, log });
  if (await servePlugins(q, s, { account, user, log })) return;
  const { pathname: p, searchParams } = new URL(q.url, "https://chatgpt.com"); requests[p.replace(/[0-9a-f-]{36}/, ":id")] = (requests[p.replace(/[0-9a-f-]{36}/, ":id")] ?? 0) + 1;
  const json = (b, c = 200) => s.writeHead(c, { "content-type": "application/json", "cache-control": "no-store" }).end(JSON.stringify(b));
  if (q.method === "GET" && (p === "/" || p.startsWith("/c/"))) { if (flag("net-error")) { rmSync(join(dir, "net-error"), { force: true }); log("net-error", { p }); return q.socket.end(BROKEN); } log("document", { p }); return s.writeHead(200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" }).end(render(p === "/" ? null : p.slice(3))); }
  if (p.startsWith("/fixture/answer/")) return json(chats.get(p.slice(16)).at(-1));
  if (p === "/chat") return s.writeHead(302, { location: "/" }).end();
  if (p === "/favicon.ico") return s.writeHead(204).end();
  if (p === "/api/auth/session") { log("own-request", { p }); return json({ account: { id: account }, user: { id: user }, accessToken: "local" }); }
  // A request of the runner's own (not the page's): with `limit-after-send` every one after the first send is refused with
  // the provider's 429, as the live site did to the receipt reads of 24.12 (and a count of them is kept for the test).
  const own = () => { log("own-request", { p, after_send: sends > 0 }); return flag("limit-after-send") && sends > 0; };
  if (p === "/backend-api/conversations") { if (own()) return json({ detail: "rate limited" }, 429); return json(inventory()); }
  const read = p.match(/^\/backend-api\/conversations?\/([^/]+)$/);
  if (read && q.method === "PATCH") {
    const chunks = []; for await (const c of q) chunks.push(c);
    const { is_archived: archived } = JSON.parse(Buffer.concat(chunks)); log("archive", { chat: read[1], archived });
    return json({ success: true });
  }
  if (read && searchParams.has("fixture-document-load")) {
    const chat = read[1], retry = pageHistory.get(chat);
    pageHistory.set(chat, null);
    log("page-history", { chat, status: retry ? 429 : 200 });
    if (retry) return s.writeHead(429, { "Retry-After": retry, "Cache-Control": "no-store" }).end("rate limited");
    return json(conversation(chat));
  }
  if (read) { if (own()) return json({ detail: "rate limited" }, 429); return chats.has(read[1]) ? json(conversation(read[1])) : json({}, 404); }
  if (q.method === "POST" && p === "/backend-api/f/conversation") {
    const chunks = []; for await (const c of q) chunks.push(c);
    const body = JSON.parse(Buffer.concat(chunks)); const m = body.messages[0]; const text = m.content.parts[0];
    const id = body.conversation_id ?? randomUUID(); sends++;
    if (!chats.has(id)) chats.set(id, []);
    if (flag("old-reads")) { held.set(id, { rows: chats.get(id).slice(), left: Number(readFileSync(join(dir, "old-reads"), "utf8")) }); rmSync(join(dir, "old-reads")); }
    const answer = { id: randomUUID(), text: reply(text) };
    log("send", { chat: id, message: m.id, answer: answer.id, text: text.slice(0, 600), reply: answer.text.slice(0, 90) });
    chats.get(id).push({ id: m.id, role: "user", text, time: Date.now() / 1000 });
    s.writeHead(200, { "content-type": "text/event-stream" });
    const line = d => s.write("data: " + (typeof d === "string" ? d : JSON.stringify(d)) + "\n\n");
    if (flag("drop-output-answer") && (text.startsWith("[Output of your block]") || text.startsWith("[No answer to the message above."))) {
      line({ type: "resume_conversation_token", conversation_id: id });
      line({ type: "input_message", input_message: { id: m.id }, conversation_id: id });
      line({ type: "fixture", fixture_answer: null, fresh: conversation(id) }); // the page's data have the question
      line("[DONE]");
      return s.end();
    }
    if (flag("lost-reply")) {
      chats.get(id).push({ id: answer.id, role: "assistant", text: answer.text, time: Date.now() / 1000 });
      return q.socket.end(BROKEN);
    }
    line({ type: "resume_conversation_token", conversation_id: id });
    line({ type: "input_message", input_message: { id: m.id }, conversation_id: id });
    const message = { id: answer.id, author: { role: "assistant" }, channel: "final", status: "in_progress", end_turn: null, content: { content_type: "text", parts: [""] } };
    line({ p: "", o: "add", v: { message, conversation_id: id } });
    await new Promise(r => setTimeout(r, flag("long-turn") ? Number(readFileSync(join(dir, "long-turn"), "utf8")) * 1000 : 1500));
    const half = Math.ceil(answer.text.length / 2);
    const cut = flag("cut-half"), fixture = () => line({ type: "fixture", fixture_answer: answer, fresh: flag("stale") ? null : conversation(id) });
    line({ p: "/message/content/parts/0", o: "append", v: answer.text.slice(0, half) }); if (!cut) line({ v: answer.text.slice(half) });
    if (!cut) line({ p: "", o: "patch", v: [{ p: "/message/status", o: "replace", v: "finished_successfully" }, { p: "/message/end_turn", o: "replace", v: true }] });
    chats.get(id).push({ id: answer.id, role: "assistant", text: answer.text, time: Date.now() / 1000 });
    if (text.startsWith("[Output of your block]")) appendFileSync(join(dir, "block-answers"), answer.id + "\n");
    if (cut || flag("cut")) { fixture(); return setTimeout(() => s.destroy(), 200); }
    line({ type: "message_stream_complete", conversation_id: id }); fixture(); line("[DONE]"); return s.end();
  }
  log("unexpected", { m: q.method, p }); json({}, 404);
}

// ---- https + Chrome
const tlsDir = mkdtempSync(join(dir, "tls-")); const key = join(tlsDir, "key.pem");
const cert = execFileSync("openssl", ["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-keyout", key, "-days", "1", "-subj", "/CN=" + HOST, "-addext", `subjectAltName=DNS:${HOST},DNS:login.fixture`], { stdio: ["ignore", "pipe", "ignore"] });
const web = https({ cert, key: readFileSync(key) }, (q, s) => serve(q, s).catch(e => { log("serve-error", { e: String(e.stack) }); try { s.writeHead(500).end(); } catch {} }));
// Opt-in fixture only: a real browser WebSocket, on this same local TLS listener.
// No provider connection; the test sends the socket end only after a logged SSE cut.
const turnSockets = new Map();
web.on("upgrade", (request, socket) => {
  const url = new URL(request.url, `https://${HOST}`), chat = url.searchParams.get("chat");
  const key = request.headers["sec-websocket-key"];
  if (other || !flag("socket-end") || url.pathname !== "/fixture/turn-socket" || !chats.has(chat)
      || request.headers.origin !== `https://${HOST}` || typeof key !== "string") return socket.destroy();
  const accept = createHash("sha1").update(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
  socket.write("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: " + accept + "\r\n\r\n");
  turnSockets.get(chat)?.destroy();
  turnSockets.set(chat, socket);
  const remove = () => { if (turnSockets.get(chat) === socket) turnSockets.delete(chat); };
  socket.on("close", remove); socket.on("error", remove);
  socket.on("data", bytes => { if ((bytes[0] & 15) === 8) socket.end(Buffer.from([0x88, 0])); });
  log("socket-open", { chat });
});
function socketEnd(chat, answer, previous = false) {
  const socket = turnSockets.get(chat);
  const expected = chats.get(chat)?.filter(row => row.role === "assistant").at(previous ? -2 : -1)?.id;
  if (!socket || socket.destroyed || expected !== answer) return false;
  const data = Buffer.from(JSON.stringify({ topic_id: "conversations", payload: { type: "conversation-turn-complete",
    payload: { conversation_id: chat, current_message_id: answer } } }));
  const header = Buffer.alloc(4); header[0] = 0x81; header[1] = 126; header.writeUInt16BE(data.length, 2);
  socket.write(Buffer.concat([header, data])); log("socket-end", { chat, answer });
  return true;
}
await new Promise(r => web.listen(0, "127.0.0.1", r));
const spki = createHash("sha256").update(new X509Certificate(cert).publicKey.export({ type: "spki", format: "der" })).digest("base64");
const browser = await chromium.launch({ executablePath: process.env.HERDER_FIXTURE_CHROMIUM || undefined, channel: process.env.HERDER_FIXTURE_CHROMIUM ? undefined : "chromium", headless: true, args: ["--no-sandbox", "--disable-auto-reload", "--no-proxy-server", "--host-resolver-rules=MAP " + HOST + ":443 127.0.0.1:" + web.address().port + ", MAP login.fixture:443 127.0.0.1:" + web.address().port + ", MAP * ~NOTFOUND", "--ignore-certificate-errors-spki-list=" + spki] });
const context = await browser.newContext();
// ---- the bridge
const tabs = new Map(); // tabId -> {page, cdp, lease, fence}
let nextTab = 100, seq = 0; const events = [], scripts = new Map(); let revision = 1;
// The busy flag file lists tab ids that another program holds: its lease wins until the file is gone.
const busy = id => flag("busy") && readFileSync(join(dir, "busy"), "utf8").split(/\s+/).includes(String(id));
const live = t => busy(t.id) ? { leaseId: "someone", owner: "someone", client: "someone", until: Infinity } : t.lease && t.lease.until > Date.now() ? t.lease : null;
async function addTab(page) {
  const id = nextTab++; const cdp = await context.newCDPSession(page); const t = { id, page, cdp, lease: null, fence: 0, inject: new Map() }; tabs.set(id, t);
  await cdp.send("Runtime.enable"); await cdp.send("Page.enable"); await cdp.send("Runtime.addBinding", { name: "__bzEmit" });
  cdp.on("Runtime.bindingCalled", ({ name, payload }) => {
    if (name !== "__bzEmit") return; const e = JSON.parse(payload);
    // A script saved for a lease is heard only while that lease holds the tab (checked live on 0.8.4).
    const bound = scripts.get(e.script)?.scope.leaseId;
    const lost = (MODE === "0.8.3" && !live(t)) || (bound && live(t)?.leaseId !== bound) || (flag("drop-events") && ["answer", "done"].includes(e.name)) || (flag("drop-start") && ["conversation", "prompt"].includes(e.name));
    log("event", { tab: id, name: e.name, chat: e.data?.conversationId, reason: e.data?.reason, answer: e.data?.currentMessageId, lost });
    if (lost && flag("drop-notice") && e.name === "done") events.push({ seq: ++seq, name: "bezbrowser.dropped", data: { count: 2 }, tabId: id, browserId: BROWSER_ID, ts: Date.now() });
    if (!lost) events.push({ seq: ++seq, script: e.script, name: e.name, data: e.data, tabId: id, browserId: BROWSER_ID, ts: Date.now() });
  });
  page.on("close", () => tabs.delete(id)); page.on("dialog", d => d.dismiss().catch(() => {}));
  return t;
}
// Like the bridge: the text holds the result, the structured content an object (an array is wrapped as {value}).
const ok = p => ({ content: [{ type: "text", text: JSON.stringify(p) }], structuredContent: Array.isArray(p) ? { value: p } : p, isError: false });
const bad = (code, message = code, details) => { const p = { error: { code, message, ...(details ? { details } : {}) } }; return { content: [{ type: "text", text: JSON.stringify(p) }], structuredContent: p, isError: true }; };
const row = t => { const l = live(t); return { id: t.id, tabId: t.id, windowId: 1, browserId: BROWSER_ID, url: t.page.url(), title: "", active: false, leased: !!l, ...(l ? { owner: l.owner, leaseId: l.leaseId, lease: { leaseId: l.leaseId, owner: l.owner, tabId: t.id, fence: t.fence } } : {}) }; };
// Like the live bridge 0.8.6 (24.12): a lease keeps the origin the tab showed when it was taken; a tab created blank has none.
const originOf = t => { try { const u = new URL(t.page.url()); return u.protocol === "about:" ? null : u.origin; } catch { return null; } };
function claim(t, a, client) {
  const cur0 = live(t); const cur = cur0 && cur0.origin !== undefined && cur0.origin !== originOf(t) && cur0.client === client ? null : cur0;
  const same = cur && (a.leaseId === cur.leaseId || cur.client === client && cur.owner === (a.owner ?? "agent"));
  if (cur && !same && !a.force) { if (MODE !== "0.8.3") return bad("TAB_LEASED", "This tab has an active lease held by another owner. Use its leaseId, wait for expiry, or explicitly request force:true.", { tabId: t.id, fence: t.fence, owner: cur.owner, holder: cur.client, ttlMs: 300000 }); }
  t.lease = same && MODE !== "0.8.3" ? { ...cur, until: Date.now() + (a.ttlMs ?? 300000) } : { leaseId: randomUUID(), owner: a.owner ?? "agent", client, origin: originOf(t), until: Date.now() + (a.ttlMs ?? 300000) };
  if (!same || MODE === "0.8.3") t.fence++;
  return ok({ lease: { leaseId: t.lease.leaseId, owner: t.lease.owner, tabId: t.id, fence: t.fence }, sessionId: "s-" + client, tab: row(t) });
}
async function call(name, a, client) {
  // `slow-offline` (seconds): a loaded machine, where even the refusal of the browser takes its time.
  if (flag("slow-offline")) { log("slow-call", { name }); await new Promise(r => setTimeout(r, Number(readFileSync(join(dir, "slow-offline"), "utf8")) * 1000)); return bad("BROWSER_OFFLINE", "The requested browser is not connected.", { browserId: BROWSER_ID }); }
  if (flag("offline")) return bad("BROWSER_OFFLINE", "The requested browser is not connected.", { browserId: BROWSER_ID });
  if (a.browserId !== undefined && a.browserId !== BROWSER_ID) return bad("BROWSER_OFFLINE", "The requested browser is not connected.", { browserId: a.browserId });
  if (name === "browser_status") return ok({ browsers: [{ browserId: BROWSER_ID, connected: true, userScripts: "available" }] });
  if (name === "browser_profiles") return ok({ profiles: [{ browserId: BROWSER_ID }] });
  if (name === "browser_script_list") return ok([...scripts.values()].map(({ code, ...s }) => s));
  if (name === "browser_script_get") return scripts.has(a.name) ? ok(scripts.get(a.name)) : bad("SCRIPT_NOT_FOUND");
  if (name === "browser_script_delete") { scripts.delete(a.name); for (const t of tabs.values()) { const i = t.inject.get(a.name); if (i) { t.inject.delete(a.name); await t.cdp.send("Page.removeScriptToEvaluateOnNewDocument", { identifier: i }).catch(() => {}); } } return ok({ deleted: true }); }
  if (name === "browser_script_events") {
    // `no-ring`: the ring of the bridge no longer holds the old events (it keeps a few hundred): a chat is read from its page.
    if (flag("no-ring")) return ok({ events: [], next: Math.max(a.since ?? 0, 0) });
    const limit = a.limit ?? 100; const hit = events.filter(e => e.seq > (a.since ?? 0) && (!a.script || e.script === a.script) && (a.tabId === undefined || e.tabId === a.tabId)).slice(0, limit);
    return ok({ events: hit, next: hit.length ? hit.at(-1).seq : Math.max(a.since ?? 0, 0) });
  }
  if (name === "browser_script_save") {
    // 0.8.6: a scope may name the lease, the tab, or both (the lease then only confirms the right; the tab is kept).
    const t = a.scope?.tabId !== undefined ? tabs.get(a.scope.tabId) : [...tabs.values()].find(t => live(t)?.leaseId === a.scope?.leaseId);
    if (!t || Object.keys(a.scope ?? {}).length < 1 || (a.scope.leaseId !== undefined && live(t)?.leaseId !== a.scope.leaseId)) return bad("INVALID_SCOPE");
    const src = `(()=>{const bezbrowser={emit:(name,data)=>globalThis.__bzEmit?.(JSON.stringify({script:${JSON.stringify(a.name)},name,data}))};if(location.origin!=="https://${HOST}")return;${a.code}\n})()`;
    const old = t.inject.get(a.name); if (old) await t.cdp.send("Page.removeScriptToEvaluateOnNewDocument", { identifier: old });
    t.inject.set(a.name, (await t.cdp.send("Page.addScriptToEvaluateOnNewDocument", { source: src })).identifier);
    scripts.set(a.name, { name: a.name, code: a.code, scope: { browserId: BROWSER_ID, tabId: t.id, ...(a.scope.leaseId && a.scope.tabId === undefined ? { leaseId: a.scope.leaseId } : {}) }, updatedAt: Date.now() });
    return ok({ revision: ++revision, armed: a.scope.leaseId !== undefined });
  }
  if (name === "browser_tabs") {
    if (a.action === "list" || !a.action) return ok({ browserId: BROWSER_ID, tabs: [...tabs.values()].map(row), leases: [...tabs.values()].filter(live).map(t => ({ tabId: t.id, owner: t.lease.owner, leaseId: t.lease.leaseId })) });
    if (a.action === "create") { const page = await context.newPage(); const t = await addTab(page); if (a.url && a.url !== "about:blank") page.goto(a.url).catch(() => {}); const c = claim(t, a, client).structuredContent; return ok({ tab: { ...row(t), url: a.url ?? "about:blank" }, lease: c.lease, sessionId: c.sessionId }); }
    if (a.action === "close") { const t = tabs.get(a.tabId); if (!t) return bad("TAB_NOT_FOUND"); await t.page.close(); return ok({ closed: true }); }
    return bad("UNSUPPORTED_ACTION");
  }
  // Like the live bridge (24.12): a claim of a gone tab says TAB_NOT_FOUND, a release says that no lease is held, and every
  // command to it carries Chrome's own words.
  const t = tabs.get(a.tabId);
  if (!t && name === "browser_tab_claim") return bad("TAB_NOT_FOUND", "The requested tab is not in this connected browser.", { tabId: a.tabId });
  if (!t && name === "browser_tab_release") return bad("LEASE_REQUIRED", "The current leaseId is required to release a tab.", { browserId: BROWSER_ID, tabId: a.tabId });
  if (!t) return bad("CHROME_ERROR", `No tab with id: ${a.tabId}.`);
  if (name === "browser_tab_claim") return claim(t, a, client);
  if (name === "browser_tab_release") { const l = live(t); if (l && a.leaseId && l.leaseId !== a.leaseId) return bad("LEASE_INVALID"); t.lease = null; return ok({ released: !!l }); }
  const l = live(t); if (a.leaseId && l?.leaseId !== a.leaseId) return bad("LEASE_INVALID", "stale lease");
  if (name === "browser_tab_label_set") return l && l.origin && l.origin === originOf(t) ? ok({ bound: true }) : bad("LEASE_REQUIRED", "A live lease at the observed origin is required.", {});
  try {
    // Live 30.12: the bridge ran the paste and still said that the lease was lost (another holder took the tab meanwhile).
    if (name === "browser_cdp" && flag("paste-lease-lost") && String(a.params?.expression ?? "").includes("new ClipboardEvent('paste'")) { rmSync(join(dir, "paste-lease-lost")); await t.cdp.send(a.method, a.params); t.lease = null; log("paste-lease-lost", { tab: t.id }); return bad("LEASE_LOST", "The command does not hold the current tab lease."); }
    if (name === "browser_cdp") { if (flag("hydrate") && !t.hydrated && /herder\.chatgpt\.(ready|model|baseline)/.test(String(a.params?.expression ?? ""))) { t.hydrated = true; await t.cdp.send("Runtime.evaluate", { expression: "window.__hydrate && window.__hydrate()" }); } const r = await t.cdp.send(a.method, a.params ?? {}); if (process.env.TRACE) { const x = String(a.params?.expression ?? JSON.stringify(a.params ?? {})), k = a.method + x.slice(0, 60) + "…" + x.slice(-260) + " => " + JSON.stringify(r).slice(0, 500); if (k !== t.last) { t.last = k; log("cdp", { tab: t.id, k }); }
      if (x.includes('"op":"fill"') && JSON.stringify(r).includes("refused:")) log("fill-refused", { tab: t.id, html: await t.page.evaluate(() => document.querySelector("#prompt-textarea").innerHTML), inner: await t.page.evaluate(() => document.querySelector("#prompt-textarea").innerText), req: x.slice(-1500) }); } return ok(r); }
    if (name === "browser_evaluate") return ok(await t.cdp.send("Runtime.evaluate", { expression: a.expression, returnByValue: true, awaitPromise: a.awaitPromise ?? true }));
    if (name === "browser_type") {
      if (a.selector) { const f = await t.page.evaluate(([s, c]) => { const e = document.querySelector(s); if (!e) return false; e.focus(); if (c) { document.execCommand("selectAll"); document.execCommand("delete"); } return true; }, [a.selector, !!a.clear]); if (!f) return bad("SELECTOR_NOT_FOUND"); }
      if (a.text) await t.cdp.send("Input.insertText", { text: a.text }); return ok({ typed: true });
    }
    if (name === "browser_key") { const k = { key: a.key, code: a.code ?? a.key, modifiers: a.modifiers ?? 0, windowsVirtualKeyCode: a.key === "Enter" ? 13 : 0 }; await t.cdp.send("Input.dispatchKeyEvent", { type: "keyDown", ...k, ...(a.key === "Enter" ? { text: "\r" } : {}) }); await t.cdp.send("Input.dispatchKeyEvent", { type: "keyUp", ...k }); return ok({ sent: true }); }
  } catch (e) { return bad("CDP_ERROR", String(e.message)); }
  log("unknown-tool", { name }); return bad("UNKNOWN_TOOL", name);
}
let clients = 0;
const bridge = net(socket => {
  const conn = ++clients; let client = "c" + conn;
  const out = m => socket.write(JSON.stringify(m) + "\n");
  let queue = Promise.resolve();
  socket.on("error", () => {});
  createInterface({ input: socket }).on("error", () => {}).on("line", line => { queue = queue.then(async () => {
    const m = JSON.parse(line); if (m.hello) { client = m.hello + "#" + conn; return; }
    if (m.id === undefined) return;
    if (m.method === "initialize") return out({ jsonrpc: "2.0", id: m.id, result: { protocolVersion: m.params?.protocolVersion ?? "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "bezbrowser", version: MODE } } });
    if (m.method === "tools/list") return out({ jsonrpc: "2.0", id: m.id, result: { tools: [] } });
    if (m.method !== "tools/call") return out({ jsonrpc: "2.0", id: m.id, result: {} });
    const { name, arguments: a = {} } = m.params; const at = Date.now();
    const result = await call(name, a, client).catch(e => bad("FAKE_INTERNAL", String(e.stack)));
    if (!["browser_script_events", "browser_tabs"].includes(name) || result.isError || a.action === "create" || a.action === "close") log("tool", { client, name, action: a.action, tab: a.tabId ?? result.structuredContent?.tab?.tabId, owner: a.owner, ms: Date.now() - at, ok: !result.isError, code: result.structuredContent?.error?.code, msg: result.isError ? result.structuredContent.error.message.slice(0, 200) : undefined });
    out({ jsonrpc: "2.0", id: m.id, result });
  }); });
});
createInterface({ input: process.stdin }).on("line", async l => { const m = JSON.parse(l);
  try {
  if (other && m.sign_in_elsewhere) {
    const page = await context.newPage();
    await page.goto(`https://${HOST}/`, { waitUntil: "commit" });
    await page.waitForFunction(() => localStorage.getItem("__appKit_userInfo"));
    await page.close();
    return console.log(JSON.stringify(true));
  }
  if (m.socket_end) return console.log(JSON.stringify(socketEnd(m.socket_end.chat, m.socket_end.answer, m.socket_end.previous === true)));
  if (m.open) { const t = await addTab(await context.newPage()); await t.page.goto(m.open); return console.log(JSON.stringify(t.id)); } // a tab somebody else opened
  if (m.lease_over) { const own = scripts.get(`herder-chatgpt-network-${m.lease_over}`); own.scope.leaseId = "over"; tabs.get(m.lease_over).lease = null; return console.log("true"); }
  if (m.reload_chat) { const own = [...tabs.values()].filter(t => t.page.url().endsWith("/c/" + m.reload_chat)); for (const t of own) await t.page.reload(); return console.log(own.length); }
  if (m.close_chat) { const own = [...tabs.values()].filter(t => t.page.url().endsWith("/c/" + m.close_chat)); for (const t of own) await t.page.close(); return console.log(own.length); }
  if (m.only) { for (const t of [...tabs.values()]) if (!m.only.some(id => t.page.url().endsWith("/c/" + id))) await t.page.close().catch(() => {}); return console.log("true"); }
  if (m.fill) { while (tabs.size < m.fill) { const t = await addTab(await context.newPage()); await t.page.goto("https://${HOST}/c/" + randomUUID()); } return console.log(tabs.size); }
  if (m.close) { await tabs.get(m.close).page.close(); return console.log("true"); }
  const t = tabs.get(m.tab); console.log(JSON.stringify((await t.page.evaluate(m.js).catch(e => String(e))) ?? null)); }
  // A command naming a tab that is gone must not kill the world: it died once and the next
  // ask read its closed stdout as `Expecting value` (run 52434229236).
  catch (e) { log("ask-failed", { m, e: String(e?.stack ?? e) }); console.log(JSON.stringify({ error: String(e?.message ?? e) })); } });
const sock = join(dir, "bridge.sock"); rmSync(sock, { force: true });
await new Promise(r => bridge.listen(sock, r));
const home = await addTab(await context.newPage()); await home.page.goto(`https://${HOST}/`);
console.log(JSON.stringify({ ready: true, scope, sock }));
const stop = async () => { await browser.close().catch(() => {}); process.exit(0); };
process.on("SIGTERM", stop); process.on("SIGINT", stop);
