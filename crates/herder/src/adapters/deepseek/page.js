// What herder runs in a tab of chat.deepseek.com. It makes no request of its own: it listens to what the page
// itself loads (the history of a chat, the stream of an answer) and reads the page's own cache.
// The file is evaluated again before every operation, so `globalThis.__herderDeepSeek` is always this version;
// what was heard stays in `__herderDeepSeekState` until the page is loaded again.
(() => {
  // ---- decisions (no page, no clock)
  const at = (node, key) => (Array.isArray(node) && /^-?\d+$/.test(key) ? node[Number(key) < 0 ? node.length + Number(key) : Number(key)] : node?.[key]);
  /** One step of the stream's delta protocol: `op` at `path` (slash separated, -1 is the last item) of `root`. */
  const patch = (root, path, op, value) => {
    if (op === "BATCH") { for (const item of value) patch(root, `${path}/${item.p}`, item.o ?? "SET", item.v); return root; }
    const keys = path.split("/").filter(Boolean);
    if (!keys.length) return Object.assign(root, value);
    const last = keys.pop();
    const node = keys.reduce((parent, key) => at(parent, key), root);
    if (node === null || typeof node !== "object") return root;
    const old = at(node, last);
    const key = Array.isArray(node) && Number(last) < 0 ? node.length + Number(last) : last;
    if (op === "APPEND" && typeof old === "string") node[key] = old + value;
    else if (op === "APPEND" && Array.isArray(old)) old.push(...[value].flat());
    else node[key] = value;
    return root;
  };
  const newTurn = request => ({ request, buffer: "", path: "", op: "SET", data: {}, ready: null, closed: false, error: null, quotas: null });
  const takeEvent = (turn, name, data) => {
    if (name === "ready") turn.ready = data;
    else if (name === "close") turn.closed = true;
    else if (name === "update_chat_status") turn.quotas = data.quotas ?? null;
    else if (name === "hint" || name === "toast") { if (data.type === "error" || data.finish_reason) turn.error = String(data.content ?? data.finish_reason ?? name); }
    else if (name === "message" && "v" in data) {
      if ("p" in data) { turn.path = data.p; turn.op = data.o ?? (typeof data.v === "string" && /content$/.test(data.p) ? "APPEND" : "SET"); }
      else if ("o" in data) turn.op = data.o;
      patch(turn.data, turn.path, turn.op, data.v);
    }
  };
  /** The next piece of an answer's stream. A piece may end anywhere; what is not whole yet waits in `buffer`. */
  const feed = (turn, piece) => {
    const blocks = (turn.buffer + piece).replaceAll("\r\n", "\n").split("\n\n");
    turn.buffer = blocks.pop();
    for (const block of blocks) {
      const lines = block.split("\n");
      const name = lines.find(line => line.startsWith("event:"))?.slice(6).trim() ?? "message";
      const raw = lines.filter(line => line.startsWith("data:")).map(line => line.slice(5).trimStart()).join("\n");
      try { takeEvent(turn, name, JSON.parse(raw)); } catch { /* a line of another kind */ }
    }
    return turn;
  };
  /** The site's refusal in place of a stream: `{code, msg, data: {biz_code, biz_msg}}`. */
  const refusal = text => {
    try { const body = JSON.parse(text); return body.code || body.data?.biz_code ? String(body.data?.biz_msg || body.msg || body.data?.biz_code || body.code) : null; } catch { return null; }
  };
  /** How a request that got no stream ended. `refused`: the site itself said no, so it took nothing; else nobody knows. */
  const outcome = (text, status) => { const said = refusal(text); return { error: said ?? `http ${status}`, refused: said !== null || (status >= 400 && status < 500) }; };
  const emptyChat = () => ({ messages: {}, current: null, touched: 0, open: 0, error: null, refused: false, stopped: false, loaded: false });
  /** The messages of a chat after its history was loaded. A later turn that the page already streamed is kept. */
  const withHistory = (chat, data, now) => {
    const messages = { ...chat.messages };
    for (const message of data.chat_messages ?? []) messages[message.message_id] = message;
    return { ...chat, messages, current: Math.max(chat.current ?? 0, data.chat_session?.current_message_id ?? 0) || null, touched: now };
  };
  /** The messages of a chat as far as a running (or ended) turn is known. */
  const withTurn = (chat, turn, now) => {
    const messages = { ...chat.messages }, ask = turn.ready?.request_message_id, answer = turn.data.response;
    if (ask && typeof turn.request.prompt === "string") messages[ask] = { message_id: ask, parent_id: turn.request.parent_message_id ?? null, role: "USER", status: "FINISHED", fragments: [{ type: "REQUEST", content: turn.request.prompt }] };
    if (answer?.message_id) messages[answer.message_id] = answer;
    return { ...chat, messages, current: answer?.message_id ?? ask ?? chat.current, touched: now, error: turn.error };
  };
  const textOf = message => (message.fragments ?? []).filter(part => /(REQUEST|RESPONSE)$/.test(part.type)).map(part => part.content ?? "").join("") || String(message.content ?? "");
  /** The branch of the chat that is shown: from its current message up to the first. */
  const branch = chat => {
    const rows = [], seen = new Set();
    for (let id = chat.current; id && chat.messages[id] && !seen.has(id); id = chat.messages[id].parent_id) { seen.add(id); rows.unshift(chat.messages[id]); }
    return rows;
  };
  // How long an answer that is not finished counts as running when no stream of it is open (the page takes a cut stream up again).
  const CUT_MS = 60_000;
  const snapshotOf = (chat, now) => {
    const path = branch(chat), last = path.at(-1), unfinished = last?.role === "ASSISTANT" ? last.status === "WIP" : Boolean(last) && !chat.error;
    return {
      busy: chat.open > 0 || (unfinished && !chat.stopped && now - chat.touched < CUT_MS), error: chat.error, refused: chat.refused,
      messages: path.map(message => ({ id: `${message.role.toLowerCase()}-${message.message_id}`, role: message.role.toLowerCase(), text: textOf(message).trim() })).filter(row => row.text),
    };
  };

  // ---- the page
  const state = globalThis.__herderDeepSeekState ??= { chats: {}, hooked: false };
  const chatOf = id => state.chats[id] ??= emptyChat();
  const watch = (xhr, url, body) => {
    const path = new URL(url, location.href).pathname;
    if (path === "/api/v0/chat/history_messages") {
      xhr.addEventListener("load", () => {
        try {
          const data = JSON.parse(xhr.responseText).data.biz_data, id = data?.chat_session?.id;
          if (id) state.chats[id] = { ...withHistory(chatOf(id), data, Date.now()), loaded: true };
        } catch { /* not a history */ }
      });
      return;
    }
    let request; try { request = JSON.parse(body); } catch { return; }
    if (path === "/api/v0/chat/stop_stream" && request?.chat_session_id) { state.chats[request.chat_session_id] = { ...chatOf(request.chat_session_id), stopped: true }; return; }
    // Any request of the page that is answered with the stream of a message: a question, another try, a stream taken up again.
    if (!/^\/api\/v0\/chat\/(completion|regenerate|edit_message|continue|resume_stream)$/.test(path) || !request?.chat_session_id) return;
    const id = request.chat_session_id, turn = newTurn(request); let heard = 0;
    const hear = () => {
      let text = ""; try { text = xhr.responseText ?? ""; } catch { return; }
      feed(turn, text.slice(heard)); heard = text.length;
      state.chats[id] = { ...withTurn(chatOf(id), turn, Date.now()), loaded: chatOf(id).loaded || Boolean(turn.ready) };
    };
    state.chats[id] = { ...chatOf(id), open: chatOf(id).open + 1, touched: Date.now(), error: null, refused: false, stopped: false };
    xhr.addEventListener("progress", hear);
    xhr.addEventListener("loadend", () => {
      hear();
      const end = turn.ready ? { error: null, refused: false } : outcome(xhr.responseText, xhr.status);
      state.chats[id] = { ...chatOf(id), open: Math.max(0, chatOf(id).open - 1), error: turn.error ?? end.error, refused: end.refused };
    });
  };
  if (!state.hooked) {
    state.hooked = true;
    const { open, send } = XMLHttpRequest.prototype, urls = new WeakMap();
    XMLHttpRequest.prototype.open = function (method, url) { urls.set(this, String(url)); return open.apply(this, arguments); };
    XMLHttpRequest.prototype.send = function (body) { try { globalThis.__herderDeepSeek.watch(this, urls.get(this), body); } catch { /* the page goes on */ } return send.apply(this, arguments); };
  }
  const shown = element => element.getClientRects().length > 0;
  const sleep = ms => new Promise(done => setTimeout(done, ms));
  const until = async (check, ms) => { for (const end = Date.now() + ms; !check(); await sleep(50)) if (Date.now() > end) return false; return true; };
  const openChat = () => /^\/a\/chat\/s\/([a-z0-9-]+)$/i.exec(location.pathname)?.[1] ?? null;
  /** The message box and its own button. The page is in the user's language and other programs add buttons to it, so neither
   *  words nor places on the page name them: the box shares its frame with the file input, the button is the frame's last. */
  const composer = () => {
    for (const box of [...document.querySelectorAll("textarea")].filter(shown)) {
      for (let frame = box.parentElement; frame && frame !== document.body; frame = frame.parentElement) {
        if (!frame.querySelector('input[type="file"]')) continue;
        const button = [...frame.querySelectorAll('[role="button"],button')].filter(shown).at(-1);
        if (button) return { box, button };
        break;
      }
    }
    return null;
  };
  const put = (box, text) => {
    box.focus();
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set.call(box, text);
    box.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertText", data: text }));
  };
  const enabled = button => !button.classList.contains("ds-button--disabled") && button.getAttribute("aria-disabled") !== "true" && !button.disabled;
  const cached = async id => {
    const db = await new Promise((done, fail) => { const ask = indexedDB.open("deepseek-chat"); ask.onupgradeneeded = () => ask.transaction.abort(); /* never make the page's database for it */ ask.onsuccess = () => done(ask.result); ask.onerror = () => fail(ask.error); });
    try {
      return await new Promise((done, fail) => { const ask = db.transaction("history-message").objectStore("history-message").get(id); ask.onsuccess = () => done(ask.result?.data ?? null); ask.onerror = () => fail(ask.error); });
    } finally { db.close(); }
  };
  /** The last resort: what the page draws. Long chats draw only the part in view, and nothing tells that an answer runs. */
  const drawn = () => [...document.querySelectorAll(".ds-message")].map((element, index) => {
    const answer = element.querySelector(".ds-markdown"), copy = (answer ?? element).cloneNode(true);
    for (const block of copy.querySelectorAll(".md-code-block")) block.replaceWith("\n```" + (block.querySelector(".md-code-block-banner span")?.textContent ?? "") + "\n" + (block.querySelector("pre")?.textContent ?? "").trimEnd() + "\n```\n");
    const fiber = element[Object.keys(element).find(key => key.startsWith("__reactFiber$"))], role = answer ? "assistant" : "user";
    return { id: `${role}-${fiber?.return?.memoizedProps?.messageId ?? index + 1}`, role, text: copy.textContent.trim() };
  }).filter(row => row.text);
  const snapshot = async () => {
    const id = openChat(), base = { origin: location.origin, path: location.pathname };
    if (!id) return { ...base, busy: false, error: null, messages: [] };
    if (!state.chats[id]?.current) { try { const data = await cached(id); if (data) state.chats[id] = withHistory(chatOf(id), data, Date.now()); } catch { /* no cache */ } }
    if (state.chats[id]?.current) return { ...base, source: state.chats[id].loaded ? "live" : "cache", ...snapshotOf(state.chats[id], Date.now()) };
    return { ...base, source: "drawn", busy: state.chats[id]?.open > 0 ? true : null, error: state.chats[id]?.error ?? null, refused: state.chats[id]?.refused ?? false, messages: drawn() };
  };

  globalThis.__herderDeepSeek = {
    watch, snapshot,
    /** Puts the text into the box. A person's own text there is kept and comes back after the send. */
    fill(text) {
      const id = openChat(), found = composer();
      if (!found) return "no_composer";
      if (id && state.chats[id]?.current && snapshotOf(state.chats[id], Date.now()).busy) return "busy";
      if (id && state.chats[id]) state.chats[id] = { ...state.chats[id], error: null, refused: false }; // said of the message before
      state.draft = found.box.value !== text ? found.box.value : "";
      state.text = text; put(found.box, text);
      return "ready";
    },
    async click() {
      const text = state.text; state.text = null;
      if (typeof text !== "string") return false;
      const ready = await until(() => { const found = composer(); return found?.box.value === text && enabled(found.button); }, 5_000);
      if (!ready) { const box = composer()?.box; if (box?.value === text) put(box, state.draft); return false; }
      composer().button.click();
      if (state.draft && await until(() => composer()?.box.value === "", 5_000)) put(composer().box, state.draft);
      return true;
    },
    /** Stops the answer to the question `input` while it runs (the send button is the stop button then). */
    async stop(input) {
      const now = await snapshot(), asked = now.messages.filter(row => row.role === "user").at(-1);
      if (now.busy !== true || asked?.id !== input) return false;
      const id = openChat(), found = composer();
      if (!found) return false;
      found.button.click();
      state.chats[id] = { ...chatOf(id), stopped: true };
      return until(() => !snapshotOf(chatOf(id), Date.now()).busy, 5_000);
    },
    core: { patch, newTurn, feed, outcome, emptyChat, withHistory, withTurn, snapshotOf },
  };
})();
