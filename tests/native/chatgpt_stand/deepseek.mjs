// The fake chat.deepseek.com of the stand, after the live page of 25.12: the page in Russian, the send button without a
// word on it, the buttons of the BezHands bridge after the composer, a list that draws only its last messages, the
// page's own cache in IndexedDB, and an XMLHttpRequest that streams the answer as deltas.
// Flags: slow (seconds of an answer), refuse (the site answers a question with its refusal), cut (the stream breaks in the middle).
import { randomUUID } from "node:crypto";
export const HOST = "chat.deepseek.com";
export const ACCOUNT = '{"value":"fixture-user","__version":"0"}';
const chats = new Map(); // id -> messages as the site's history has them
let attempts = [];

const CALL = '```mcp\n{"target":"hub","tool":"discover","args":{"query":"shell"}}\n```';
function reply(text) {
  if (text.startsWith("[MCP Result: hub/discover]")) return "Нашёл: server-100.";
  if (text.startsWith("@mcp") || text.includes("Процитируй")) return CALL;
  if (text.includes("Оцени")) return '```json\n{"score":5,"why":"Смысл ясен."}\n```';
  return "Ответ: " + text.slice(0, 40);
}
const message = (id, parent, role, content, status = "FINISHED") => ({ message_id: id, parent_id: parent, role, status, inserted_at: Date.now() / 1000,
  fragments: role === "USER" ? [{ id: 1, type: "REQUEST", content }] : [{ id: 2, type: "THINK", content: "Думаю." }, { id: 3, type: "RESPONSE", content }] });
const envelope = data => ({ code: 0, msg: "", data: { biz_code: 0, biz_msg: "", biz_data: data } });

