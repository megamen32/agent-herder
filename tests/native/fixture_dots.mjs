// Fake ChatGPT Dot for browser_adapter_fixture.mjs (enabled by --dots). Shapes follow the live
// pro100 page of 20.12.2026: `/backend-api/tbo` lists the account's Dots, `/backend-api/tbo/<id>`
// names the room and its owner, the room's `/messages` answer is the newest page oldest first,
// and `/dots/<64 hex>~<32 hex>` renders `article.message-row` rows with a "Message" textbox and a
// "Send" button. Without --dots the account has no Dot (an empty list, never an unexpected request).
export const DOT_TBO = "0123456789abcdef".repeat(4) + "~" + "fedcba9876543210".repeat(2);
export const DOT_ROOM = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
export const DOT_OWNER = "user-fixtureowner000000000000";
const DOT_SELF = "dot-fixture-member";
export const dotReply = text => "Dot heard: " + text;
/** How long after load the composer appears (the live page hydrates it ~1-3 s after navigation). */
export const DOT_MOUNT_MS = 2500;
/** How long the own row keeps its client UUID before it takes the room's message id. */
export const DOT_ACK_MS = 1500;

/** The room after the person said `text`: their message and the Dot's reply (pure). */
export function said(messages, text, now) {
  const at = new Date(now).toISOString();
  const next = n => DOT_ROOM + "~m" + String(messages.length + n).padStart(4, "0");
  return [...messages,
    { id: next(1), role: "user", account_user_id: DOT_OWNER, content: { text, attachments: [] }, created_at: at, deleted_at: null },
    { id: next(2), role: "user", account_user_id: DOT_SELF, content: { text: dotReply(text), attachments: [] }, created_at: at, deleted_at: null }];
}

function installDot(initial, draft, mountMs, ackMs) {
  const main = document.querySelector("main"), editor = document.createElement("div"), send = document.createElement("button");
  Object.assign(editor, { contentEditable: "true", style: "min-height:20px" });
  editor.setAttribute("role", "textbox");
  editor.setAttribute("aria-label", "Message");
  Object.assign(send, { type: "button", textContent: "Send" });
  send.setAttribute("aria-label", "Send");
  // Like the live page, the composer mounts a while after the URL is already the Dot's.
  setTimeout(() => document.body.append(editor, send), mountMs);
  // Somebody's unsent draft, and every change of the composer reported to the fixture.
  editor.textContent = draft;
  const report = () => fetch("/__fixture/dots/editor", { method: "POST", body: JSON.stringify({ text: editor.innerText }) });
  new MutationObserver(report).observe(editor, { childList: true, characterData: true, subtree: true });
  const render = rows => main.replaceChildren(...rows.map(row => {
    const article = document.createElement("article");
    article.className = "message-row" + (row.own ? " self" : "");
    article.dataset.messageId = row.id;
    // Live shape: the body holds a screen-reader sender heading ("You" in own rows) before the text.
    const body = document.createElement("div"), sender = document.createElement("h4"), text = document.createElement("div");
    body.className = "message-body";
    sender.className = "sr-only";
    sender.style.cssText = "position:absolute;width:1px;height:1px;overflow:hidden;clip:rect(0,0,0,0)";
    sender.textContent = row.own ? "You" : "dot";
    text.className = "message-text";
    text.textContent = row.text;
    body.append(sender, text);
    article.append(body);
    return article;
  }));
  let shown = initial;
  send.onclick = async () => {
    const text = editor.innerText.trim();
    if (!text) return;
    editor.replaceChildren();
    // Like the live page: the own row shows at once under a client UUID, and only takes the room's
    // message id when the server has stored it.
    render(shown = [...shown, { id: crypto.randomUUID(), own: true, text }]);
    const response = await fetch("/__fixture/dots/send", { method: "POST", body: JSON.stringify({ text }) });
    const rows = await response.json();
    setTimeout(() => render(shown = rows), ackMs);
  };
  render(initial);
}

export function createDots(enabled, getAccount) {
  let messages = said([], "Fixture Dot, are you there?", Date.UTC(2026, 11, 20, 10));
  const sends = [];
  let draft = "", editor = null;
  const doc = { id: DOT_TBO, is_primary: true, status: "active", messaging_room_id: DOT_ROOM, owner_account_user_id: DOT_OWNER };
  const rows = () => messages.map(m => ({ id: m.id, own: m.account_user_id === DOT_OWNER, text: m.content.text }));
  const page = () => `<!doctype html><html data-theme-account-id="${getAccount()}" data-theme-user-id="fixture-user">
    <meta charset="utf-8"><title>Dot</title><main></main>
    <script>(${installDot})(${JSON.stringify(rows()).replaceAll("<", "\\u003c")}, ${JSON.stringify(draft).replaceAll("<", "\\u003c")}, ${DOT_MOUNT_MS}, ${DOT_ACK_MS});</script>`;
  // Answers one fixture request; false when it is not a Dot request.
  async function route(method, path, request, json, response) {
    if (method === "GET" && path === "/backend-api/tbo") return json({ cursor: null, items: enabled ? [doc] : [] }), true;
    if (!enabled) return false;
    if (method === "GET" && path === "/backend-api/tbo/" + DOT_TBO) return json(doc), true;
    if (method === "GET" && path === "/backend-api/messaging/rooms/" + DOT_ROOM + "/messages") {
      return json({ items: messages.slice(-10), prev_cursor: null, next_cursor: null }), true;
    }
    if (method === "GET" && path === "/dots/" + DOT_TBO) {
      return response.writeHead(200, { "content-type": "text/html; charset=utf-8" }).end(page()), true;
    }
    const body = async () => {
      const chunks = [];
      for await (const chunk of request) chunks.push(chunk);
      return JSON.parse(Buffer.concat(chunks).toString("utf8"));
    };
    if (method === "POST" && path === "/__fixture/dots/editor") return editor = (await body()).text, json({}), true;
    if (method === "POST" && path === "/__fixture/dots/send") {
      const { text } = await body();
      sends.push(text);
      messages = said(messages, text, Date.now());
      return json(rows()), true;
    }
    return false;
  }
  // `draft`: what the composer holds when the Dot page next loads.
  return { route, draft: text => (draft = text, true), snapshot: () => ({ sends: [...sends], messages: messages.length, editor }) };
}
