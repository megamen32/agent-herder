// What herder runs in a tab of chat.deepseek.com. It makes no request of its own: it keeps what the page itself loads
// (the history of a chat, the stream of an answer) and works the message box. It decides nothing: what was heard goes
// to `adapters/deepseek/heard.rs` as it came.
// The file is evaluated again before every operation, so `globalThis.__herderDeepSeek` is always this version;
// what was heard stays in `__herderDeepSeekState` until the page is loaded again.
(() => {
  // chats: id -> {known: what Rust made of the turns it has read, history: {at, live, current, messages}, turns: [...]}
  const state = globalThis.__herderDeepSeekState ??= { chats: {}, hooked: false, turn: 0 };
  const chatOf = id => state.chats[id] ??= { known: null, history: null, turns: [] };
  // Only what is read of a message: the thinking of a long chat is large.
  const slim = ({ message_id, parent_id, role, status, fragments, content }) => ({ message_id, parent_id, role, status, content,
    fragments: (fragments ?? []).filter(part => part.type !== "THINK").map(part => ({ type: part.type, content: part.content })) });
  const historyOf = (data, live) => ({ at: Date.now(), live, current: data.chat_session?.current_message_id ?? null, messages: (data.chat_messages ?? []).map(slim) });
  const watch = (xhr, url, body) => {
    const path = new URL(url, location.href).pathname;
    if (path === "/api/v0/chat/history_messages") {
      const over = new Set(Object.values(state.chats).flatMap(chat => [chat.known?.turn, ...chat.turns.filter(turn => !turn.open).map(turn => turn.n)]));
      xhr.addEventListener("load", () => {
        try {
          const data = JSON.parse(xhr.responseText).data.biz_data, id = data?.chat_session?.id;
          if (!id || (chatOf(id).known && !over.has(chatOf(id).known.turn))) return; // read since the page asked: newer than this history
          // The turns that were over when the page asked are in the history, the others go on top of it.
          state.chats[id] = { known: null, history: historyOf(data, true), turns: chatOf(id).turns.filter(turn => !over.has(turn.n)) };
        } catch { /* not a history */ }
      });
      return;
    }
    let request; try { request = JSON.parse(body); } catch { return; }
    const id = request?.chat_session_id;
    if (!id) return;
    if (path === "/api/v0/chat/stop_stream") { const turn = chatOf(id).turns.at(-1); if (turn) turn.stopped = true; return; }
    // Any request of the page that is answered with the stream of a message: a question, another try, a stream taken up again.
    if (!/^\/api\/v0\/chat\/(completion|regenerate|edit_message|continue|resume_stream)$/.test(path)) return;
    const turn = { n: ++state.turn, sent_at: Date.now(), prompt: request.prompt ?? null, parent: request.parent_message_id ?? null, text: "", status: 0, open: true, stopped: false, at: Date.now() };
    chatOf(id).turns.push(turn); if (state.tools) state.tools.chat ??= id;
    const hear = () => { try { turn.text = xhr.responseText ?? ""; turn.at = Date.now(); } catch { /* not text */ } };
    xhr.addEventListener("progress", hear);
    xhr.addEventListener("loadend", () => { if (xhr.status) hear(); turn.status = xhr.status; turn.open = false; void toolStep(id); });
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
  /** One round of the tools: the BezHands bridge, a userscript of this browser, puts a button on a call it finds in an
   *  answer. A press runs the call; the bridge writes the result into the box and sends it, which starts the next answer.
   *  The bridge takes only a press of the browser itself, so herder presses (see `aim`) and the page waits for it.
   *  Runs only in a chat that herder's own message gave the tools, until an answer has no call. */
  const toolStep = async id => {
    const tools = state.tools;
    if (!tools || tools.chat !== id) return;
    const over = () => { if (state.tools === tools) state.tools = null; };
    const button = () => openChat() === id ? [...document.querySelectorAll(".ds-message")].at(-1)?.querySelector(".ds-markdown .mcp-inline-play") : null;
    while (blocked() && state.tools === tools) await sleep(250);
    if (failedRow()) return;
    if (openChat() !== id || chatOf(id).turns.at(-1)?.stopped || tools.left-- <= 0 || !await until(button, 5_000) || state.tools !== tools) return over();
    const turn = state.turn;
    tools.call = button; tools.pressed = false;
    const pressed = event => { if (event.isTrusted && button()?.contains(event.target)) tools.pressed = true; };
    document.addEventListener("click", pressed, true);
    // The bridge sends with the Enter key, which a site may not take: then the result still stands in the box.
    const written = () => composer()?.box.value.startsWith("[MCP ");
    while (!tools.pressed && state.turn === turn && state.tools === tools && !written()) await sleep(250);
    const went = await until(() => state.turn > turn || written() || state.tools !== tools, 120_000);
    document.removeEventListener("click", pressed, true); if (tools.call === button) tools.call = null; // else the next round is already at it
    if (!went || state.tools !== tools) return over();
    if (await until(() => state.turn > turn || state.tools !== tools, 6_000)) return;
    if (written() && !blocked() && !failedRow() && enabled(composer().button)) composer().button.click();
    if (!await until(() => state.turn > turn, 10_000)) over();
  };
  const visible = el => {
    const r = el.getBoundingClientRect();
    return el.checkVisibility({opacityProperty:true, visibilityProperty:true, checkOpacity:true, checkVisibilityCSS:true}) &&
      r.width > 0 && r.height > 0 && r.bottom > 0 && r.right > 0 && r.top < innerHeight && r.left < innerWidth;
  };
  const challenge = () => [...document.querySelectorAll('iframe[src*="hcaptcha"][src*="challenge"], [data-state="CHALLENGE_REQUIRED"], [role="dialog"], dialog[open]')]
    .some(el => visible(el) && (el.matches('iframe,[data-state="CHALLENGE_REQUIRED"]') || el.textContent.includes('CHALLENGE_REQUIRED')));
  const blocked = () => location.pathname.startsWith('/sign_in') || challenge();
  const failedRow = () => {
    const row = [...document.querySelectorAll('[data-virtual-list-item-key^="-"]')].at(-1);
    const label = [...(row?.querySelectorAll('*') ?? [])].find(el => !el.children.length && !el.closest('.ds-message') && shown(el) &&
      /^(Слишком частые сообщения\. Повторите попытку позже\.|Отправка не удалась\. Попробуйте позже\.)$/.test(el.textContent.trim()));
    if (!label) return null;
    const buttons = [...row.querySelectorAll('button,[role="button"]')].filter(el => shown(el) && !el.closest('.ds-message') &&
      (el.getAttribute('aria-label')?.includes('Повтор') || el.querySelector('svg') || el.textContent.trim() === '↻'));
    return {key:row.dataset.virtualListItemKey, reason:label.textContent.trim(), button:buttons.length === 1 ? buttons[0] : null};
  };
  const snapshot = async () => {
    const id = openChat(), chat = id ? chatOf(id) : null, base = { origin: location.origin, path: location.pathname, now: Date.now() };
    if (!chat) return base;
    if (!chat.known && !chat.history) { try { const data = await cached(id); if (data) chat.history ??= historyOf(data, false); } catch { /* no cache */ } }
    return { ...base, ...chat, tools: state.tools?.chat === id, drawn: chat.known || chat.history ? null : drawn() };
  };

  globalThis.__herderDeepSeek = {
    watch, snapshot,
    screen() {
      const row = failedRow();
      return {origin:location.origin, path:location.pathname, captcha:challenge(), key:row?.key, reason:row?.reason,
        remaining:state.tools?.left, pressed:state.tools?.pressed, loaded:!!document.querySelector('.ds-message')};
    },
    resume(id, left) {
      if (openChat() !== id || state.tools || blocked()) return false;
      state.tools = {chat:id, left}; void toolStep(id); return true;
    },
    retry(key) {
      const row = failedRow();
      if (blocked() || !row?.button || row.key !== key) return false;
      row.button.click(); return true;
    },
    /** What Rust made of the chat up to the turn `n` takes the place of the raw streams, which are long. */
    keep(id, n, known) { const chat = chatOf(id); chat.known = known; chat.history = null; chat.turns = chat.turns.filter(turn => turn.open || turn.n > n); return true; },
    /** Puts the text into the box. A person's own text there is kept and comes back after the send. */
    fill(text) {
      const found = composer();
      if (!found) return "no_composer";
      state.draft = found.box.value !== text ? found.box.value : "";
      state.text = text; put(found.box, text);
      return "ready";
    },
    /** `rounds`: how many calls the model may make before it must answer; 0 gives it no tools. */
    async click(rounds) {
      const text = state.text; state.text = null;
      if (typeof text !== "string") return false;
      const ready = await until(() => { const found = composer(); return found?.box.value === text && enabled(found.button); }, 5_000);
      if (!ready) { const box = composer()?.box; if (box?.value === text) put(box, state.draft); return false; }
      state.tools = rounds > 0 ? { chat: null, left: rounds } : null; // the chat is known when the page sends
      if (blocked() || failedRow()) return false;
      composer().button.click();
      if (state.draft && await until(() => composer()?.box.value === "", 5_000)) put(composer().box, state.draft);
      return true;
    },
    /** Puts the focus on the button of the last call, where the Enter key presses it, and tells how the call stands. */
    aim() {
      if (blocked() || failedRow()) return null;
      const { tools } = state, button = tools?.call?.();
      button?.focus({ preventScroll: true });
      return { tools: !!tools, focused: !!button && document.activeElement === button, pressed: !!tools?.pressed };
    },
    /** The send button is the stop button while an answer runs; only then may this be called. */
    stop() {
      const found = composer(), turn = chatOf(openChat()).turns.at(-1), tools = state.tools;
      state.tools = null;
      if (tools && !turn?.open) return true; // between two answers there is only the next call to stop
      if (!found || !turn?.open) return false;
      turn.stopped = true; found.button.click();
      return true;
    },
  };
})();
