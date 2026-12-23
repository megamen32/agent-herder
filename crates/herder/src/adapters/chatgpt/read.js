(() => {
function contiguousTailStart(messages) {
  let contiguous = 0;
  for (const item of [...messages].reverse()) {
    if (item.order !== contiguous) break;
    contiguous++;
  }
  return contiguous ? messages[messages.length - contiguous].message.id : null;
}
// Whether the newest assistant message of the data says that its answer ended.
function answerEnded(data) {
  const nodes = Object.values(data?.mapping ?? {}).map(node => node?.message).filter(m => m?.author?.role === 'assistant' && m?.content);
  if (!nodes.length) return false;
  const newest = nodes.reduce((a, b) => ((b.create_time ?? 0) >= (a.create_time ?? 0) ? b : a));
  return newest.end_turn === true || newest.status === 'finished_successfully';
}
async function readChatGpt(request, {list, activity, conversation, newestFirst, messageText, validId, publicMessage, readFailedBoundary, filesOf, sameAccount, fail, exact}) {
  if (request.op === 'list') {
    const ids = new Set();
    const size = Math.min(100, request.limit);
    for (let page = 0; ids.size < request.limit && page < 10; ++page) {
      const offset = page * size;
      const {items, total} = await list(offset, size);
      for (const row of items) {
        if (validId(row?.id) && !row.is_archived && !row.is_temporary_chat) ids.add(row.id);
        if (ids.size === request.limit) break;
      }
      if (items.length < size || (Number.isInteger(total) && offset + size >= total)) break;
    }
    return [...ids];
  }
  const id = request.id;
  if (request.op === 'activity') {
    return {id, activity: await activity(id)};
  }
  if (request.op === 'recovery') {
    const result = await readFailedBoundary(id);
    if (!result) return null;
    if (!await sameAccount()) fail('account');
    return result;
  }
  if (request.op !== 'read') fail('invalid');
  let data;
  try { data = await conversation(id, 60, true); }
  catch (error) {
    if (!request.watchdogCacheOnly || error.message !== 'cache_miss') throw error;
  }
  // A mounted conversation may keep query data for hours while the page streams newer turns. Prompts
  // on the page that the data lacks prove it stale: read the live conversation once (fail open).
  if (data && request.displayOnly && request.cachePolicy?.mounted && !request.gateDenied && exact(id)) {
    const known = new Set(Object.values(data.mapping ?? {}).map(node => node?.message?.id));
    const ahead = Array.from(document.querySelectorAll('main [data-accepted-prompt-id]'))
      .some(node => !known.has(node.getAttribute('data-accepted-prompt-id')));
    if (ahead) data = await conversation(id, 60, true, true).catch(() => data);
  }
  // The page's own stream said `done`, but a tab that streamed the turn keeps a cache without its end: one live read
  // of the conversation (the runner asks once per `done`) carries `end_turn`. Fail open: the cache stays on failure.
  if (data && Number.isFinite(request.refreshAfter) && !answerEnded(data)) {
    data = await conversation(id, 60, true, true).catch(() => data);
  }
  const messages = [];
  const bytes = new TextEncoder();
  const budget = 512 * 1024;
  const latestRoles = new Set();
  let used = 2;
  // Reserve the latest visible user and assistant messages, even if a large
  // older entry would otherwise consume the budget before reaching them.
  const older = [];
  let count = 0, traversed = 0;
  for (const m of data ? newestFirst(data) : []) {
    traversed++;
    const role = m?.author?.role;
    if (!publicMessage(m)) continue;
    const raw = messageText(m);
    const text = typeof raw === 'string' ? raw.trim() : '';
    const attachments = filesOf(m).map(({id, name, mime_type, image}) => ({id, name, mime_type, ...(image && {image})}));
    if (!text && !attachments.length) continue;
    const message = {id: m.id, role, text, attachments, create_time: Number.isFinite(m.create_time) ? m.create_time : null,
      model: typeof m.metadata?.model_slug === 'string' ? m.metadata.model_slug : null};
    if (typeof m.channel === 'string') message.phase = m.channel;
    if (typeof m.status === 'string') message.completionStatus = m.status;
    if (typeof m.end_turn === 'boolean') message.endTurn = m.end_turn;
    const size = message.text.length > budget ? budget + 1 : bytes.encode(JSON.stringify(message)).length + 1;
    const item = {message, size, order: count++};
    if (!latestRoles.has(role)) {
      latestRoles.add(role);
      used += size;
      if (used > budget) fail('context_too_large');
      messages.push(item);
    } else {
      older.push(item);
    }
    if (count === 180) break;
  }
  for (const item of older) {
    if (used + item.size > budget) break;
    used += item.size;
    messages.push(item);
  }
  messages.sort((a, b) => b.order - a.order);
  // The mounted query can stop at the first turn. Only extend display history
  // after its last known prompt; DOM rows cannot prove cursor continuity.
  if (request.displayOnly && request.gateDenied && request.cachePolicy?.mounted && exact(id)) {
    const nodes = Array.from(document.querySelectorAll('main [data-accepted-prompt-id], main [data-response-body]'));
    const last = messages.findLast(item => item.message.role === 'user')?.message.id;
    const anchor = last && nodes.findLastIndex(n => n.getAttribute('data-accepted-prompt-id') === last);
    const known = new Set(messages.map(item => item.message.id));
    let prompt;
    const extra = [];
    for (const n of anchor >= 0 ? nodes.slice(anchor + 1) : []) {
      const input = n.getAttribute('data-accepted-prompt-id');
      const text = n.innerText?.trim();
      if (input) {
        if (prompt || !text || !validId(input) || known.has(input)) break;
        prompt = {id:input, role:'user', text, attachments:[]};
        known.add(input);
      } else if (prompt && n.matches('[data-response-body]') && n.closest('[data-final-response]')) {
        const answer = n.querySelector('[data-dil-message-id]')?.getAttribute('data-dil-message-id');
        if (!text || !validId(answer) || known.has(answer)) break;
        // No end-of-turn evidence from the DOM: a hidden tab shows no stop button while the turn runs and its DOM lags by a minute (live 23.12).
        const pair = [prompt, {id:answer, role:'assistant', text, attachments:[]}];
        used += bytes.encode(JSON.stringify(pair)).length + 1;
        if (used > budget) break;
        extra.push(...pair);
        known.add(answer);
        prompt = null;
      }
    }
    if (extra.length) {
      if (!exact(id) || !await sameAccount()) fail('account');
      return {id, messages:messages.map(item=>item.message).concat(extra), omitted:true, contiguous_tail_start:null};
    }
  }
  let watchdog_nodes;
  if (request.watchdogCacheOnly) {
    if (!exact(id)) fail('identity');
    const nodes = Array.from(document.querySelectorAll('main [data-message-author-role], main [data-accepted-prompt-id], main [data-response-body]'));
    watchdog_nodes = [];
    let remaining = budget;
    // Walk back only to the latest prompt: the turn it opened is all the watchdog binds. A long
    // tool-using turn has far more than 32 nodes, and one large answer used to stop the walk
    // before the prompt, which read as a blind page for the whole turn. Over-budget text is
    // cut to its tail (the part that grows) instead of dropping the prompt.
    for (const node of nodes.slice(-400).reverse()) {
      const role = node.getAttribute('data-message-author-role');
      const response = !!node.matches?.('[data-response-body]');
      const accepted = node.getAttribute('data-accepted-prompt-id');
      const full = role === 'assistant' || response ? node.innerText?.trim() ?? '' : '';
      const text = bytes.encode(full).length > Math.max(remaining, 0) ? full.slice(-(Math.max(remaining, 0) >> 2)) : full;
      remaining -= bytes.encode(text).length;
      watchdog_nodes.unshift({role, response, text, accepted, id:node.getAttribute('data-message-id')});
      if (role === 'user' || accepted) break;
    }
  }
  if (!await sameAccount()) fail('account');
  return {id, messages: messages.map(item => item.message), omitted: count === 180 || messages.length !== count || traversed === 1024,
    contiguous_tail_start: contiguousTailStart(messages), ...(watchdog_nodes && {watchdog_nodes})};
}
return readChatGpt;
})()
