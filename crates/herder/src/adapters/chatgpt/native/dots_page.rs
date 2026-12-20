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
  if (request.op === 'dotRead') {
    let doc = memo.docs.get(request.tbo);
    if (!doc) {
      const data = await get('/backend-api/tbo/' + request.tbo);
      doc = {messaging_room_id: data?.messaging_room_id, owner_account_user_id: data?.owner_account_user_id};
      if (typeof doc.messaging_room_id !== 'string' || !/^[0-9a-f]{32}$/.test(doc.messaging_room_id)) fail('invalid');
      memo.docs.set(request.tbo, doc);
    }
    const page = await get('/backend-api/messaging/rooms/' + doc.messaging_room_id + '/messages');
    if (!await sameAccount()) fail('account');
    const items = Array.isArray(page?.items) ? page.items.map(item => ({
      id: item?.id, account_user_id: item?.account_user_id, content: {text: item?.content?.text},
      created_at: item?.created_at, deleted_at: item?.deleted_at ?? null,
    })) : null;
    return {tbo: doc, page: {items, prev_cursor: page?.prev_cursor ?? null, next_cursor: page?.next_cursor ?? null}};
  }
  const onPage = location.pathname === '/dots/' + request.tbo && !location.search && !location.hash;
  if (!onPage) fail('identity');
  const rows = () => Array.from(document.querySelectorAll('article.message-row[data-message-id]')).map(row => ({
    id: row.getAttribute('data-message-id'), own: row.classList.contains('self'),
    // The body also holds a screen-reader sender heading ("You"); the words are in .message-text.
    text: ((row.querySelector('.message-text') ?? row.querySelector('.message-body'))?.innerText ?? '').trim(),
  }));
  const editors = () => Array.from(document.querySelectorAll('[contenteditable="true"][role="textbox"]')).filter(visible);
  const sends = () => Array.from(document.querySelectorAll('button[aria-label="Send"],button[aria-label="Отправить"]')).filter(visible);
  if (request.op === 'dotRows') return {rows: rows()};
  if (request.op === 'dotComposer') {
    const editor = editors();
    return {rows: rows().map(row => row.id), editors: editor.length, text: editor.length === 1 ? editor[0].innerText : null};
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
    if (squash(editor[0].innerText || '') !== squash(request.text)) return {clicked: false, reason: 'text'};
    if (send[0].disabled || send[0].getAttribute('aria-disabled') === 'true') return {clicked: false, reason: 'disabled'};
    send[0].click();
    return {clicked: true};
  }
  fail('invalid');
}
return chatGptDots;
})()"#;
