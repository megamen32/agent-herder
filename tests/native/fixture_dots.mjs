// Fake ChatGPT Dot for browser_adapter_fixture.mjs (enabled by --dots). Shapes follow the live
// pro100 page of 20.12.2026: `/backend-api/tbo` lists the account's Dots, `/backend-api/tbo/<id>`
// names the room and its owner, the room's `/messages` answer is the newest page oldest first,
// and `/dots/<64 hex>~<32 hex>` renders `article.message-row` rows with a "Message" textbox and a
// "Send" button. Without --dots the account has no Dot (an empty list, never an unexpected request).
export const DOT_TBO = "0123456789abcdef".repeat(4) + "~" + "fedcba9876543210".repeat(2);
export const DOT_ROOM = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
export const DOT_OWNER = "user-fixtureowner000000000000";
const DOT_SELF = "dot-fixture-member";
// The Dot's tasks (live pro100, 25.12.2026): the "Summary" button opens a panel that loads
// `/backend-api/tbo/<id>/activity/topics`; a row of it opens the task beside the room, a dialog named by the task's title
// with a transcript (loaded from the room's `/activity/topics/<topic>/messages`, newest first) and a composer of its own.
export const DOT_TOPIC = "89abcdef01234567".repeat(4) + "~TaskTopic_" + "13579bdf02468ace".repeat(2);
export const DOT_TASK = { id: DOT_TOPIC, title: "Fixture task", description: "Half done", emoji: "x", status: "in_progress",
  created_at: "2026-12-24T10:00:00Z", last_activity_at: "2026-12-24T12:00:00Z" };
/** Another task of the same title: the page opens it again with every panel, and a click never replaces an open task. */
export const DOT_TWIN = { ...DOT_TASK, id: "76543210fedcba98".repeat(4) + "~TaskTopic_" + "ece86420fdb97531".repeat(2) };
export const dotReply = text => "Dot heard: " + text;
/** How long after load the composer appears (the live page hydrates it ~1-3 s after navigation). */
export const DOT_MOUNT_MS = 2500;
/** How long the own row keeps its client UUID before it takes the room's message id. */
export const DOT_ACK_MS = 1500;

/** The room after the person said `text`: their message and the Dot's reply (pure). */
export function said(messages, text, now, attachments = []) {
  const at = new Date(now).toISOString();
  const next = n => DOT_ROOM + "~m" + String(messages.length + n).padStart(4, "0");
  return [...messages,
    { id: next(1), role: "user", account_user_id: DOT_OWNER, content: { text, attachments }, created_at: at, deleted_at: null },
    { id: next(2), role: "user", account_user_id: DOT_SELF, content: { text: dotReply(text), attachments: [] }, created_at: at, deleted_at: null }];
}

