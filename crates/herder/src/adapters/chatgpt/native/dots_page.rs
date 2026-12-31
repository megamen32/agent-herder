//! The page side of ChatGPT Dots: a projection that runs inside `chatGptNative` (see `native.js`). It
//! lists the account's Dots, reads one room, or looks at and uses the Dot page; only the values it
//! returns cross the CDP boundary. Every decision over them is made in `chatgpt/dots.rs`.
pub(super) const PAGE: &str = r#"(() => {
// ChatGPT Dots: list the account's Dots, read one room, or look at and use the Dot page. Runs inside
// chatGptNative: only the projection below crosses the CDP boundary. Decisions are made in dots.rs.
async function chatGptDots(request, {get, fail, sameAccount, visible}) {
  // One memo per account scope: an account switch inside the tab never reuses another account's Dots.
  const memos = globalThis[Symbol.for('agent-herder.chatgpt.dots')] ||= new Map();
  if (!memos.has(request.scope)) memos.set(request.scope, {list: null, docs: new Map()});
  const memo = memos.get(request.scope);
  const validTbo = tbo => typeof tbo === 'string' && /^[0-9a-f-]{36,64}~[0-9a-f]{32}$/.test(tbo);
  if (request.op === 'dotList') {
    // The account's Dots change rarely: reuse the list for request.reuseMs (set by herder), none while gated.
    if (!memo.list || !(performance.now() - memo.list.time < request.reuseMs)) {
      if (request.gateDenied) return memo.list?.data ?? {items: []};
      const data = await get('/backend-api/tbo');
      const items = Array.isArray(data?.items) ? data.items.map(({id, is_primary, status}) => ({id, is_primary, status})) : [];
      memo.list = {time: performance.now(), data: {items}};
    }
    return memo.list.data;
  }
  if (!validTbo(request.tbo)) fail('invalid');
  const replies = async (room, root) => {
    if (!root.startsWith(room + '~')) fail('identity');
    const path = '/backend-api/messaging/rooms/' + room + '/messages?limit=20&reply_root_message_id=' + encodeURIComponent(root);
    window[Symbol.for('agent-herder.chatgpt.read-cache')]?.entries.delete(path);
    const page = await get(path);
    if (!await sameAccount()) fail('account');
    if (!Array.isArray(page?.items)) fail('invalid');
    return {...page, items:page.items.filter(m => m?.id === root || m?.reply_root_message_id === root)};
  };
  if (request.op === 'dotRead') {
    let doc = memo.docs.get(request.tbo);
    // Older page-script memos did not keep the document's own native id.
    if (!doc || (request.history && doc.id !== request.tbo)) {
      const data = await get('/backend-api/tbo/' + request.tbo);
      doc = {id: data?.id, messaging_room_id: data?.messaging_room_id, owner_account_user_id: data?.owner_account_user_id};
      if (typeof doc.messaging_room_id !== 'string' || !/^[0-9a-f]{32}$/.test(doc.messaging_room_id)) fail('invalid');
      if (request.history && doc.id !== undefined && doc.id !== request.tbo) fail('identity');
      memo.docs.set(request.tbo, doc);
    }
    if (request.history && request.before !== undefined && doc.id !== request.tbo) fail('identity');
    const path = '/backend-api/messaging/rooms/' + doc.messaging_room_id + '/messages';
    const object = value => value !== null && typeof value === 'object' && !Array.isArray(value);
    // Keep count evidence even without a readable name. Only bounded name and MIME
    // strings may cross CDP; never the provider IDs, addresses, grants or contents.
    const attachmentMetadata = entries => Array.isArray(entries) ? entries.map(entry => {
      if (!object(entry)) return null;
      if (!object(entry.file)) return {};
      const file = {};
      for (const key of ['name','mime_type']) {
        if (typeof entry.file[key] === 'string' && entry.file[key].length <= 255) file[key] = entry.file[key];
      }
      return {file};
    }) : null;
    // A Dot's own question picker and a pressed option: bounded strings and one index only (dots/picker.rs decides).
    const short = (value, limit) => typeof value === 'string' && value.length <= limit ? value : undefined;
    const pickerParts = content => {
      const parts = {};
      // Known stand-in shape: {question, options}. maha-dot names it `user_message.ask_question`, so that place is read
      // too. Any other shape passes on only a text-like field and the field names (dots/picker.rs shows it read-only).
      const ask = content?.ask_question ?? (object(content?.user_message) ? content.user_message.ask_question : undefined);
      if (typeof ask === 'string') parts.ask_question = {question: short(ask, 4096), options: null, fields: []};
      else if (object(ask)) parts.ask_question = {
        question: short(ask.question ?? ask.text ?? ask.prompt ?? ask.title, 4096),
        options: Array.isArray(ask.options) && ask.options.length <= 6 ?
          ask.options.map(o => short(typeof o === 'string' ? o : o?.label, 256) ?? null) : null,
        fields: Object.keys(ask).filter(key => /^[A-Za-z0-9_]{1,64}$/.test(key)).sort().slice(0, 32),
        ...(Number.isInteger(ask.selected_index) ? {selected_index: ask.selected_index} : {})};
      else if (ask != null) parts.ask_question = {question: undefined, options: null, fields: []};
      const answer = content?.ask_question_response;
      if (object(answer)) parts.ask_question_response = {message_id: short(answer.message_id, 4096) ?? null,
        ...(Number.isInteger(answer.selected_index) ? {selected_index: answer.selected_index} : {})};
      return parts;
    };
    if (!request.history) {
      const page = request.replyRoot ? await replies(doc.messaging_room_id, request.replyRoot) : await get(path);
      if (!await sameAccount()) fail('account');
      const items = Array.isArray(page?.items) ? page.items.map(item => ({
        id: item?.id, reply_root_message_id: item?.reply_root_message_id, account_user_id: item?.account_user_id, content: {text: item?.content?.text, ...(item?.deleted_at == null ? pickerParts(item?.content) : {}),
          ...(item?.deleted_at == null && object(item?.content) && Object.hasOwn(item.content, 'attachments') ?
            {attachments: attachmentMetadata(item.content.attachments)} : {})},
        created_at: item?.created_at, deleted_at: item?.deleted_at ?? null,
      })) : null;
      return {tbo: doc, page: {items, prev_cursor: page?.prev_cursor ?? null, next_cursor: page?.next_cursor ?? null}};
    }
    // Observed own-room scroll: `before` is a full native message id, not
    // prev_cursor (the response's cursors can both be null). Rust owns the
    // page/anchor/limit decision; this operation only issues that exact GET.
    if (request.limit !== 20) fail('invalid');
    if (request.before !== undefined && (typeof request.before !== 'string' ||
        request.before.length > 4096 || !/^[0-9a-f]{32}~.+$/.test(request.before))) fail('invalid');
    const query = request.before === undefined ? '?limit=20' : '?before=' + encodeURIComponent(request.before) + '&limit=20';
    // A post-click receipt may be absent from the first saved page; only refresh this exact read.
    if (request.receiptRead === true) window[Symbol.for('agent-herder.chatgpt.read-cache')]?.entries.delete(path + query);
    const page = await get(path + query);
    if (!await sameAccount()) fail('account');
    // Keep only the relevant scalar or an explicit invalid-type marker.
    const scalar = value => value === undefined || value === null || typeof value === 'string' ? value : false;
    const items = Array.isArray(page?.items) && page.items.length <= 1000 ? page.items.map(item => {
      if (!object(item)) return null;
      const row = {id: scalar(item.id), deleted_at: scalar(item.deleted_at ?? null)};
      if (row.deleted_at !== null) return row; // never export deleted content
      row.reply_root_message_id = scalar(item.reply_root_message_id);
      row.account_user_id = scalar(item.account_user_id);
      row.created_at = scalar(item.created_at);
      row.content = null;
      if (object(item.content)) {
        row.content = {};
        if (Object.hasOwn(item.content, 'text')) row.content.text = scalar(item.content.text);
        if (Object.hasOwn(item.content, 'attachments')) {
          row.content.attachments = attachmentMetadata(item.content.attachments);
        }
        Object.assign(row.content, pickerParts(item.content));
      }
      return row;
    }) : null;
    const projection = {items, prev_cursor: scalar(page?.prev_cursor), next_cursor: scalar(page?.next_cursor)};
    for (const key of ['room_id','messaging_room_id','tbo_id','owner_account_user_id']) {
      if (object(page) && Object.hasOwn(page, key)) projection[key] = typeof page[key] === 'string' ? page[key] : null;
    }
    return {tbo: doc, page: projection};
  }
  const onPage = location.pathname === '/dots/' + request.tbo && !location.search && !location.hash;
  if (!onPage) fail('identity');
  // A task of the Dot opens beside the room as a dialog with a transcript and a composer of its own: every operation
  // looks either at the room or, with request.task, only at the opened task.
  const labelled = (...labels) => Array.from(document.querySelectorAll('button[aria-label]')).filter(button => labels.includes(button.getAttribute('aria-label')));
  const closer = () => labelled('Close replies', 'Закрыть ветку ответов', 'Закрыть ответы')[0];
  // Told by what it holds, not by the name of its close button: that differs between languages, and a task that is not
  // seen open would take a message meant for the room.
  const chain = () => document.querySelectorAll('[data-role="reply-chain-scroll"]')[0];
  const rootOf = log => log?.querySelector('article[data-message-id]')?.dataset.messageId;
  const opened = () => chain()?.closest('[role="dialog"]') || Array.from(document.querySelectorAll('[role="dialog"][aria-label]'))
    .find(dialog => dialog.querySelector('article.message-row, [contenteditable="true"][role="textbox"]'));
  const wanted = element => {
    if (request.root) return !!closer() && rootOf(chain()) === request.root &&
      (element.matches('article') ? chain().contains(element) : chain().closest('[role="dialog"]')?.contains(element));
    const task = opened();
    return request.task ? !!task?.contains(element) : !task && !closer();
  };
  // One operation ends well before the 20 s its caller waits for it (what it opened is closed after that).
  const last = performance.now() + 14000;
  const until = async (test, ms, end = Math.min(performance.now() + ms, last)) => {
    for (; performance.now() < end; await new Promise(next => setTimeout(next, 100))) {
      const found = test();
      if (found) return found;
    }
    return test();
  };
  const closeTask = async () => { closer()?.click(); return !!await until(() => !closer() && !opened(), 3000); };
  // The browser skips the rows off the screen (`content-visibility: auto`), and a skipped row has no innerText.
  const words = element => (element?.innerText || element?.textContent || '').trim();
  const rows = () => Array.from(document.querySelectorAll('article.message-row[data-message-id]')).filter(wanted).map(row => ({
    id: row.getAttribute('data-message-id'), own: row.classList.contains('self'),
    // The body also holds a screen-reader sender heading ("You"); the words are in .message-text.
    text: words(row.querySelector('.message-text') ?? row.querySelector('.message-body')),
  }));
  const editors = () => Array.from(document.querySelectorAll('[contenteditable="true"][role="textbox"]')).filter(visible).filter(wanted);
  const sends = () => Array.from(document.querySelectorAll('button[aria-label="Send"],button[aria-label="Отправить"]')).filter(visible).filter(wanted);
  if (request.op === 'dotTaskClose') return {closed: await closeTask()};
  if (request.op === 'dotTasks' && request.topic?.includes('~CalpicoMessage~')) {
    if (!await closeTask()) return {task:null};
    const root = request.topic;
    const articles = () => Array.from(document.querySelectorAll('article[data-message-id]'));
    const direct = () => articles().find(row => row.dataset.messageId === root)?.querySelector('button[data-action="reply"]');
    let button = direct();
    if (!button) {
      // Пэт: later replies have an Open activity button; scrolling to the top loads another before page.
      const scroll = await until(() => document.querySelector('[data-role="messages-scroll"]'), 3000);
      if (!scroll) return {task:null};
      const room = memo.docs.get(request.tbo)?.messaging_room_id ?? (await get('/backend-api/tbo/' + request.tbo))?.messaging_room_id;
      const ids = new Set((await replies(room, root)).items.map(m => m.id));
      const find = () => direct() || articles().find(row => ids.has(row.dataset.messageId) && row.querySelector('button.reply-chain-reference'))?.querySelector('button.reply-chain-reference');
      const end = Math.min(last - 3000, performance.now() + 7000);
      while (!(button = find()) && performance.now() < end) {
        const first = articles()[0]?.dataset.messageId;
        scroll.scrollTop = 0;
        scroll.dispatchEvent(new Event('scroll'));
        if (!await until(() => find() || articles()[0]?.dataset.messageId !== first, 0, Math.min(end, performance.now()+2000))) break;
      }
    }
    if (!button) return {task:null};
    button.click();
    request.task = true;
    request.root = root;
    const ready = await until(() => editors().length === 1 && rows()[0]?.id === root, 5000);
    const task = ready ? {rows:rows()} : null;
    if (!ready || !request.keep) await closeTask();
    return {task};
  }
  if (request.op === 'dotTasks') {
    // The page loads the tasks itself when its Summary panel opens, and a task's transcript when the task is opened
    // there: open them, look at the answers it gets, and close them again. No request of ours.
    const summary = () => labelled('Summary', 'Сводка').find(button => button.hasAttribute('aria-expanded'));
    const shown = () => summary()?.getAttribute('aria-expanded') === 'true';
    const timingMs = {};
    let marked = performance.now();
    const mark = name => { const now = performance.now(); timingMs[name] = Math.min(14000, Math.max(0, Math.round(now - marked))); marked = now; };
    const hasSummary = await until(summary, 10000);
    mark('summary');
    if (!hasSummary) return {tasks: null, reason: 'no_summary', timingMs};
    const moreTasks = row => {
      let panel = row?.parentElement;
      const found = () => Array.from(panel.querySelectorAll('button:not([aria-label])')).find(button => ['Показать ещё', 'Show more'].includes(button.innerText.trim()));
      while (panel && panel !== document.body && !found()) panel = panel.parentElement;
      return panel ? found() : null;
    };
    const list = '/backend-api/tbo/' + request.tbo + '/activity/topics', tasks = new Map(), transcripts = new Map();
    const fastRead = !!request.topic && !request.keep;
    let pending = 0, topicPending = 0, listed = false, listReads = 0, tasksComplete = false, watching = true, refused = null;
    const take = (path, body, unfiltered) => {
      if (path === list) {
        listed = true;
        tasksComplete = listReads === 1 && unfiltered && body?.next_cursor === null
          && Array.isArray(body.data) && body.data.every(row => typeof row?.id === 'string')
          && new Set(body.data.map(row => row.id)).size === body.data.length;
        for (const row of Array.isArray(body?.data) ? body.data : []) if (typeof row?.id === 'string') tasks.set(row.id, {
          id: row.id, title: row.title, description: typeof row.description === 'string' ? row.description.slice(0, 2000) : null,
          status: row.status, last_activity_at: row.last_activity_at,
        });
      } else if (Array.isArray(body?.messages)) transcripts.set(path.split('/').at(-2), {
        messages: body.messages.map(({id, at, speaker, text}) => ({id, at, speaker, text})), more: !!body.before,
      });
    };
    const native = window.fetch;
    const observed = function fetch(input) {
      const answer = native.apply(this, arguments);
      try {
        const url = new URL(typeof input === 'string' ? input : input?.url ?? String(input), location.href), {pathname} = url;
        if (watching && (pathname === list || /^\/backend-api\/messaging\/rooms\/[^/]+\/activity\/topics\/[^/]+\/messages$/.test(pathname))) {
          pending++;
          const ownTranscript = pathname !== list && pathname.split('/').at(-2) === request.topic;
          if (ownTranscript) topicPending++;
          if (pathname === list) listReads++;
          answer.then(async response => {
            if (response.ok) return take(pathname, await response.clone().json(), Array.from(url.searchParams.keys()).every(key => key === 'limit' || key === 'include_attachments'));
            if (refused?.status !== 429) refused = {status: response.status, retryAfter: response.headers.get('Retry-After')?.slice(0, 128)};
          }).catch(() => {}).finally(() => { pending--; if (ownTranscript) topicPending--; });
        }
      } catch {}
      return answer;
    };
    window.fetch = observed;
    const wasShown = shown(), wasOpen = !!opened();
    let task = null;
    try {
      if (wasShown) { summary().click(); await until(() => !shown(), 2000); }
      mark('panelCloseBefore');
      summary().click();
      const shownRows = () => Array.from(document.querySelectorAll('[data-activity-topic-id]'));
      // An individual task can open from cached rows. A list read still needs
      // the site's answer: the rendered rows never prove a complete inventory.
      const wantedRow = () => shownRows().find(row => row.getAttribute('data-activity-topic-id') === request.topic);
      await until(() => (fastRead && shown() && wantedRow())
        || ((listed || refused || (request.topic && shown() && shownRows().length)) && !pending), 6000);
      mark('list');
      if (request.topic) {
        // The panel shows the first tasks of a section; the others come by its "show more" and by scrolling to the end.
        // If cached rows and Show more already exist, waiting for a hidden
        // row cannot reveal it. Keep the original wait for a fresh list.
        let row = wantedRow();
        const more = row ? null : moreTasks(shownRows()[0]);
        if (!row && (listed || pending || !more || more.disabled || !visible(more))) row = await until(wantedRow, 2000);
        while (!row && shownRows().length) {
          const count = shownRows().length;
          moreTasks(shownRows()[0])?.click();
          shownRows().at(-1).scrollIntoView();
          if (!await until(() => shownRows().length > count, 3000)) break;
          row = wantedRow();
        }
        mark('row');
        // Another task may stand open, even one of the same title: only a dialog that opens after it is closed is this one.
        const cleared = await closeTask();
        mark('oldTaskClose');
        if (cleared) row?.click();
        const title = row?.getAttribute('aria-label');
        const mine = () => cleared && row && opened()?.getAttribute('aria-label') === title;
        const openedMine = await until(mine, 4000);
        mark('taskOpen');
        if (openedMine) {
          // The page may still have the transcript from the last time and not load it again: then it is what it shows.
          await until(() => transcripts.has(request.topic) || opened()?.querySelector('article.message-row'), 5000);
          mark('rows');
          await until(() => fastRead
            ? transcripts.has(request.topic) || (!topicPending && opened()?.querySelector('article.message-row'))
            : !pending, 2000);
          mark('drain');
          request.task = true;
          task = transcripts.get(request.topic) ?? {rows: rows()};
        }
      }
    } finally {
      watching = false;
      if (window.fetch === observed) window.fetch = native;
      // Only a completed topic read can leave its asynchronous close to the page;
      // the next send still explicitly waits for the task to be closed before typing.
      const closeWithoutWaiting = fastRead && !!task;
      if (shown()) { summary().click(); if (!closeWithoutWaiting) await until(() => !shown(), 2000); }
      mark('panelClose');
      if ((request.topic || !wasOpen) && !(request.keep && task)) {
        if (closeWithoutWaiting) closer()?.click(); else await closeTask();
      }
      mark('taskClose');
    }
    // What the site refused the page is told like a refusal of our own request: the profile cools down after a 429.
    if (refused && !task && (request.topic || !listed || refused.status === 429)) {
      try { fail('provider'); } catch (error) { throw Object.assign(error, refused); }
    }
    return {tasks: listed ? Array.from(tasks.values()) : null, tasksComplete: tasksComplete && listReads === 1 && !pending && !refused, task, timingMs};
  }
  // Scope is the room composer, never a placed task. A cleared input is not a completed upload.
  const slots = () => Array.from(document.querySelectorAll('[data-composer-attachments]')).filter(wanted);
  const slot = () => slots().length === 1 ? slots()[0] : null;
  const chips = () => Array.from(slot()?.querySelectorAll('.group\\/composer-attachment') ?? []);
  const chipName = chip => chip.querySelector('span.truncate')?.textContent ?? chip.querySelector('img[alt]')?.getAttribute('alt');
  const sameNames = (a, b) => a.length === b.length && [...a].sort().every((name, i) => name === [...b].sort()[i]);
  const owner = () => memo.upload?.ticket === request.ticket ? memo.upload : null;
  const ready = upload => !!upload && upload.state === 'captured' && slot() === upload.slot && !slot().querySelector('[data-loading-indicator],[role="progressbar"]') && sameNames(chips().map(chipName), upload.names) && chips().every(chip => upload.seen.has(chip));
  if (request.op === 'dotPicker') {
    const inputs = Array.from(document.querySelectorAll('input[type="file"]'));
    if (request.task || opened() || !slot() || slot().children.length || inputs.length !== 1 || inputs[0].disabled || !inputs[0].multiple || memo.upload) return null;
    const input = inputs[0], upload = {ticket: request.ticket, slot: slot(), names: request.names, state: 'waiting', seen: new Set(), input};
    const observe = () => {
      if (upload.state !== 'captured') return;
      const current = chips();
      if ([...upload.seen].some(chip => !current.includes(chip)) || current.length > upload.names.length || current.some(chip => !upload.names.includes(chipName(chip)))) { upload.state = 'changed'; return; }
      for (const chip of current) upload.seen.add(chip);
    };
    upload.change = () => { upload.state = upload.state === 'waiting' && sameNames(Array.from(input.files, f => f.name), upload.names) ? 'captured' : 'changed'; };
    input.addEventListener('change', upload.change, true);
    upload.observer = new MutationObserver(observe);
    upload.observer.observe(upload.slot, {subtree:true, childList:true});
    memo.upload = upload; input.setAttribute('data-herder-dot-upload', request.ticket);
    return '[data-herder-dot-upload="' + request.ticket + '"]';
  }
  if (request.op === 'dotUploadReady') return !!ready(owner());
  if (request.op === 'dotUploadRelease') {
    const upload = owner();
    if (!upload) return false;
    upload.observer.disconnect(); upload.input.removeEventListener('change', upload.change, true);
    upload.input.removeAttribute('data-herder-dot-upload'); delete memo.upload;
    // Remove only tracked chips of this batch and never touch an ambiguous replacement or a pre-existing draft.
    if (request.cleanup && upload.state === 'captured' && slot() === upload.slot && chips().every(chip => upload.seen.has(chip) && upload.names.includes(chipName(chip)))) {
      for (const chip of chips()) {
        const name = chipName(chip);
        const buttons = Array.from(chip.querySelectorAll('button')).filter(button => {
          const label = button.getAttribute('aria-label');
          return !!name && !!label && label !== name && label.includes(name);
        });
        if (buttons.length === 1) buttons[0].click();
      }
    }
    return true;
  }
  if (request.op === 'dotRows') return {rows: rows(), attachmentSlotEmpty: !!slot() && !slot().children.length};
  if (request.op === 'dotComposer') {
    const editor = editors();
    return {rows: rows().map(row => row.id), editors: editor.length, text: editor.length === 1 ? editor[0].innerText : null, foreignAttachments: !request.task && !!slot()?.children.length};
  }
  if (request.op === 'dotFill') {
    // The direct CDP transport has no Input.insertText step: type through the editing API.
    const editor = editors();
    if (editor.length !== 1) fail('preflight', 'editor_unavailable');
    editor[0].focus();
    document.execCommand('insertText', false, request.text);
    return {typed: true};
  }
  if (request.op === 'dotClear') {
    const editor = editors();
    if (editor.length !== 1 || (editor[0].innerText || '').trim() !== String(request.text).trim()) return {cleared: false};
    editor[0].focus();
    document.execCommand('selectAll', false);
    document.execCommand('delete', false);
    if ((editor[0].innerText || '').trim()) editor[0].replaceChildren();
    return {cleared: !(editor[0].innerText || '').trim()};
  }
  if (request.op === 'dotClick') {
    const editor = editors(), send = sends();
    if (editor.length !== 1 || send.length !== 1) fail('preflight', 'composer');
    const squash = text => text.split(/\s+/).filter(Boolean).join(' ');
    const wanted = squash(request.text);
    let actual = squash(editor[0].innerText || '');
    // A focused contenteditable can lose an otherwise successful first insert under load.
    // Retry only from an empty editor: a non-empty value may be somebody's draft and must not be overwritten.
    if (actual !== wanted) {
      if (actual) return {clicked: false, reason: 'text'};
      editor[0].focus();
      document.execCommand('insertText', false, request.text);
      actual = squash(editor[0].innerText || '');
      if (actual !== wanted) return {clicked: false, reason: 'text'};
    }
    if (!request.task && (request.ticket ? !ready(owner()) : !!slot()?.children.length)) return {clicked:false, reason:'attachments'};
    if (send[0].disabled || send[0].getAttribute('aria-disabled') === 'true') return {clicked: false, reason: 'disabled'};
    send[0].click();
    // The pages of the room read before this send do not hold it: the next read asks again.
    window[Symbol.for('agent-herder.chatgpt.read-cache')]?.entries.clear();
    return {clicked: true};
  }
  fail('invalid');
}
return chatGptDots;
})()"#;
