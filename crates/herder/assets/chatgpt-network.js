// bezbrowser page script for ChatGPT. Save it with world:"MAIN", runAt:"document_start" and
// scope:{leaseId} (see docs/PAGE-SCRIPTS.md). It watches the page's own
// POST /backend-api/conversation (or /backend-api/f/conversation) response and emits:
//   conversation {conversationId, startedAt}        as soon as the stream names the chat
//   done         {conversationId, reason, ...}      once per answer, when it has ended
//   stream_end   {conversationId, reason:"aborted"} the page cut its own stream; done follows
//   prompt       {conversationId, messageId, part, parts, text}   the prompt of the turn with the id the page gave it
//   answer       {conversationId, messageId, channel, status, endTurn, complete, part, parts, text}
//                                                    the assistant's final-channel text built from the stream's delta
//                                                    patches, in chunks of at most CHUNK characters, once per stream end
//                                                    (unconfirmed:true when the request failed: the site may not have it)
//   error        {status} | {message}               when the request fails
//   chats        {chats: [{id, title, at, origin} | {dot, title, primary}]}   what a list the page loaded for itself (or got in its HTML) names
//                                                    (the sidebar and the account's Dots): a part of the account, never all of it
// Live ChatGPT (checked 19.12.2026) aborts its own SSE body before the answer is over and
// announces the end of the turn as "conversation-turn-complete" on the user WebSocket it opened
// at page load. So done comes from the first of: [DONE] / message_stream_complete / a normal end
// of the stream (reason done | message_stream_complete | stream_end), or that WebSocket message
// for a chat this tab started (reason turn_complete). If the stream was aborted and no socket
// message arrives within 15 s, done still fires with reason aborted and uncertain:true (fail open).
// A request that failed without a response ("Failed to fetch") may still have reached the site, which then answers the chat
// (live 24.12): a turn of a known chat is reported like one whose stream was cut, and herder asks the page how it ended.
// It never makes a request of its own: it reads clones of what the page itself receives.
(() => {
  const root = globalThis;
  if (root.__bezbrowserChatgptNetwork) return;
  Object.defineProperty(root, '__bezbrowserChatgptNetwork', { value: true });
  // The proof that the script runs in THIS document: a tab without it is a tab without interception.
  // `@@VERSION@@` is replaced by the runner with the hash of this file: a document that runs another version says so.
  bezbrowser.emit('ready', { href: location.href, at: Date.now(), version: '@@VERSION@@' });

  const PATH = /^\/backend-api\/(?:f\/)?conversation\/?$/;
  const ID = /"conversation_id"\s*:\s*"([^"\\]+)"/;
  const RANK = { stream_end: 0, message_stream_complete: 1, done: 2 };
  const ABORT_GRACE_MS = Number(root.__bezbrowserChatgptNetworkAbortGraceMs) || 15000;
  // While the page's user WebSocket is open the end of a turn whose stream was cut still comes on it (live 24.12: the stream died
  // after 4 s, the turn ended 50 s later): the fail-open end waits this long for it before it guesses.
  const WS_GRACE_MS = Number(root.__bezbrowserChatgptNetworkWsGraceMs) || 600000;
  const sockets = new Set();
  const wsAlive = () => [...sockets].some(socket => socket.readyState === 1);
  // Chats whose turn was ended by that guess: the real end, when it comes on the WebSocket later, is told all the same.
  const guessed = new Set();
  const STALL_MS = Number(root.__bezbrowserChatgptNetworkStallMs) || 30000;
  // One state object per watched request (an answer); `open` maps a chat to its latest open
  // answer, so a follow-up message in the same chat gets its own done.
  const open = new Map();
  // How many answer streams this document is reading right now (a long tool call is silence on an open stream, not a lost end):
  // herder asks before it loads the page again.
  let streams = 0;
  Object.defineProperty(root, '__bezbrowserChatgptNetworkStreams', { get: () => streams });
  const finish = (answer, data) => {
    if (answer.finished) return;
    answer.finished = true;
    if (open.get(answer.conversationId) === answer) open.delete(answer.conversationId);
    bezbrowser.emit('done', { conversationId: answer.conversationId, ...data, ...(answer.unread ? { uncertain: true } : {}) });
  };

  // Pure: chat ids whose turn completed, from one user-WebSocket text frame.
  const wsTurns = text => {
    let frames; try { frames = JSON.parse(text); } catch { return []; }
    return (Array.isArray(frames) ? frames : [frames])
      .filter(frame => frame?.topic_id === 'conversations' && frame?.payload?.type === 'conversation-turn-complete')
      .map(frame => frame.payload.payload?.conversation_id).filter(id => typeof id === 'string' && id);
  };
  Object.defineProperty(root, '__bezbrowserChatgptNetworkWsTurns', { value: wsTurns });

  // Pure: the chat and the answer message a `conversation-turn-complete` frame names (`current_message_id`).
  const wsTurnMessages = text => {
    let frames; try { frames = JSON.parse(text); } catch { return []; }
    return (Array.isArray(frames) ? frames : [frames])
      .filter(frame => frame?.topic_id === 'conversations' && frame?.payload?.type === 'conversation-turn-complete')
      .map(frame => ({ id: frame.payload.payload?.conversation_id, messageId: frame.payload.payload?.current_message_id }))
      .filter(turn => typeof turn.id === 'string' && turn.id);
  };

  // The stream is delta-encoded ("v1"): whole messages as {v:{message}}, then patches against the latest one:
  // {o:"patch", v:[{p, o, v}...]}, {v:[...]} (a list continues), {p, o, v} (one), or {v:"text"} (appends to the last path).
  // Only the text, status and end_turn of each message are kept; every other path (metadata and so on) is ignored.
  const TEXT = '/message/content/parts/0';
  const emptyAnswers = () => ({ byId: {}, order: [], current: null, path: null, chans: {}, chan: null, invoked: null });
  // Pure: one SSE line -> the next state.
  const reduceAnswers = (state, line) => {
    if (typeof line !== 'string' || !line.startsWith('data:')) return state;
    const body = line.slice(5).trim();
    if (body[0] !== '{') return state;
    let data; try { data = JSON.parse(body); } catch { return state; }
    if (data?.type === 'server_ste_metadata' && typeof data.metadata?.tool_invoked === 'boolean') return { ...state, invoked: data.metadata.tool_invoked };
    if (!data || typeof data !== 'object' || data.type) return state;
    const v = data.v;
    // Every message of the stream has a channel (`c`); a frame names it when it switches, and one without goes on in the channel
    // before it. Messages stream at the same time (a note and the answer): a patch belongs to the message of ITS channel.
    const chan = Number.isInteger(data.c) ? data.c : null;
    const message = v && typeof v === 'object' && !Array.isArray(v) ? v.message : null;
    if (message && typeof message === 'object' && typeof message.id === 'string') {
      const parts = message.content?.parts;
      const entry = { id: message.id, textual: Array.isArray(parts), role: message.author?.role ?? null, channel: typeof message.channel === 'string' ? message.channel : null,
        text: Array.isArray(parts) && typeof parts[0] === 'string' ? parts[0] : '', status: typeof message.status === 'string' ? message.status : null,
        endTurn: typeof message.end_turn === 'boolean' ? message.end_turn : null,
        tool: message.author?.role === 'tool' ? message.author.name ?? 'tool' : message.author?.role === 'assistant' && message.recipient !== 'all' ? message.recipient ?? null : null };
      return { ...state, byId: { ...state.byId, [entry.id]: entry }, order: state.order.includes(entry.id) ? state.order : [...state.order, entry.id],
        chans: chan === null ? state.chans : { ...state.chans, [chan]: entry.id }, chan: chan ?? state.chan,
        // A message without `parts` (thoughts, editable context) takes none of the patches that follow: the page's own data holds
        // them in the text message opened before (live 23.12, pro100).
        current: Array.isArray(parts) ? entry.id : state.current };
    }
    let ops;
    if (Array.isArray(v)) ops = v.filter(op => op && typeof op === 'object');
    else if (typeof data.p === 'string') ops = [{ p: data.p, o: data.o, v }];
    else if (typeof v === 'string') ops = [{ p: state.path, o: 'append', v }];
    else ops = [];
    let next = { ...state, chan: chan ?? state.chan };
    // The message of the channel takes the patches when it has text; otherwise (no channel named, or a message without `parts`)
    // the last message that has text does.
    const owner = state.chans[chan ?? state.chan];
    const target = owner && state.byId[owner]?.textual ? owner : state.current;
    for (const op of ops) {
      const path = typeof op.p === 'string' && op.p ? op.p : next.path;
      const entry = target ? next.byId[target] : null;
      let changed = entry;
      if (entry && path === TEXT && typeof op.v === 'string') changed = { ...entry, text: (op.o ?? 'append') === 'append' ? entry.text + op.v : op.v };
      else if (entry && path === '/message/status' && typeof op.v === 'string') changed = { ...entry, status: op.v };
      else if (entry && path === '/message/end_turn' && typeof op.v === 'boolean') changed = { ...entry, endTurn: op.v };
      next = { ...next, path, byId: changed === entry ? next.byId : { ...next.byId, [entry.id]: changed } };
    }
    return next;
  };
  // An answer is complete only when the message itself says so: end_turn true and finished_successfully
  // (an empty "thinking" message is finished_successfully too, with end_turn false).
  const CHUNK = 12000;
  // Pure: a text in numbered pieces of at most CHUNK characters, never splitting a surrogate pair.
  const pieces = text => {
    const out = [];
    for (let at = 0; at < text.length;) {
      let cut = Math.min(at + CHUNK, text.length);
      const last = text.charCodeAt(cut - 1);
      if (cut < text.length && last >= 0xd800 && last <= 0xdbff) cut -= 1;
      out.push(text.slice(at, cut)); at = cut;
    }
    return out;
  };
  // Pure: whether the turn called a tool. A named call is one; `functions.exec` alone only looked at the list of tools. Without
  // one the site's own word at the end of the stream (`tool_invoked: false`) says there was none; null: the stream does not say.
  const calledTool = state => state.order.some(id => typeof state.byId[id].tool === 'string' && !state.byId[id].tool.startsWith('functions.')) ? true
    : state.invoked === false ? false : null;
  // Pure: the assistant messages of the final channel with text, as the events to emit (chunks of at most CHUNK).
  const answerEvents = (conversationId, state) => state.order.map(id => state.byId[id])
    .filter(m => m.role === 'assistant' && m.channel === 'final' && m.text)
    .flatMap(m => {
      const tools = calledTool(state);
      const complete = m.endTurn === true && m.status === 'finished_successfully';
      const texts = pieces(m.text);
      return texts.map((text, index) => ['answer', { conversationId, messageId: m.id, channel: m.channel, status: m.status, endTurn: m.endTurn, complete,
        ...(tools === null ? {} : { tools }), part: index + 1, parts: texts.length, text }]);
    });
  // Pure: the assistant messages of the stream that carry no text (thoughts, editable context). The page may name one of them
  // as the end of the turn (`current_message_id`) while the answer sits in the text message before it (live 23.12, pro100).
  const silentMessages = state => state.order.map(id => state.byId[id]).filter(m => m.role === 'assistant' && !m.text).map(m => m.id);
  // Pure: the prompt of the turn as the stream names it: the newest user message with text (the id the page gave it).
  const promptEvents = (conversationId, state) => {
    const prompt = state.order.map(id => state.byId[id]).filter(m => m.role === 'user' && m.text).pop();
    if (!prompt) return [];
    const texts = pieces(prompt.text);
    return texts.map((text, index) => ['prompt', { conversationId, messageId: prompt.id, part: index + 1, parts: texts.length, text }]);
  };
  Object.defineProperty(root, '__bezbrowserChatgptNetworkAnswers', { value: { emptyAnswers, reduceAnswers, answerEvents, promptEvents, wsTurnMessages, silentMessages } });

  // Pure: the chat a request body names (`conversation_id` of a follow-up turn); null for a new chat or anything else.
  const bodyChatId = body => {
    if (typeof body !== 'string' || body.length > 4000000) return null;
    try { const id = JSON.parse(body)?.conversation_id; return typeof id === 'string' && /^[0-9a-f-]{36}$/.test(id) ? id : null; } catch { return null; }
  };
  Object.defineProperty(root, '__bezbrowserChatgptNetworkBodyChat', { value: bodyChatId });
  // Pure: the prompt a request body carries: the id the page gave the user message and its text (strings of its parts).
  const bodyPrompt = body => {
    if (typeof body !== 'string' || body.length > 4000000) return null;
    try {
      const message = JSON.parse(body)?.messages?.find(m => m?.author?.role === 'user');
      const parts = message?.content?.parts;
      const text = Array.isArray(parts) ? parts.filter(part => typeof part === 'string').join('\n') : '';
      return typeof message?.id === 'string' && message.id && text ? { id: message.id, text } : null;
    } catch { return null; }
  };
  Object.defineProperty(root, '__bezbrowserChatgptNetworkBodyPrompt', { value: bodyPrompt });

  // Pure: is this fetch call a new ChatGPT answer request?
  const watched = (href, method, base) => {
    let url; try { url = new URL(href, base); } catch { return false; }
    return url.origin === new URL(base).origin && PATH.test(url.pathname) && String(method).toUpperCase() === 'POST';
  };
  // The lists the page loads for itself: chats (`/conversations`, `/pins`) and the account's Dots (`/tbo`).
  const LIST = /^\/backend-api\/(?:conversations|pins|tbo)\/?$/;
  const LIST_PAGE = 50;
  const listed = (href, method, base) => {
    let url; try { url = new URL(href, base); } catch { return false; }
    return url.origin === new URL(base).origin && LIST.test(url.pathname) && String(method).toUpperCase() === 'GET';
  };
  const heading = value => typeof value === 'string' && value.trim() ? value.trim().slice(0, 200) : null;
  // Pure: the chats and Dots of a list's body (`dots`: it is the list of Dots), as the events to emit. Only the id, the title
  // and the time leave the page; archived and temporary chats are not listed; an unknown shape names nothing.
  const chatEvents = (body, dots) => {
    const rows = Array.isArray(body) ? body : Array.isArray(body?.items) ? body.items : [];
    const chats = rows.map(row => row?.item && typeof row.item === 'object' ? row.item : row)
      .filter(row => row && typeof row === 'object' && typeof row.id === 'string')
      .map(row => dots
        // Which ids are Dots is decided by the reader (`dots::session_id`): the prefix differs between accounts.
        ? row.id.length <= 128 && (row.status ?? 'active') === 'active'
          ? { dot: row.id, title: heading(row.title) ?? heading(row.display_name) ?? heading(row.name), primary: row.is_primary === true } : null
        : /^[0-9a-f-]{36}$/.test(row.id) && row.is_archived !== true && row.is_temporary_chat !== true
          ? { id: row.id, title: heading(row.title), at: row.update_time ?? row.create_time ?? null, origin: heading(row.conversation_origin) } : null)
      .filter(Boolean);
    const out = [];
    for (let at = 0; at < chats.length; at += LIST_PAGE) out.push(['chats', { chats: chats.slice(at, at + LIST_PAGE) }]);
    return out;
  };
  Object.defineProperty(root, '__bezbrowserChatgptNetworkChats', { value: chatEvents });
  // A list that cannot be read is no event and no error: the turn events of this script never depend on it.
  const tell = async (response, dots) => {
    try {
      if (!response.ok) return;
      for (const [name, data] of chatEvents(await response.clone().json(), dots)) bezbrowser.emit(name, data);
    } catch {}
  };

  // Pure: the chats of the first list, which the site streams inside the HTML (React Router): `enqueue("P21:[…]\n")` calls whose
  // arrays together are one table; an object is `{_<place of the key>: <place of the value>}`, a negative place is null.
  const ENQUEUE = 'window.__reactRouterContext.streamController.enqueue(';
  const streamedChats = texts => {
    const chunks = texts.filter(text => text.startsWith(ENQUEUE)).map(text => {
      try { return JSON.parse(text.slice(ENQUEUE.length, text.lastIndexOf(')'))); } catch { return ''; }
    });
    const table = [];
    for (const line of chunks.join('').split('\n')) {
      const array = /^(?:[PE]\d+:)?(?=\[)/.exec(line);
      if (!array) continue;
      // Without this line every later place would name something else.
      try { for (const value of JSON.parse(line.slice(array[0].length))) table.push(value); } catch { break; }
    }
    return table.filter(value => value && typeof value === 'object' && !Array.isArray(value))
      .map(value => Object.fromEntries(Object.entries(value).map(([key, place]) => [table[Number(key.slice(1))], place >= 0 ? table[place] : null])))
      .filter(row => 'id' in row && 'title' in row && 'update_time' in row && 'is_archived' in row);
  };
  const tellStreamed = () => {
    try {
      const items = streamedChats([...root.document.scripts].map(script => script.textContent ?? ''));
      for (const [name, data] of chatEvents({ items }, false)) bezbrowser.emit(name, data);
    } catch {}
  };
  if (root.document?.readyState === 'loading') root.document.addEventListener('DOMContentLoaded', tellStreamed, { once: true });
  else tellStreamed();

  // Pure: one SSE line -> next state and the events to emit.
  const scan = (state, line) => {
    const emits = [];
    let { conversationId, reason } = state;
    const match = conversationId ? null : ID.exec(line);
    if (match) { conversationId = match[1]; emits.push(['conversation', { conversationId, startedAt: state.startedAt }]); }
    const seen = /^data:\s*\[DONE\]/.test(line) ? 'done' : line.includes('"message_stream_complete"') ? 'message_stream_complete' : null;
    if (seen && RANK[seen] > RANK[reason]) reason = seen;
    return { state: { ...state, conversationId, reason }, emits };
  };

  // Pure: the prompt of a request body as the events to emit.
  const bodyPromptEvents = (conversationId, prompt, extra = {}) => pieces(prompt.text).map((text, index, all) =>
    ['prompt', { conversationId, messageId: prompt.id, part: index + 1, parts: all.length, text, ...extra }]);
  // The request failed before any response.
  const lost = (error, startedAt, conversationId, prompt) => {
    bezbrowser.emit('error', { message: String(error?.message ?? error) });
    if (!conversationId) return;
    // Nobody here will read the answer, so the uncertain end is told at once: a chat that is said to run is not read, and
    // the delivery itself could not be confirmed. The socket may still name the end: that one is told too.
    const answer = { conversationId, finished: false, unread: true };
    open.set(conversationId, answer);
    bezbrowser.emit('conversation', { conversationId, startedAt });
    for (const [name, data] of prompt ? bodyPromptEvents(conversationId, prompt, { unconfirmed: true }) : []) bezbrowser.emit(name, data);
    bezbrowser.emit('done', { conversationId, reason: 'aborted', uncertain: true });
  };

  async function follow(response, startedAt, bodyChat, bodyMsg) {
    if (!response.ok) { bezbrowser.emit('error', { status: response.status }); return; }
    const reader = response.body?.getReader();
    if (!reader) return;
    streams += 1;
    const decoder = new TextDecoder();
    // A follow-up turn names its chat in the request; its stream may be cut before any line does.
    let state = { conversationId: bodyChat ?? null, reason: 'stream_end', startedAt }; let buffer = '';
    const answer = { conversationId: null, finished: false };
    if (bodyChat) { answer.conversationId = bodyChat; guessed.delete(bodyChat); open.set(bodyChat, answer); bezbrowser.emit('conversation', { conversationId: bodyChat, startedAt }); }
    let answers = emptyAnswers();
    let promptSent = false;
    // The prompt is named as soon as the stream says it took the input (`input_message`), long before the answer ends.
    const sendPrompt = () => {
      if (promptSent || !state.conversationId) return;
      // The request names the prompt before any line of the stream does: its id and text are the ones to report.
      const events = bodyMsg ? bodyPromptEvents(state.conversationId, bodyMsg)
        : promptEvents(state.conversationId, answers);
      if (!events.length) return;
      promptSent = true;
      for (const [name, data] of events) bezbrowser.emit(name, data);
    };
    if (bodyChat) sendPrompt();
    const feed = line => {
      answers = reduceAnswers(answers, line);
      const next = scan(state, line); state = next.state;
      if (state.conversationId && !answer.conversationId) { answer.conversationId = state.conversationId; guessed.delete(answer.conversationId); open.set(answer.conversationId, answer); }
      for (const [name, data] of next.emits) bezbrowser.emit(name, data);
      if (line.includes('"input_message"')) sendPrompt();
    };
    // A stream that does not end is said so, with the state of the page, instead of silence.
    const stalled = setTimeout(() => { if (!answer.finished) bezbrowser.emit('stream_stalled', { conversationId: state.conversationId, after_ms: STALL_MS, visibility: root.document?.visibilityState ?? null }); }, STALL_MS);
    let failure = null;
    try {
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        let cut;
        while ((cut = buffer.indexOf('\n')) >= 0) { feed(buffer.slice(0, cut)); buffer = buffer.slice(cut + 1); }
      }
      if (buffer) feed(buffer);
    } catch (error) {
      state = { ...state, reason: 'aborted' };
      failure = error;
    }
    clearTimeout(stalled);
    streams = Math.max(0, streams - 1);
    const { conversationId, reason } = state;
    // The text of the answer, before `done` can announce its end: whatever the stream carried, complete or not.
    sendPrompt();
    const events = conversationId ? answerEvents(conversationId, answers) : [];
    for (const [name, data] of events) bezbrowser.emit(name, data);
    // Why the stream ended, when it ended badly. The page cancels its clone of the stream after `[DONE]` in every turn (an
    // AbortError, live 23.12): with a whole answer in hand that is the normal end, not a failure.
    if (failure && !events.some(([, data]) => data.complete)) {
      bezbrowser.emit('stream_error', { conversationId, name: String(failure?.name ?? 'Error').slice(0, 40), message: String(failure?.message ?? failure).slice(0, 120), visibility: root.document?.visibilityState ?? null });
    }
    if (conversationId) { const quiet = silentMessages(answers); if (quiet.length) bezbrowser.emit('silent', { conversationId, ids: quiet }); }
    if (reason !== 'aborted') { finish(answer, { reason, status: response.status }); return; }
    bezbrowser.emit('stream_end', { conversationId, reason });
    const failOpen = waited => {
      if (answer.finished) return;
      if (wsAlive() && waited < WS_GRACE_MS) { setTimeout(() => failOpen(waited + ABORT_GRACE_MS), ABORT_GRACE_MS); return; }
      if (answer.conversationId) guessed.add(answer.conversationId);
      finish(answer, { reason, status: response.status, uncertain: true });
    };
    setTimeout(() => failOpen(ABORT_GRACE_MS), ABORT_GRACE_MS);
  }

  // The page's user WebSocket (opened at load, so this needs runAt document_start): only read.
  const Socket = root.WebSocket;
  if (typeof Socket === 'function') {
    const watch = socket => {
      try {
        sockets.add(socket);
        socket.addEventListener('close', () => sockets.delete(socket));
        socket.addEventListener('message', event => {
          if (typeof event.data !== 'string' || !event.data.includes('conversation-turn-complete')) return;
          for (const turn of wsTurnMessages(event.data)) {
            const named = typeof turn.messageId === 'string' && turn.messageId ? { currentMessageId: turn.messageId } : {};
            const answer = open.get(turn.id);
            if (answer) finish(answer, { reason: 'turn_complete', ...named });
            else if (guessed.delete(turn.id)) bezbrowser.emit('done', { conversationId: turn.id, reason: 'turn_complete', late: true, ...named });
          }
        });
      } catch {}
      return socket;
    };
    const Watched = function WebSocket(...args) { return watch(Reflect.construct(Socket, args, new.target ?? Socket)); };
    Watched.prototype = Socket.prototype;
    Object.setPrototypeOf(Watched, Socket);
    root.WebSocket = Watched;
  }

  const original = root.fetch;
  if (typeof original !== 'function') return;
  root.fetch = function fetch(input, init) {
    const promise = original.apply(this, arguments);
    try {
      const href = typeof input === 'string' || input instanceof URL ? String(input) : input?.url;
      const method = init?.method ?? (typeof input === 'object' && input && 'method' in input ? input.method : 'GET');
      if (href && watched(href, method, location.href)) {
        const startedAt = Date.now();
        const bodyChat = bodyChatId(init?.body), bodyMsg = bodyPrompt(init?.body);
        promise.then(response => { try { void follow(response.clone(), startedAt, bodyChat, bodyMsg); } catch {} },
          error => lost(error, startedAt, bodyChat, bodyMsg));
      } else if (href && listed(href, method, location.href)) {
        const dots = new URL(href, location.href).pathname.includes('/tbo');
        promise.then(response => tell(response, dots), () => {});
      }
    } catch {}
    return promise;
  };
})();
