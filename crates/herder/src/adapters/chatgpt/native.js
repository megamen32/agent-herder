// This function and its operation run inside the selected page. Only the
// projection returned by the operation crosses the CDP boundary.
async function chatGptNative(operation, request) {
  const origin = location.origin;
  if (origin !== 'https://chatgpt.com') return {origin, error: 'origin'};
  const options = {credentials: 'same-origin', cache: 'no-store', redirect: 'error'};
  let limited;
  const loadSession = async () => {
    const response = await fetch('/api/auth/session', options);
    if (response.status === 429) {
      limited = {origin,scope:request.scope,error:'provider',status:429,
        retryAfter:response.headers?.get?.('Retry-After')?.slice(0,128)};
      throw limited;
    }
    return response.ok ? response.json() : null;
  };
  const passive = request.cachePolicy;
  const theme = passive && globalThis.document?.documentElement?.dataset;
  const href = location.href;
  const page = theme?.themeAccountId && theme.themeUserId && {
    account:{id:theme.themeAccountId}, user:{id:theme.themeUserId},
  };
  const denied = {origin, scope:request.scope, error:'invalid'};
  // The page names its account and user in the document (every operation, not only the cached reads): asking
  // `/api/auth/session` for them is a request of ours; the token that endpoint also gives is needed only by our own
  // requests, which are made lazily (see `get`).
  const dataset = globalThis.document?.documentElement?.dataset;
  const known = dataset?.themeAccountId && dataset.themeUserId && {account:{id:dataset.themeAccountId}, user:{id:dataset.themeUserId}};
  if (passive && !page && request.gateDenied) return denied;
  let session = page || known || await loadSession().catch(() => null);
  if (limited) return limited;
  const account = session?.account?.id;
  if (typeof account !== 'string' || !account || (!page && !known && !session.accessToken)) {
    return {origin, error: 'account'};
  }
  const encoder = new TextEncoder();
  const hash = async value => Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256',
    encoder.encode(value))), b => b.toString(16).padStart(2, '0')).join('');
  const nativeScope = await hash(account);
  const user = session.user?.id;
  const userioBound = nativeScope !== request.scope;
  if (userioBound && (typeof user !== 'string' || !user ||
      await hash(JSON.stringify({provider: 'chatgpt', user_id: user, account_id: account})) !== request.scope)) {
    return {origin, error: 'account'};
  }
  const scope = request.scope;
  if (location.origin !== origin) return {origin: location.origin, error: 'origin'};

  class ReadFailure extends Error {
    constructor(reason, status) { super(reason); this.status = status; }
  }
  const fail = (reason, blocker) => { throw Object.assign(new ReadFailure(reason), {blocker}); };
  const validId = value => typeof value === 'string' && /^[a-zA-Z0-9_-]{1,128}$/.test(value);
  const exact = id => location.origin === origin && !location.search && !location.hash &&
    location.pathname === (id === null ? '/' : '/c/' + id);
  let network = false;
  const unchanged = () => location.href === href && document.documentElement.dataset.themeAccountId === account &&
    document.documentElement.dataset.themeUserId === user;
  // A tab owns its cache. Never retain credentials, headers, or write-path responses.
  const slot = Symbol.for('agent-herder.chatgpt.read-cache');
  const recent = (path, data) => {
    if (!page || !unchanged()) return;
    let cache = window[slot];
    if (cache?.account !== account || cache?.user !== user || cache?.href !== href) {
      cache = window[slot] = {account,user,href,entries:new Map()};
    }
    const now = performance.now();
    for (const [key, entry] of cache.entries) if (now - entry.time >= passive.reuse) cache.entries.delete(key);
    if (data) {
      if (cache.entries.size >= 4) cache.entries.delete(cache.entries.keys().next().value);
      cache.entries.set(path, {time:now,data});
    }
    return cache.entries.get(path)?.data;
  };
  // Observe the page's own history GET. Never consume the site's stream or change its promise.
  const hook = Symbol.for('agent-herder.chatgpt.history-observer');
  const observeBytes = passive?.observeBytes || request.observeBytes;
  if (observeBytes && typeof window !== 'undefined' && !window[hook]) {
    const original = window.fetch;
    const state = {pending:null};
    const capture = async (response, limit) => {
      if (!response.ok || response.redirected || !response.headers.get('content-type')?.includes('application/json') ||
          Number(response.headers.get('content-length')) > limit) return;
      const reader = response.clone().body?.getReader();
      if (!reader) return;
      const decoder = new TextDecoder();
      let body = '', size = 0;
      for (;;) {
        const {done,value} = await reader.read();
        if (done) return JSON.parse(body + decoder.decode());
        size += value.byteLength;
        if (size > limit) { void reader.cancel().catch(()=>{}); return; }
        body += decoder.decode(value,{stream:true});
      }
    };
    window.fetch = function(input, init) {
      const result = original.apply(this, arguments);
      try {
        const url = new URL(typeof input === 'string' || input instanceof URL ? input : input.url, location.href);
        const id = url.pathname.match(/^\/backend-api\/conversations?\/([\w-]{1,128})$/)?.[1];
        if (id && url.origin === origin && exact(id) && (init?.method ?? input.method ?? 'GET') === 'GET') {
          const {themeAccountId,themeUserId} = document.documentElement.dataset;
          const pending = {id,account:themeAccountId,user:themeUserId,time:performance.now()};
          state.pending = pending;
          pending.data = result.then(r => {
            if (r.status !== 429) return capture(r, observeBytes);
            pending.limit = {status:429,retryAfter:r.headers.get('Retry-After')?.slice(0,128)};
          }).catch(()=>undefined);
          setTimeout(() => { if (state.pending === pending) state.pending = null; }, 15000);
        }
      } catch { /* Observation must not disturb the page. */ }
      return result;
    };
    window[hook] = state;
  }
  const get = async path => {
    const hit = recent(path);
    if (hit) return hit;
    if (request.gateDenied) fail('cache_miss');
    if ((page || known) && !unchanged()) fail('account');
    if (!session.accessToken) {
      session = await loadSession();
      if (!session?.accessToken || session.account?.id !== account || session.user?.id !== user) fail('account');
    }
    network = true;
    if (location.origin !== origin) fail('origin');
    const response = await fetch(path, {...options, headers: {
      authorization: 'Bearer ' + session.accessToken, 'chatgpt-account-id': account,
    }});
    if (!response.ok) throw Object.assign(new ReadFailure('provider', response.status), {
      retryAfter: response.status === 429 ? response.headers?.get?.('Retry-After')?.slice(0, 128) : undefined,
    });
    const data = await response.json();
    if (location.origin !== origin) fail('origin');
    recent(path, data);
    return data;
  };
  const identified = (id, data) => {
    if (data?.conversation_id !== id) fail('identity');
    return data;
  };
  const fullConversation = async id => {
    if (!validId(id)) fail('invalid');
    return identified(id, await get('/backend-api/conversation/' + encodeURIComponent(id)));
  };
  // The page's query cache survives an account switch inside the same tab.
  // Decision: query data is reusable only if it was fetched after the current
  // identity was first seen here. Unknown identity time means "no restriction".
  const identityKey = page ? account + '\n' + (user ?? '') : null;
  const epochSlot = Symbol.for('agent-herder.chatgpt.identity-epoch');
  if (page) {
    const seen = globalThis[epochSlot];
    if (seen?.key !== identityKey) {
      globalThis[epochSlot] = {key: identityKey, since: seen ? Date.now() : performance.timeOrigin};
    }
  }
  const identitySince = page ? globalThis[epochSlot]?.since : null;
  const reactDataCurrent = updatedAt => identitySince == null || updatedAt > identitySince;
  const cachedConversation = id => {
    if (!page || !exact(id)) return;
    const node = document.querySelector('main') || document.body;
    if (!node) return;
    let fiber = node[Object.keys(node).find(key => key.startsWith('__reactFiber'))];
    for (let i = 0; fiber && i < 200; i++, fiber = fiber.return) {
      for (const client of [fiber.memoizedProps?.client, fiber.memoizedProps?.value]) {
        if (typeof client?.getQueryCache !== 'function') continue;
        const row = client.getQueryCache().getAll().find(({queryKey:k}) =>
          k?.length === 2 && k[0] === 'chatgpt-conversation' && k[1] === id);
        const state = row?.state, data = state?.data;
        const age = Date.now() - state?.dataUpdatedAt;
        // A mounted conversation can stay unchanged for hours. Only use older
        // data for display, never to advance an autopilot cursor or infer idle.
        const mounted = passive.mounted && row?.isActive?.();
        if (state?.status === 'success' && !state.isInvalidated && state.fetchStatus !== 'fetching' &&
            age >= 0 && (age < passive.maxAge || mounted) && reactDataCurrent(state.dataUpdatedAt) &&
            data?.conversation_id === id && data.mapping?.[data.current_node]) return data;
        return;
      }
    }
  };
  const observedConversation = async id => {
    const observed = page && window[hook]?.pending;
    if (observed && observed.id === id && exact(id) && observed.account === account && observed.user === user &&
        performance.now() - observed.time < passive.reuse) {
      const data = await Promise.race([observed.data, new Promise(resolve => setTimeout(resolve, 150))]);
      if (!unchanged()) fail('account');
      if (window[hook].pending !== observed) fail('cache_miss');
      if (observed.limit) {
        window[hook].pending = null;
        throw Object.assign(new ReadFailure('provider',429), {retryAfter:observed.limit.retryAfter});
      }
      if (data?.conversation_id === id && data.mapping?.[data.current_node]) return data;
    }
  };
  // `offline`: only what the page itself loaded; a request of ours is never made (the receipt of a send: a request of ours
  // got a 429 of the provider and a cooldown of the profile, live 24.12, while the page's own send had succeeded).
  const conversation = async (id, turns, legacy = false, fresh = false, offline = false) => {
    if (!validId(id)) fail('invalid');
    const cached = !fresh && (cachedConversation(id) || await observedConversation(id));
    if (cached) return cached;
    if (offline) fail('cache_miss');
    try {
      return identified(id, await get('/backend-api/conversations/' + encodeURIComponent(id) +
        '?num_turns=' + turns + '&include_has_versions=true'));
    } catch (error) {
      if (!legacy || !(error instanceof ReadFailure) || ![404, 405].includes(error.status)) throw error;
      return fullConversation(id);
    }
  };
  const list = async (offset, limit) => {
    if (page && offset === 0 && (performance.now() < passive.maxAge || passive.sidebar || request.listLocalOnly)) {
      const loaders = window.__reactRouterDataRouter?.state?.loaderData;
      const history = Object.values(loaders || {}).find(v => v?.sidebarHistory)?.sidebarHistory;
      if (history?.accountId === account) {
        const chats = await Promise.race([Promise.resolve(history.chats).catch(() => null),
          new Promise(resolve => setTimeout(resolve, 50))]);
        if (chats?.offset === 0 && Array.isArray(chats.items) &&
            (chats.items.length >= limit || chats.total === chats.items.length)) {
          return {items:chats.items.slice(0,limit),total:chats.total};
        }
      }
    }
    // A profile of the browser bridge lists the sidebar the page itself loaded; our own `GET /conversations` is not made.
    if (request.listLocalOnly) fail('cache_miss');
    const data = await get('/backend-api/conversations?offset=' + offset + '&limit=' + limit + '&order=updated');
    if (!Array.isArray(data?.items)) fail('invalid');
    return data;
  };
  const firstInventory = async read => {
    if (request.recovery) return read();
    try {
      if (!request.gateDenied) return await read();
    } catch (error) {
      if (['account', 'origin', 'identity', 'preflight'].includes(error.message)) throw error;
      request.baselineWarning = {status:error.status, retryAfter:error.retryAfter};
    }
    request.baselineWarning = {...request.baselineWarning, warning:'chatgpt_baseline_unavailable'};
    console.warn('ChatGPT: conversation inventory unavailable; verifying first send by text and time.');
    return null;
  };
  // The plural endpoint supplies the current branch in display order. The
  // legacy mapping can contain siblings and private tool/analysis branches.
  function* newestFirst(data, limit = 1024) {
    if (Array.isArray(data.messages)) {
      const floor = Math.max(0, data.messages.length - limit);
      for (let i = data.messages.length - 1; i >= floor; --i) yield data.messages[i];
      return;
    }
    const mapping = data.mapping;
    if (!mapping || typeof mapping !== 'object' || Array.isArray(mapping)) fail('mapping');
    let cursor = data.current_node;
    if (!cursor) {
      const nodes = Object.keys(mapping);
      if (!nodes.length) return;
      const parents = new Set(nodes.map(key => mapping[key]?.parent));
      const tips = nodes.filter(key => !parents.has(key));
      if (tips.length !== 1) fail('mapping');
      cursor = tips[0];
    }
    const seen = new Set();
    while (cursor && seen.size < limit) {
      if (typeof cursor !== 'string' || !Object.hasOwn(mapping, cursor) || seen.has(cursor)) fail('mapping');
      seen.add(cursor);
      const node = mapping[cursor];
      yield node.message;
      cursor = node.parent;
    }
  }
  const partText = part => {
    if (typeof part === 'string') return part;
    if (typeof part?.text === 'string') return part.text;
    if (typeof part?.content === 'string') return part.content;
    return ['image', 'image_asset_pointer'].includes(part?.content_type) ? '[Изображение]' : '';
  };
  const assetPart = part => ['image_asset_pointer', 'image'].includes(part?.content_type);
  const messageText = (message, includeImageLabels = true) => Array.isArray(message.content?.parts)
    ? message.content.parts.filter(part => includeImageLabels || !assetPart(part)).map(partText).join('\n')
    : (message.content?.text ?? '');
  const publicMessage = m => validId(m?.id) && !m.metadata?.is_visually_hidden_from_conversation &&
    (m.author?.role === 'user' || (m.author?.role === 'assistant' &&
      (!m.channel || ['final', 'commentary'].includes(m.channel)) && (!m.recipient || m.recipient === 'all')));
  const failedBoundary = (id, data) => {
    const branch = [...newestFirst(data)].filter(publicMessage);
    const failed = branch[0];
    if (failed?.author?.role !== 'assistant' || failed.status !== 'failed') return null;
    const parent = data.mapping?.[failed.id]?.parent ?? failed.parent_id;
    const input = branch.find(m => m.author?.role === 'user');
    if (!input || input.id !== parent) return null;
    const startedAtMs = Math.trunc(failed.create_time * 1000);
    if (!Number.isFinite(failed.create_time) || !Number.isSafeInteger(startedAtMs) || startedAtMs <= 0) return null;
    return {id, turnId: failed.id, inputItemId: input.id, status: failed.status, startedAtMs};
  };
  const readFailedBoundary = async id => {
    const recent = await conversation(id, 60, true);
    const boundary = failedBoundary(id, recent);
    if (boundary || !Array.isArray(recent.messages)) return boundary;
    const head = [...newestFirst(recent)].find(publicMessage);
    if (head?.author?.role !== 'assistant' || head.status !== 'failed' || head.parent_id != null) return null;
    // Some lightweight responses omit parents. The detailed branch must
    // confirm this same head, so any newer input or branch switch still wins.
    const detailed = failedBoundary(id, await fullConversation(id));
    return detailed?.turnId === head.id ? detailed : null;
  };
  const validName = name => typeof name === 'string' && !!name.trim() && !['.', '..'].includes(name) &&
    encoder.encode(name).length <= 255 && !/[\\/\p{Cc}]/u.test(name);
  const validMime = mime => typeof mime === 'string' && mime.length <= 255 &&
    /^[a-zA-Z0-9!#$%&'+.^_`|~-]+\/[a-zA-Z0-9!#$%&'+.^_`|~-]+$/.test(mime);
  const filesOf = m => {
    const files = new Map();
    const add = (id, raw, image = false) => {
      if (!validId(id)) return;
      const previous = files.get(id);
      if (previous) {
        previous.image ||= image;
        return;
      }
      const declaredName = raw.name ?? raw.filename ?? raw.metadata?.name ?? raw.metadata?.filename;
      const name = declaredName ?? id;
      const declaredMime = raw.mimeType ?? raw.mime_type ?? raw.metadata?.mimeType ?? raw.metadata?.mime_type;
      const mime = declaredMime ?? 'application/octet-stream';
      if (!validName(name) || !validMime(mime)) return;
      files.set(id, {id, name, mime_type: mime, image, declaredName, declaredMime,
        size: Number.isSafeInteger(raw.size ?? raw.size_bytes) ? (raw.size ?? raw.size_bytes) : undefined});
    };
    if (Array.isArray(m.metadata?.attachments)) {
      for (const file of m.metadata.attachments) add(file?.id ?? file?.file_id, file);
    }
    if (Array.isArray(m.content?.parts)) {
      for (const part of m.content.parts) {
        if (!assetPart(part) || typeof part.asset_pointer !== 'string') continue;
        const match = /^(?:file-service|sediment):\/\/([a-zA-Z0-9_-]{1,128})$/.exec(part.asset_pointer);
        if (match) add(match[1], part, true);
      }
    }
    return [...files.values()];
  };
  const visible = element => !!element?.getClientRects().length && getComputedStyle(element).visibility === 'visible';
  const composerSelector = '[contenteditable="true"][role="textbox"][aria-label="Ask ChatGPT"],[contenteditable="true"][role="textbox"][data-composer-markdown],#prompt-textarea[contenteditable="true"],textarea#prompt-textarea';
  const surface = () => {
    const editors = Array.from(document.querySelectorAll(composerSelector)).filter(visible);
    const editor = editors.length === 1 ? editors[0] : null;
    const buttons = Array.from(document.querySelectorAll('button')).filter(visible);
    const stops = buttons.filter(b => b.getAttribute('data-testid') === 'stop-button' ||
      /^(Stop|Stop generating|Stop response|Остановить генерацию|Остановить ответ|Остановить)$/i.test(b.getAttribute('aria-label') || ''));
    return {editor, busy: stops.length > 0, buttons, stops};
  };
  const nativeActivity = entry => {
    const status = entry?.async_status;
    if (entry?.is_generating === true) return 'busy';
    if (status === 4) return entry?.is_generating === false ? 'idle' : 'unknown';
    if (entry?.is_generating === true || ['running', 'pending', 'in_progress'].includes(status) ||
        (Number.isFinite(status) && status !== 0)) return 'busy';
    if (entry?.is_generating === false || status === 0 || ['idle', 'completed'].includes(status)) return 'idle';
    return 'unknown';
  };
  const activity = async (id, detail, inferIdleFromEditor = true) => {
    const rendered = () => {
      if (exact(id) && document.readyState !== 'loading') {
        const {busy, editor} = surface();
        if (busy || (editor && inferIdleFromEditor)) return busy ? 'busy' : 'idle';
      }
      return 'unknown';
    };
    const visible = rendered();
    if (visible !== 'unknown') return visible;
    if (nativeActivity(detail) === 'busy') return 'busy';
    if (page && !detail) {
      detail = cachedConversation(id) || await observedConversation(id);
      if (nativeActivity(detail) !== 'unknown') return nativeActivity(detail);
    }
    if (passive?.localOnly && request.gateDenied) return 'unknown';
    if (!detail && !request.gateDenied) {
      detail = await conversation(id, 1);
      const afterRead = rendered();
      if (afterRead !== 'unknown') return afterRead;
      if (nativeActivity(detail) !== 'unknown') return nativeActivity(detail);
    }
    const rows = (await list(0, 100)).items.filter(row => row?.id === id);
    if (rows.length > 1) fail('invalid');
    const listed = nativeActivity(rows[0]);
    if (listed === 'busy') return 'busy';
    if (!detail && (!rows.length || exact(id))) detail = await conversation(id, 1);
    const state = nativeActivity(detail);
    if (state === 'busy') return 'busy';
    const afterList = rendered();
    if (afterList !== 'unknown') return afterList;
    return state === 'idle' ? state : listed;
  };
  try {
    const sameAccount = async () => {
      if (page || known) return unchanged();
      const observed = await loadSession();
      return observed?.account?.id === account && (!userioBound || observed.user?.id === user);
    };
    const value = await operation(request, {get, list, firstInventory, activity, conversation, fullConversation, newestFirst, messageText, sameAccount,
      validId, validName, validMime, publicMessage, readFailedBoundary, filesOf, fail, exact, surface, visible});
    if (limited) return limited;
    if (page && !unchanged()) fail('account');
    return {origin, scope, value, ...(network && {network:true}), ...request.baselineWarning};
  } catch (error) {
    if (limited) return limited;
    if (!(error instanceof ReadFailure)) throw error;
    return {origin, scope, error: error.message, status: error.status, retryAfter: error.retryAfter,
      beforeClick: error.beforeClick, blocker: error.blocker};
  }
}
