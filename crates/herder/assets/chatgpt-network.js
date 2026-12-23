// bezbrowser page script for ChatGPT. Save it with world:"MAIN", runAt:"document_start" and
// scope:{leaseId} (see docs/PAGE-SCRIPTS.md). It watches the page's own
// POST /backend-api/conversation (or /backend-api/f/conversation) response and emits:
//   conversation {conversationId, startedAt}        as soon as the stream names the chat
//   done         {conversationId, reason, ...}      once per answer, when it has ended
//   stream_end   {conversationId, reason:"aborted"} the page cut its own stream; done follows
//   error        {status} | {message}               when the request fails
// Live ChatGPT (checked 19.12.2026) aborts its own SSE body before the answer is over and
// announces the end of the turn as "conversation-turn-complete" on the user WebSocket it opened
// at page load. So done comes from the first of: [DONE] / message_stream_complete / a normal end
// of the stream (reason done | message_stream_complete | stream_end), or that WebSocket message
// for a chat this tab started (reason turn_complete). If the stream was aborted and no socket
// message arrives within 15 s, done still fires with reason aborted and uncertain:true (fail open).
// It never makes a request of its own: it reads clones of what the page itself receives.
(() => {
  const root = globalThis;
  if (root.__bezbrowserChatgptNetwork) return;
  Object.defineProperty(root, '__bezbrowserChatgptNetwork', { value: true });
  // The proof that the script runs in THIS document: a tab without it is a tab without interception.
  bezbrowser.emit('ready', { href: location.href, at: Date.now() });

  const PATH = /^\/backend-api\/(?:f\/)?conversation\/?$/;
  const ID = /"conversation_id"\s*:\s*"([^"\\]+)"/;
  const RANK = { stream_end: 0, message_stream_complete: 1, done: 2 };
  const ABORT_GRACE_MS = 15000;
  // One state object per watched request (an answer); `open` maps a chat to its latest open
  // answer, so a follow-up message in the same chat gets its own done.
  const open = new Map();
  const finish = (answer, data) => {
    if (answer.finished) return;
    answer.finished = true;
    if (open.get(answer.conversationId) === answer) open.delete(answer.conversationId);
    bezbrowser.emit('done', { conversationId: answer.conversationId, ...data });
  };

  // Pure: chat ids whose turn completed, from one user-WebSocket text frame.
  const wsTurns = text => {
    let frames; try { frames = JSON.parse(text); } catch { return []; }
    return (Array.isArray(frames) ? frames : [frames])
      .filter(frame => frame?.topic_id === 'conversations' && frame?.payload?.type === 'conversation-turn-complete')
      .map(frame => frame.payload.payload?.conversation_id).filter(id => typeof id === 'string' && id);
  };
  Object.defineProperty(root, '__bezbrowserChatgptNetworkWsTurns', { value: wsTurns });

  // Pure: is this fetch call a new ChatGPT answer request?
  const watched = (href, method, base) => {
    let url; try { url = new URL(href, base); } catch { return false; }
    return url.origin === new URL(base).origin && PATH.test(url.pathname) && String(method).toUpperCase() === 'POST';
  };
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

  async function follow(response, startedAt) {
    if (!response.ok) { bezbrowser.emit('error', { status: response.status }); return; }
    const reader = response.body?.getReader();
    if (!reader) return;
    const decoder = new TextDecoder();
    let state = { conversationId: null, reason: 'stream_end', startedAt }; let buffer = '';
    const answer = { conversationId: null, finished: false };
    const feed = line => {
      const next = scan(state, line); state = next.state;
      if (state.conversationId && !answer.conversationId) { answer.conversationId = state.conversationId; open.set(answer.conversationId, answer); }
      for (const [name, data] of next.emits) bezbrowser.emit(name, data);
    };
    try {
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        let cut;
        while ((cut = buffer.indexOf('\n')) >= 0) { feed(buffer.slice(0, cut)); buffer = buffer.slice(cut + 1); }
      }
      if (buffer) feed(buffer);
    } catch { state = { ...state, reason: 'aborted' }; }
    const { conversationId, reason } = state;
    if (reason !== 'aborted') { finish(answer, { reason, status: response.status }); return; }
    bezbrowser.emit('stream_end', { conversationId, reason });
    if (!answer.finished) setTimeout(() => finish(answer, { reason, status: response.status, uncertain: true }), ABORT_GRACE_MS);
  }

  // The page's user WebSocket (opened at load, so this needs runAt document_start): only read.
  const Socket = root.WebSocket;
  if (typeof Socket === 'function') {
    const watch = socket => {
      try {
        socket.addEventListener('message', event => {
          if (typeof event.data !== 'string' || !event.data.includes('conversation-turn-complete')) return;
          for (const id of wsTurns(event.data)) { const answer = open.get(id); if (answer) finish(answer, { reason: 'turn_complete' }); }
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
        promise.then(response => { try { void follow(response.clone(), startedAt); } catch {} },
          error => bezbrowser.emit('error', { message: String(error?.message ?? error) }));
      }
    } catch {}
    return promise;
  };
})();