// ---- the page (runs in Chrome)
function pageMain(account) {
  localStorage.setItem("__appKit_userInfo", account);
  const $ = selector => document.querySelector(selector), list = $("main .ds-virtual-list-visible-items"), box = $("textarea"), send = $("#send");
  const chatId = () => location.pathname.split("/a/chat/s/")[1] ?? null;
  let rows = [], running = null;
  let saved;
  setInterval(async () => {
    const { captcha, login } = await (await fetch('/fixture-state')).json();
    if (login && !saved) { saved = location.pathname; localStorage.removeItem('__appKit_userInfo'); history.replaceState({}, '', '/sign_in'); }
    if (captcha && !$('#challenge')) document.body.insertAdjacentHTML('beforeend', '<dialog open id="challenge">CHALLENGE_REQUIRED</dialog>');
    if (!captcha) $('#challenge')?.remove();
  }, 250);
  const draw = () => {
    list.replaceChildren(...rows.slice(-3).map(row => {
      // As the live page: a row of a virtual list, a question under the negative number of its answer, and under a
      // finished answer the buttons, "Читать вслух" among them.
      const user = row.role === "USER", item = document.createElement("div"); item.dataset.virtualListItemKey = user ? -(row.message_id + 1) : row.message_id;
      const element = document.createElement("div"); element.className = user ? "d29f3d7d ds-message _63c77b1" : "ds-message _63c77b1";
      const text = row.fragments.filter(part => part.type !== "THINK").map(part => part.content).join("");
      const inner = document.createElement("div"); inner.className = user ? "fbb737a4" : "ds-markdown ds-assistant-message-main-content";
      const code = /^```(\w+)\n([\s\S]*?)\n?(```)?$/.exec(text);
      if (code) inner.innerHTML = `<div class="md-code-block md-code-block-dark"><div class="md-code-block-banner-wrap"><div class="md-code-block-banner md-code-block-banner-lite"><div><div><span class="d813de27">${code[1]}</span></div><div><div role="button" class="ds-button" tabindex="0">Копировать</div><div role="button" class="ds-button" tabindex="0">Скачать</div></div></div></div></div><pre><span></span></pre></div>`;
      if (code) inner.querySelector("pre span").textContent = code[2]; else inner.textContent = text;
      element.append(inner); element["__reactFiber$fixture"] = { return: { memoizedProps: { messageId: row.message_id } } };
      item.append(element);
      if (!user && !(running && row === rows.at(-1))) item.insertAdjacentHTML("beforeend", '<div class="ds-flex"><div role="button" class="ds-button ds-button--icon" tabindex="0"></div><div role="button" class="ds-button ds-button--icon" tabindex="0" aria-label="Читать вслух"></div></div>');
      return item;
    }));
    // The same button sends and stops; nothing but its picture tells which.
    send.classList.toggle("ds-button--disabled", !running && !box.value.trim());
  };
  const request = (method, url, body, progress) => new Promise((done, fail) => {
    const xhr = new XMLHttpRequest(); xhr.open(method, url);
    if (progress) xhr.addEventListener("progress", () => progress(xhr.responseText));
    xhr.onload = () => done(xhr); xhr.onerror = xhr.onabort = () => fail(xhr); running = progress ? xhr : running;
    xhr.send(body === undefined ? null : JSON.stringify(body));
  });
  const keep = async (id, data) => {
    const db = await new Promise(done => { const ask = indexedDB.open("deepseek-chat", 1); ask.onupgradeneeded = () => ask.result.createObjectStore("history-message"); ask.onsuccess = () => done(ask.result); });
    db.transaction("history-message", "readwrite").objectStore("history-message").put({ key: id, data }, id); db.close();
  };
  box.oninput = draw;
  box.onkeydown = event => { if (event.key === "Enter" && !event.shiftKey && !running) send.onclick(); };
  send.onclick = async () => {
    if (running) return running.abort();
    if (send.classList.contains("ds-button--disabled")) return;
    const prompt = box.value; box.value = "";
    let id = chatId();
    if (!id) {
      id = JSON.parse((await request("POST", "/api/v0/chat_session/create", {})).responseText).data.biz_data.chat_session.id;
      history.pushState({}, "", "/a/chat/s/" + id);
    }
    const parent = rows.at(-1)?.message_id ?? null;
    const ask = { message_id: (parent ?? 0) + 1, role: "USER", fragments: [{ type: "REQUEST", content: prompt }] }, answer = { message_id: ask.message_id + 1, role: "ASSISTANT", fragments: [{ type: "RESPONSE", content: "" }] };
    rows.push(ask, answer); const sending = request("POST", "/api/v0/chat/completion", { chat_session_id: id, parent_message_id: parent, model_type: "default", prompt, ref_file_ids: [], thinking_enabled: true, search_enabled: false }, text => {
      answer.fragments[0].content = text.split("\n").filter(line => line.startsWith("data: ")).map(line => JSON.parse(line.slice(6))).filter(data => !/status/.test(data.p ?? "")).map(data => typeof data.v === "string" ? data.v : data.p === "response/fragments" ? data.v[0].content : "").join(""); draw();
    });
    draw(); let failure;
    try { const xhr = await sending; if (xhr.responseText.startsWith('{')) failure = JSON.parse(xhr.responseText).failure; } catch { /* stopped or cut */ }
    running = null;
    if (failure) rows.pop();
    draw();
    if (failure) {
      const row = list.lastElementChild;
      row.insertAdjacentHTML('beforeend', `<small style="float:right">${failure}</small><button aria-label="Повторить" style="float:left;background:orange;border-radius:50%">↻</button>`);
      row.querySelector('button').onclick = () => { rows.pop(); box.value = prompt; draw(); send.onclick(); };
    }
  };
  if (chatId()) request("GET", "/api/v0/chat/history_messages?chat_session_id=" + chatId()).then(xhr => {
    const data = JSON.parse(xhr.responseText).data.biz_data; rows = data.chat_messages; keep(chatId(), data); draw();
  });
  draw();
}
// What the BezHands bridge (public/mcp-bridge.user.js 2.3.19) does on this page: a button on every call it finds; a press
// that the browser itself made (isTrusted), not a script, runs the call, writes the result into the box and presses Enter.
function bridgeMain() {
  const seen = new WeakSet(), box = document.querySelector("textarea");
  setInterval(() => document.querySelectorAll(".md-code-block").forEach(block => {
    let call; try { call = JSON.parse(block.querySelector("pre").textContent); } catch { return; }
    if (seen.has(block) || !call.target || !call.tool) return;
    seen.add(block);
    const button = document.createElement("button"); button.className = "mcp-inline-play"; button.textContent = "▶";
    button.onclick = async event => {
      if (!event.isTrusted) return;
      await fetch("/bridge-call", { method: "POST", body: JSON.stringify(call) });
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set.call(box, `[MCP Result: ${call.target}/${call.tool}]\n{"targets":["server-100"]}`);
      box.dispatchEvent(new Event("input", { bubbles: true }));
      setTimeout(() => box.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })), 300);
    };
    block.append(button);
  }), 200);
}
const render = unanswered => `<!doctype html><meta charset="utf-8"><title>DeepSeek - В неизвестность</title>
  <div style="visibility:hidden"><iframe src="about:blank#hcaptcha-challenge"></iframe></div>
  <div style="opacity:0"><iframe src="about:blank#hcaptcha-challenge"></iframe></div>
  <div style="position:fixed;left:-3000px"><iframe src="about:blank#hcaptcha-challenge"></iframe></div>
  <nav>${[...chats.keys()].map(id => `<a href="/a/chat/s/${id}">Чат</a>`).join("")}</nav><main><div class="ds-virtual-list-visible-items"></div><div class="ds-virtual-list-visible-items"></div></main>
  <div class="_77cefa5"><div class="_24fad49"><div class="ds-scroll-area__gutters"></div><textarea class="ds-scroll-area" placeholder="Сообщение для DeepSeek" rows="2" autocomplete="off" name="search"></textarea><div class="b13855df"></div></div>
  <div class="ec4f5d61"><div><div tabindex="0" aria-pressed="false" class="ds-toggle-button ds-toggle-button--m"><span>Глубокое мышление</span></div><div tabindex="0" aria-pressed="true" class="ds-toggle-button ds-toggle-button--m ds-toggle-button--selected"><span>Поиск</span></div></div>
  <div class="bf38813a"><div role="button" tabindex="0" class="ds-button ds-button--iconLabelPrimary ds-button--icon"><div class="ds-button__icon">+</div></div><input type="file" multiple style="display:none"><div><div role="button" id="send" class="ds-button ds-button--primary ds-button--filled ds-button--circle"><div class="ds-button__icon">^</div></div></div></div></div></div>
  <div id="mcp-toolbar"><input type="text" value="https://mcp.bezrabotnyi.com" hidden><button class="mcp-btn">MCP All</button><button class="mcp-btn">MCP Tools</button></div>
  <script>(${pageMain})(${JSON.stringify(ACCOUNT)});(${bridgeMain})()</script>${unanswered ? '<script src="/fixture-unanswered.js"></script>' : ''}`;