function installDot(initial, draft, mountMs, ackMs, tbo, room, twin, locale) {
  const ru = locale === "ru", sendLabel = ru ? "Отправить" : "Send";
  const main = document.querySelector("main"), editor = document.createElement("div"), send = document.createElement("button");
  Object.assign(editor, { contentEditable: "true", style: "min-height:20px" });
  editor.setAttribute("role", "textbox");
  editor.setAttribute("aria-label", ru ? "Сообщение" : "Message");
  Object.assign(send, { type: "button", textContent: sendLabel });
  send.setAttribute("aria-label", sendLabel);
  send.setAttribute("data-composer-primary-action", "");
  const input = document.createElement("input"), slot = document.createElement("div");
  input.type = "file";
  input.multiple = true;
  slot.setAttribute("data-composer-attachments", "");
  let pending = [];
  const uploads = document.createElement("div"), scroll = document.createElement("div"), row = document.createElement("div");
  uploads.className = "composer-uploads";
  scroll.setAttribute("data-composer-attachments-scroll-container", "");
  row.setAttribute("data-composer-attachments-row", "");
  uploads.append(scroll); scroll.append(row);
  input.onchange = async () => {
    const files = [...input.files]; input.value = "";
    for (const file of files) {
      const image = file.type.startsWith("image/");
      const chip = document.createElement("span"), name = document.createElement(image ? "img" : "span"), loading = document.createElement("span"), remove = document.createElement("button");
      chip.className = "group/composer-attachment";
      if (image) { name.alt = file.name; loading.setAttribute("role", "progressbar"); loading.setAttribute("aria-label", (ru ? "Загрузка " : "Uploading ") + file.name); }
      else { name.className = "truncate"; name.textContent = file.name; loading.setAttribute("data-loading-indicator", ""); loading.textContent = ru ? "Загрузка" : "Uploading"; }
      remove.setAttribute("aria-label", ru ? `Удалить «${file.name}»` : "Remove " + file.name);
      const entry = {file, chip, ready: false, text: null};
      remove.onclick = () => { pending = pending.filter(item => item !== entry); chip.remove(); if (!pending.length) uploads.remove(); };
      pending.push(entry); chip.append(name, loading, remove); row.append(chip); slot.append(uploads);
      entry.text = await file.text();
      if (file.name !== "never-ready.txt") setTimeout(() => { entry.ready = true; loading.remove(); }, image ? 1200 : 750);
    }
  };
  // Like the live page, the composer mounts a while after the URL is already the Dot's.
  setTimeout(() => document.body.append(editor, slot, input, send), mountMs);
  // Somebody's unsent draft, and every change of the composer reported to the fixture.
  editor.textContent = draft;
  // Under load the page loses its focus between herder's focus call and its typing: the first text typed back is lost
  // though the typing itself succeeds (1 of 32 runs, 27.12).
  let lose = draft;
  editor.addEventListener("beforeinput", event => { if (lose && event.data === lose) { lose = ""; event.preventDefault(); } });
  // One after another: two reports on the way at once could arrive in the wrong order.
  let reported = Promise.resolve();
  const report = () => { reported = reported.then(() => fetch("/__fixture/dots/editor", { method: "POST", body: JSON.stringify({ text: editor.innerText, attachmentCount: slot.querySelectorAll('.group\\/composer-attachment').length }) })); };
  new MutationObserver(report).observe(editor, { childList: true, characterData: true, subtree: true });
  new MutationObserver(report).observe(slot, { childList: true, subtree: true });
  const drawn = rows => rows.map(row => {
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
    // The room draws a message as markdown: its marks are not in the text of the row (a word in `code`, a list, bold).
    text.innerText = row.text.replace(/\*\*|`/g, "").replace(/^(?:> )?(?:- |#+ |\d+\. )?/gm, "");
    body.append(sender, text);
    // Live 26.12: a row has `content-visibility: auto`, so the browser skips what is off the screen, and the innerText of
    // a skipped row is empty. The own rows are always skipped here.
    if (row.own) article.style.contentVisibility = "hidden";
    article.append(body);
    const reply = document.createElement('button');
    reply.dataset.action = 'reply';
    reply.ariaLabel = 'Reply';
    reply.onclick = () => openTask({root:row.id, title:'Replies'});
    article.append(reply);
    return article;
  });
  main.dataset.role = 'messages-scroll';
  const render = rows => {
    main.replaceChildren(...drawn(rows));
    const root = [...main.children].find(a => a.dataset.messageId.includes('~CalpicoMessage~'));
    if (root) {
      main.onscroll = () => main.prepend(root);
      setTimeout(() => root.remove(), 500);
    }
  };
  let shown = initial;
  send.onclick = async () => {
    const text = editor.innerText.trim();
    if (!text && !pending.length) return;
    const files = pending.map(({file, ready, text}) => ({name: file.name, ready, text}));
    if (!files.some(file => file.name === "retained.txt")) { pending = []; row.replaceChildren(); uploads.remove(); }
    editor.replaceChildren();
    // Like the live page: the own row shows at once under a client UUID, and only takes the room's
    // message id when the server has stored it.
    render(shown = [...shown, { id: crypto.randomUUID(), own: true, text }]);
    const response = await fetch("/__fixture/dots/send", { method: "POST", body: JSON.stringify({ text, files }) });
    const rows = await response.json();
    setTimeout(() => render(shown = rows), ackMs);
  };
  render(initial);

  // The panel of tasks and the task opened beside the room.
  const summary = document.createElement("button"), panel = document.createElement("aside");
  Object.assign(summary, { type: "button", textContent: ru ? "Сводка" : "Summary" });
  summary.setAttribute("aria-label", summary.textContent);
  summary.setAttribute("aria-expanded", "false");
  document.body.append(summary, panel);
  const openTask = async task => {
    if (document.querySelector('[role="dialog"]')) return;
    editor.remove(); send.remove(); slot.remove(); input.remove(); // the page has one composer: the opened task takes it over
    const dialog = document.createElement("div"), close = document.createElement("button"), log = document.createElement("div");
    const words = document.createElement("div"), post = document.createElement("button");
    dialog.setAttribute("role", "dialog");
    dialog.setAttribute("aria-label", task.title);
    // English on pro100, Russian on maha (live, 25.12.2026); the button stands outside the dialog.
    close.setAttribute("aria-label", task.id === twin.id ? (ru ? "Закрыть ответы" : "Close replies") : "Закрыть ветку ответов");
    Object.assign(words, { contentEditable: "true", style: "min-height:20px" });
    words.setAttribute("role", "textbox");
    words.setAttribute("aria-label", ru ? "Сообщение" : "Message");
    Object.assign(post, { type: "button", textContent: sendLabel });
    post.setAttribute("aria-label", sendLabel);
    dialog.append(log, words, post);
    document.body.append(close, dialog);
    close.textContent = "x";
    let closing = false;
    close.onclick = () => {
      if (closing) return;
      closing = true;
      const finish = () => { close.remove(); dialog.remove(); document.body.append(editor, slot, input, send); };
      if (task.id === twin.id) finish(); else setTimeout(finish, 1200);
    };
    const load = async () => {
      // Пэт, pro100: a reply is keyed by the full CalpicoMessage id, absent from
      // Summary. The room also returns replies. Only the page loads this slice.
      if (task.root) {
        log.dataset.role = 'reply-chain-scroll';
        const {items} = await (await fetch('/backend-api/messaging/rooms/' + room + '/messages?limit=20&reply_root_message_id=' + encodeURIComponent(task.root))).json();
        log.replaceChildren(...drawn(items.map(m => ({id:m.id, own:m.account_user_id === initial.find(r=>r.own)?.owner, text:m.content.text}))));
        return;
      }
      const answer = await (await fetch("/backend-api/messaging/rooms/" + room + "/activity/topics/" + task.id + "/messages")).json();
      log.replaceChildren(...drawn(answer.messages.toReversed().map(m => ({ id: m.id, own: m.speaker === "owner", text: m.text }))));
    };
    post.onclick = async () => {
      const text = words.innerText.trim();
      if (!text) return;
      words.replaceChildren();
      await fetch("/__fixture/dots/task", { method: "POST", body: JSON.stringify({ text, topic: task.id, root:task.root }) });
      await load();
    };
    await load();
  };
  let cachedTasks = null, panelClosing = false, panelGeneration = 0;
  summary.onclick = async () => {
    const open = summary.getAttribute("aria-expanded") !== "true";
    if (!open) {
      if (panelClosing) return;
      panelClosing = true;
      ++panelGeneration;
      setTimeout(() => { summary.setAttribute("aria-expanded", "false"); panel.replaceChildren(); panelClosing = false; }, 1200);
      return;
    }
    const generation = ++panelGeneration;
    summary.setAttribute("aria-expanded", "true");
    panel.replaceChildren();
    openTask(twin);
    const drawnRow = task => {
      const row = document.createElement("button");
      row.type = "button";
      row.textContent = task.title;
      row.setAttribute("aria-label", task.title);
      row.dataset.activityTopicId = task.id;
      row.onclick = () => openTask(task);
      return row;
    };
    // A warm panel draws its cached rows before the slow list response arrives.
    const warm = cachedTasks !== null;
    if (warm) panel.replaceChildren(...cachedTasks.map(drawnRow));
    const { data } = await (await fetch("/backend-api/tbo/" + tbo + "/activity/topics?limit=25&include_attachments=true")).json();
    cachedTasks = data;
    if (generation !== panelGeneration || warm) return;
    // The first panel still exercises the "show more" path.
    const more = document.createElement("button");
    more.type = "button";
    more.textContent = "Показать ещё";
    more.onclick = () => more.replaceWith(...data.slice(1).map(drawnRow));
    panel.replaceChildren(drawnRow(data[0]), more);
  };
}

export function createDots(enabled, getAccount, locale = "en") {
  let messages = [];
  for (let n = 1; n <= 19; n++) messages = said(messages, "Fixture history " + n, Date.UTC(2026, 11, 20, 9, n));
  messages = said(messages, "Fixture Dot, are you there?", Date.UTC(2026, 11, 20, 10));
  const sends = [], taskSends = [], historyReads = [], sentFiles = [], seenRoots = new Set();
  const message = (n, speaker, text) => ({ id: DOT_ROOM + "~t" + String(n).padStart(4, "0"), at: Date.UTC(2026, 11, 24, 10, n) / 1000, speaker, text });
  let task = [message(1, "owner", "Please fix it"), message(2, "dot", "On it")];
  let draft = "", editor = null, attachmentCount = 0, omitNext = null, delayedHistoryReads = 0, taskListReads = 0;
  const doc = { id: DOT_TBO, is_primary: true, status: "active", messaging_room_id: DOT_ROOM, owner_account_user_id: DOT_OWNER };
  const rows = () => messages.map(m => ({ id: m.id, owner: DOT_OWNER, own: m.account_user_id === DOT_OWNER, text: m.content.text ?? "" }));
  const page = () => `<!doctype html><html data-theme-account-id="${getAccount()}" data-theme-user-id="fixture-user">
    <meta charset="utf-8"><title>Dot</title><main></main>
    <script>(${installDot})(${JSON.stringify(rows()).replaceAll("<", "\\u003c")}, ${JSON.stringify(draft).replaceAll("<", "\\u003c")}, ${DOT_MOUNT_MS}, ${DOT_ACK_MS}, "${DOT_TBO}", "${DOT_ROOM}", ${JSON.stringify(DOT_TWIN)}, ${JSON.stringify(locale)});</script>`;
  // Answers one fixture request; false when it is not a Dot request.
  async function route(method, path, request, json, response) {
    if (method === "GET" && path === "/backend-api/tbo") return json({ cursor: null, items: enabled ? [doc] : [] }), true;
    if (!enabled) return false;
    if (method === "GET" && path === "/backend-api/tbo/" + DOT_TBO) return json(doc), true;
    if (method === "GET" && path === "/backend-api/messaging/rooms/" + DOT_ROOM + "/messages") {
      const url = new URL(request.url, "https://chatgpt.com");
      const root = url.searchParams.get('reply_root_message_id');
      // Live 29.12 (pro100): the first read of a chain right after its root was posted did not show it yet.
      if (root) {
        const fresh = !seenRoots.has(root); seenRoots.add(root);
        return json({items:fresh ? [] : messages.filter(m=>m.id===root || m.reply_root_message_id===root),prev_cursor:null,next_cursor:null}),true;
      }
      const limit = url.searchParams.has("limit") ? Number(url.searchParams.get("limit")) : 10;
      const before = url.searchParams.get("before");
      const end = before === null ? messages.length : messages.findIndex(message => message.id === before);
      historyReads.push({ before, limit });
      if (!Number.isInteger(limit) || limit < 1 || limit > 20 || end < 0) return json({ error:"invalid history boundary" }, 400), true;
      let items = messages.slice(Math.max(0,end-limit),end);
      if (before === null && omitNext) { items = items.filter(m => m.id !== omitNext); omitNext = null; delayedHistoryReads++; }
      return json({ items,prev_cursor:null,next_cursor:null }), true;
    }
    if (method === "GET" && path === "/backend-api/tbo/" + DOT_TBO + "/activity/topics") {
      if (++taskListReads > 1) await new Promise(done => setTimeout(done, 3000));
      return json({ data: [DOT_TWIN, DOT_TASK], next_cursor: null }), true;
    }
    if (method === "GET" && path === "/backend-api/messaging/rooms/" + DOT_ROOM + "/activity/topics/" + DOT_TOPIC + "/messages") {
      return json({ before: null, messages: task.toReversed() }), true;
    }
    if (method === "GET" && path === "/backend-api/messaging/rooms/" + DOT_ROOM + "/activity/topics/" + DOT_TWIN.id + "/messages") {
      return json({ before: null, messages: [message(99, "dot", "words of the other task")] }), true;
    }
    if (method === "GET" && path === "/dots/" + DOT_TBO) {
      return response.writeHead(200, { "content-type": "text/html; charset=utf-8" }).end(page()), true;
    }
    const body = async () => {
      const chunks = [];
      for await (const chunk of request) chunks.push(chunk);
      return JSON.parse(Buffer.concat(chunks).toString("utf8"));
    };
    if (method === "POST" && path === "/__fixture/dots/editor") { const update = await body(); editor = update.text; attachmentCount = update.attachmentCount; return json({}), true; }
    if (method === "POST" && path === "/__fixture/dots/task") {
      const { text, topic, root } = await body();
      if (root) {
        messages = said(messages,text,Date.now());
        for (const m of messages.slice(-2)) Object.assign(m,{reply_root_message_id:root,reply_to:{message_id:root,message:null}});
        return json({}),true;
      }
      taskSends.push(topic === DOT_TOPIC ? text : "to the other task: " + text);
      task = [...task, message(task.length + 1, "owner", text)];
      return json({}), true;
    }
    if (method === "POST" && path === "/__fixture/dots/send") {
      const { text, files } = await body();
      sends.push(text); sentFiles.push(files);
      // The synthetic provider can store only the caption despite an apparently ready upload.
      const saved = files.filter(file => file.ready && file.name !== "dropped.txt" && file.name !== "retained.txt").map((file,index) => ({
        attachment_id: `fixture-private-attachment-${index}`, type: "file", file_id: `fixture-private-id-${index}`,
        file: {id:`fixture-private-id-${index}`,file_id:`fixture-private-id-${index}`,status:"ROOM_PUBLISHED",
          permission_set:{fixture:"private"},download_url:"https://fixture.invalid/private-file",mime_type:file.name.endsWith(".png")?"image/png":"text/plain",image_metadata:null,name:file.name}
      }));
      messages = said(messages, text, Date.now(), saved);
      if (text === 'Chain root') {
        const root = DOT_ROOM + '~' + 'b'.repeat(32) + '~CalpicoMessage~Sentinel_' + 'c'.repeat(32);
        messages.at(-2).id = root;
        messages.at(-1).reply_root_message_id = root;
        messages.at(-3).reply_root_message_id = root + 'other';
      }
      if (text === "Dot fixture delayed history") omitNext = messages.at(-2).id;
      return json(rows()), true;
    }
    return false;
  }
  // The Dot's own question picker (stand-in shape, see crates/herder/src/adapters/chatgpt/dots/picker.rs): the Dot asks,
  // the person presses an option. Each returns the room id of the message it added.
  const add = (account, content) => {
    const id = DOT_ROOM + "~m" + String(messages.length + 1).padStart(4, "0");
    messages = [...messages, { id, role: "user", account_user_id: account, content: { attachments: [], ...content }, created_at: new Date().toISOString(), deleted_at: null }];
    return id;
  };
  const ask = (question, options) => add(DOT_SELF, { text: question, ask_question: { question, options } });
  // A picker of a shape herder does not know yet: the content as given.
  const askRaw = content => add(DOT_SELF, content);
  const press = (message_id, selected_index) => add(DOT_OWNER, { ask_question_response: { message_id, selected_index } });
  // `draft`: what the composer holds when the Dot page next loads.
  return { route, ask, askRaw, press, draft: text => (draft = text, true), snapshot: () => ({ sends: [...sends], sentFiles: [...sentFiles], savedAttachmentCounts: messages.filter(m => m.account_user_id === DOT_OWNER).map(m => m.content.attachments.length), taskSends: [...taskSends], messages: messages.length, historyReads: [...historyReads], delayedHistoryReads, editor, attachmentCount }) };
}
