(() => {
function contiguousTailStart(messages) {
  let contiguous = 0;
  for (const item of [...messages].reverse()) {
    if (item.order !== contiguous) break;
    contiguous++;
  }
  return contiguous ? messages[messages.length - contiguous].message.id : null;
}
// The latest messages of the page, as they stand on it. What they mean is decided by `page_prompts` in Rust. An aid:
// a page that cannot be looked at does not fail the read.
function pageNodes() {
  const nodes = document.querySelectorAll?.('main [data-accepted-prompt-id], main [data-message-author-role], main [data-dil-message-id]');
  let room = 300000;
  return Array.from(nodes ?? []).slice(-400).reverse().map(node => {
    const accepted = node.getAttribute('data-accepted-prompt-id'), role = node.getAttribute('data-message-author-role');
    const bubble = accepted || role === 'user' ? node.querySelector?.('[data-user-message-bubble]') ?? node : null;
    return {accepted, role, id: node.getAttribute('data-message-id'), response: node.getAttribute('data-dil-message-id'),
      ...(bubble && {text: (bubble.innerText ?? '').slice(0, 65537), buttons: Array.from(bubble.querySelectorAll?.('button') ?? []).slice(-4).map(button => (button.innerText ?? '').slice(0, 200))})};
  }).filter(node => (room -= JSON.stringify(node).length) >= 0).reverse();
}
// Pure: the text of a drawn message without the labels of the buttons at its end (a long prompt is folded under one).
function drawnText(node) {
  const labels = Array.from(node.querySelectorAll?.('button') ?? []).map(button => (button.innerText ?? '').trim()).filter(Boolean);
  return labels.reverse().reduce((text, label) => text.endsWith(label) ? text.slice(0, -label.length).trim() : text, (node.innerText ?? '').trim());
}
async function readChatGpt(request, {list, activity, conversation, newestFirst, messageText, validId, publicMessage, readFailedBoundary, filesOf, sameAccount, fail, exact, surface}) {
  const pageBusy = () => { try { return exact(request.id) && surface().busy; } catch { return false; } }; // An aid: no word of it, no change.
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
  const messages = [], merged = [];
  const bytes = new TextEncoder();
  const budget = 512 * 1024;
  const latestRoles = new Set();
  let used = 2;
  // Reserve the latest visible user and assistant messages, even if a large
  // older entry would otherwise consume the budget before reaching them.
  const older = [];
  let count = 0, traversed = 0;
  // A turn with tools has final messages with `end_turn: true` BEFORE its tool calls (live 24.12, the answer of the first
  // step). A tool call or its result after such a message in the same turn means the turn goes on: its `end_turn` is not the end.
  let toolsAfter = false;
  // The answer that ends the turn, until the walk reaches the turn's prompt: `tools` says whether the turn called any tool. It stays
  // unset where the data do not say it: a reasoning model hides its calls in its thoughts, and a walk cut short saw only a part.
  // `functions.exec` is the model's own runner around its calls: alone it only looked at the list of its tools (live 26.12).
  let ends = null, hidden = false, called = false;
  for (const m of data ? newestFirst(data) : []) {
    traversed++;
    const role = m?.author?.role;
    if (m?.content?.content_type === 'thoughts') hidden = true;
    if (role === 'user') {
      if (ends && (called || !hidden)) ends.tools = called;
      toolsAfter = hidden = called = false, ends = null;
    }
    if (!publicMessage(m)) {
      const tool = role === 'tool' ? m.author.name ?? 'tool' : role === 'assistant' && m.recipient !== 'all' ? m.recipient : null;
      if (typeof tool === 'string') toolsAfter = true, called ||= !tool.startsWith('functions.');
      continue;
    }
    const raw = messageText(m);
    const text = typeof raw === 'string' ? raw.trim() : '';
    const attachments = filesOf(m).map(({id, name, mime_type, image}) => ({id, name, mime_type, ...(image && {image})}));
    if (!text && !attachments.length) continue;
    const message = {id: m.id, role, text, attachments, create_time: Number.isFinite(m.create_time) ? m.create_time : null,
      model: typeof m.metadata?.model_slug === 'string' ? m.metadata.model_slug : null};
    if (typeof m.channel === 'string') message.phase = m.channel;
    if (typeof m.status === 'string') message.completionStatus = m.status;
    if (typeof m.end_turn === 'boolean') message.endTurn = m.end_turn && !(toolsAfter && role === 'assistant');
    if (message.endTurn && role === 'assistant') ends ??= message;
    // The site joins the final messages of a finished turn into one with a new id and names the parts (live 24.12).
    if (Array.isArray(m.metadata?.source_message_ids)) merged.push({id: m.id, sources: m.metadata.source_message_ids.filter(validId).slice(0, 64)});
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
      const text = input ? drawnText(n) : n.innerText?.trim();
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
    // The page's data end at the prompt (a turn whose stream was cut: its data have no text of the answer, live 24.12) and the page
    // shows a finished answer after it: the text of the answer as drawn. Only the text, no claim about the end of the turn
    // (`endTurn` unset): the end is told by the stream or the socket. Never while the page shows a stop button.
    let busy = false; try { busy = surface().busy; } catch {}
    if (!extra.length && last && messages.at(-1)?.message.id === last && anchor >= 0 && !busy) {
      const answers = nodes.slice(anchor + 1).filter(n => n.matches('[data-response-body]') && n.closest('[data-final-response]'));
      const shown = answers.at(-1);
      const answer = shown?.querySelector('[data-dil-message-id]')?.getAttribute('data-dil-message-id');
      const text = shown?.innerText?.trim();
      if (text && validId(answer) && !known.has(answer)) {
        const row = {id:answer, role:'assistant', text, attachments:[], phase:'final'};
        used += bytes.encode(JSON.stringify(row)).length + 1;
        if (used <= budget) extra.push(row);
      }
    }
    if (extra.length) {
      if (!exact(id) || !await sameAccount()) fail('account');
      return {id, messages:messages.map(item=>item.message).concat(extra), page_busy:pageBusy(), ...(merged.length && {merged}), omitted:true, contiguous_tail_start:null};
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
  let page_nodes = [];
  if (!request.watchdogCacheOnly && exact(id)) try { page_nodes = pageNodes(); } catch {}
  if (!await sameAccount()) fail('account');
  return {id, messages: messages.map(item => item.message), page_busy: pageBusy(), ...(page_nodes.length && {page_nodes}), ...(merged.length && {merged}), omitted: count === 180 || messages.length !== count || traversed === 1024,
    contiguous_tail_start: contiguousTailStart(messages), ...(watchdog_nodes && {watchdog_nodes})};
}
return readChatGpt;
})()