export async function serve(q, s, { flag, log }) {
  const url = new URL(q.url, `https://${HOST}`), p = url.pathname;
  const json = body => s.writeHead(200, { "content-type": "application/json", "cache-control": "no-store" }).end(JSON.stringify(body));
  if (q.method === "GET" && (p === "/" || p.startsWith("/a/chat/s/"))) { log("document", { p }); return s.writeHead(200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" }).end(render(flag('unanswered-extra'))); }
  if (p === '/fixture-state') return json({captcha:flag('captcha'), login:flag('login')});
  if (p === '/fixture-unanswered.js') { s.writeHead(200, { "content-type": "application/javascript" }); return; }
  if (p === '/fixture-probe') return s.writeHead(200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" }).end('\<!doctype html><title>probe</title>');
  if (p === "/bridge-call") { const chunks = []; for await (const chunk of q) chunks.push(chunk); log("call", JSON.parse(Buffer.concat(chunks))); return json({}); }
  if (p === "/favicon.ico") return s.writeHead(204).end();
  if (p === "/api/v0/chat_session/create") { const id = randomUUID(); chats.set(id, []); return json(envelope({ chat_session: { id } })); }
  if (p === "/api/v0/chat/history_messages") {
    const id = url.searchParams.get("chat_session_id"), rows = chats.get(id); log("history", { chat: id });
    return json(envelope({ chat_session: { id, current_message_id: rows.at(-1)?.message_id ?? null }, chat_messages: rows }));
  }
  if (p === "/api/v0/chat/completion") {
    const chunks = []; for await (const chunk of q) chunks.push(chunk);
    const { chat_session_id: chat, parent_message_id: parent, prompt } = JSON.parse(Buffer.concat(chunks)), rows = chats.get(chat);
    const text = rows[0]?.fragments[0].content.endsWith('Пятнадцать') && rows.length < 30 ? CALL : reply(prompt);
    attempts = flag('rate-four') ? attempts.filter(at => Date.now() - at < 60000) : [];
    attempts.push(Date.now());
    if (flag('rate-four') && attempts.length > 4) { log('over-rate', {chat}); return json({failure:'Слишком частые сообщения. Повторите попытку позже.'}); }
    if (flag('fail-result') && prompt.startsWith('[MCP Result:')) { log('failed-result', {chat}); return json({failure:'Отправка не удалась. Попробуйте позже.'}); }
    if (flag("refuse")) { log("refused", { chat }); return json({ code: 0, msg: "", data: { biz_code: 5, biz_msg: "Лимит сообщений исчерпан", biz_data: null } }); }
    log("send", { chat, text: prompt, reply: text });
    const ask = message((parent ?? 0) + 1, parent, "USER", prompt), answer = message(ask.message_id + 1, ask.message_id, "ASSISTANT", "", "WIP"); rows.push(ask, answer);
    s.writeHead(200, { "content-type": "text/event-stream" });
    const line = (data, event) => s.write((event ? `event: ${event}\n` : "") + `data: ${JSON.stringify(data)}\n\n`);
    line({ request_message_id: ask.message_id, response_message_id: answer.message_id, model_type: "default" }, "ready");
    const pieces = text.match(/[\s\S]{1,7}/g), pause = (flag("slow") ? 6_000 : 600) / pieces.length;
    line({ v: { response: { ...answer, fragments: [{ id: 2, type: "THINK", content: "Думаю." }] } } });
    line({ p: "response/fragments", o: "APPEND", v: [{ id: 3, type: "RESPONSE", content: pieces[0] }] });
    let stopped = false; s.on("close", () => { stopped = true; });
    for (const [index, piece] of pieces.slice(1).entries()) {
      await new Promise(done => setTimeout(done, pause)); if (stopped) break;
      line(index ? { v: piece } : { p: "response/fragments/-1/content", o: "APPEND", v: piece });
      if (flag("cut")) { answer.fragments[1].content = pieces.slice(0, index + 2).join(""); return s.destroy(); }
    }
    answer.fragments[1].content = stopped ? "Остановлено" : text; answer.status = stopped ? "INCOMPLETE" : "FINISHED"; if (stopped) return log("stopped", { chat });
    line({ p: "response", o: "BATCH", v: [{ p: "accumulated_token_usage", v: 148 }, { p: "quasi_status", v: "FINISHED" }] });
    line({ generated_at: Date.now() / 1000, mute: null, quotas: [] }, "update_chat_status");
    line({ p: "response/status", o: "SET", v: "FINISHED" }); line({ content: "Название" }, "title"); line({ click_behavior: "none", auto_resume: false }, "close");
    return s.end();
  }
  log("unexpected", { m: q.method, p }); json({ code: 404 });
}
