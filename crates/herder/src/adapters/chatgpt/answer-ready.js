(() => {
  const initialState = () => ({documentId: null, conversationId: null, wasBusy: false, due: null, emitted: [], seq: 0});
  // Data-only transition: clocks, DOM, timers and ownership are observations.
  const decide = (state, observed) => {
    const stop = reason => ({state, action: {kind: 'stop', reason}});
    if (!observed.owned) return stop('observer_replaced');
    if (!observed.route || observed.route !== observed.target) return stop('route_changed');
    if (!Number.isFinite(observed.nowMs) || !Number.isFinite(observed.deadlineMs)) return stop('invalid_clock');
    if (observed.nowMs >= observed.deadlineMs) return stop('deadline');
    let next = {...state, emitted: [...state.emitted]};
    if (state.documentId !== observed.documentId || state.conversationId !== observed.route) {
      next = {...next, documentId: observed.documentId, conversationId: observed.route, wasBusy: false, due: null};
    }
    if (observed.busy) return {state: {...next, wasBusy: true, due: null}, action: {kind: 'idle'}};
    if (next.wasBusy) next = {...next, wasBusy: false, due: observed.nowMs + 500};
    if (next.due === null) return {state: next, action: {kind: 'idle'}};
    if (observed.nowMs < next.due) return {state: next, action: {kind: 'schedule', at: next.due}};
    next = {...next, due: null};
    const messageId = observed.messageId;
    const key = observed.route + ':' + messageId;
    if (typeof messageId !== 'string' || !messageId || next.emitted.includes(key)) {
      return {state: next, action: {kind: 'idle'}};
    }
    if (!Number.isSafeInteger(next.seq) || next.seq >= Number.MAX_SAFE_INTEGER) return stop('sequence_exhausted');
    next = {...next, emitted: [...next.emitted, key], seq: next.seq + 1};
    return {state: next, action: {kind: 'emit', conversationId: observed.route,
      messageId, seq: next.seq, ts: observed.wallMs}};
  };

  // Owned-page edge. No saved script, global profile registration or webhook.
  const slot = () => Symbol.for('agent-herder.chatgpt.answer-ready');
  const clock = () => Math.floor(performance.timeOrigin + performance.now());
  const documentId = () => String(performance.timeOrigin);
  const route = () => /^\/c\/([a-z0-9-]+)$/i.exec(location.pathname)?.[1] ?? null;
  const probe = () => ({clockMs: clock(), documentId: documentId(), origin: location.origin, route: route()});
  const inspect = options => {
    const current = globalThis[slot()];
    const own = current?.owner === options.owner && current?.documentId === options.documentId &&
      current?.deadlineMs === options.deadlineMs;
    return {owner: options.owner, documentId: options.documentId, deadlineMs: options.deadlineMs,
      settled: documentId() !== options.documentId ||
      (clock() >= options.deadlineMs && current === undefined), ownerPresent: own};
  };
  const stop = options => {
    const current = globalThis[slot()];
    const own = current?.owner === options.owner && current?.documentId === options.documentId &&
      current?.deadlineMs === options.deadlineMs;
    const stopped = Boolean(own && typeof current.stop === 'function');
    if (stopped) current.stop();
    return {...inspect(options), stopped};
  };

  const observe = options => {
    const key = slot();
    let state = options.state ?? initialState();
    const empty = (available, reason) => ({owner: options.owner, documentId: options.documentId, deadlineMs: options.deadlineMs,
      available, reason, cleaned: true, events: [], next: state.seq ?? 0, state});
    if (location.origin !== 'https://chatgpt.com' || documentId() !== options.documentId ||
        route() !== options.conversationId) return Promise.resolve(empty(false, 'target_changed'));
    if (typeof options.owner !== 'string' || !options.owner || !Number.isSafeInteger(options.deadlineMs) ||
        !Array.isArray(state.emitted) || !Number.isSafeInteger(state.seq) || state.seq < 0) {
      return Promise.resolve(empty(false, 'invalid_request'));
    }
    if (clock() >= options.deadlineMs) return Promise.resolve(empty(true, 'deadline'));
    if (globalThis[key] !== undefined) return Promise.resolve(empty(false, 'observer_in_use'));
    return new Promise(resolve => {
      let observer = null;
      let debounce = null;
      let budget = null;
      let settled = false;
      const handle = {owner: options.owner, documentId: options.documentId, deadlineMs: options.deadlineMs, stop: () => finish(true, [], 'stopped')};
      const leave = () => finish(false, [], 'navigation');
      const finish = (available, events, reason) => {
        if (settled) return;
        settled = true;
        observer?.disconnect();
        clearTimeout(debounce);
        clearTimeout(budget);
        globalThis.removeEventListener('pagehide', leave);
        globalThis.removeEventListener('popstate', leave);
        globalThis.navigation?.removeEventListener('navigate', leave);
        if (globalThis[key] === handle) delete globalThis[key];
        resolve({owner: options.owner, documentId: options.documentId, deadlineMs: options.deadlineMs,
          available, reason, cleaned: true, events, next: state.seq, state});
      };
      const check = () => {
        if (settled) return;
        try {
          // A route/document change ends this owned observation before DOM access.
          if (location.origin !== 'https://chatgpt.com' || documentId() !== options.documentId ||
              route() !== options.conversationId || globalThis[key] !== handle) {
            finish(false, [], 'target_changed');
            return;
          }
          const busy = [...document.querySelectorAll('button')].some(button =>
            button.getAttribute('data-testid') === 'stop-button' ||
            /^(Stop|Stop generating|Stop response|Остановить генерацию|Остановить ответ|Остановить)$/i.test(button.getAttribute('aria-label') || ''));
          const messages = document.querySelectorAll('__ASSISTANT_TURN__');
          const idOf = node => node?.getAttribute('data-message-id') ?? node?.getAttribute('data-dil-message-id') ??
            node?.querySelector?.('__ID_HOLDER__')?.getAttribute('data-message-id') ??
            node?.querySelector?.('__ID_HOLDER__')?.getAttribute('data-dil-message-id') ??
            node?.closest?.('__ID_HOLDER__')?.getAttribute('data-message-id') ?? node?.closest?.('__ID_HOLDER__')?.getAttribute('data-dil-message-id') ?? null;
          const result = decide(state, {owned: globalThis[key] === handle, documentId: documentId(),
            target: options.conversationId, route: route(), busy,
            messageId: idOf(messages[messages.length - 1]),
            nowMs: clock(), wallMs: Date.now(), deadlineMs: options.deadlineMs});
          state = result.state;
          clearTimeout(debounce);
          debounce = null;
          if (result.action.kind === 'stop') {
            finish(result.action.reason === 'deadline', [], result.action.reason);
          } else if (result.action.kind === 'schedule') {
            debounce = setTimeout(check, Math.max(0, result.action.at - clock()));
          } else if (result.action.kind === 'emit') {
            const {conversationId, messageId, ts, seq} = result.action;
            finish(true, [{seq, script: 'herder-chatgpt-answer-ready', name: 'answer-ready',
              data: {conversationId, messageId, ts}}], 'completion');
          }
        } catch (_) {
          finish(false, [], 'observation_failed');
        }
      };
      try {
        globalThis[key] = handle;
        globalThis.addEventListener('pagehide', leave);
        globalThis.addEventListener('popstate', leave);
        globalThis.navigation?.addEventListener('navigate', leave);
        observer = new MutationObserver(check);
        observer.observe(document.documentElement, {subtree: true, childList: true, attributes: true});
        // Absolute deadline was sampled in this document before admission.
        // It is never extended by retries, event traffic or a delayed command.
        budget = setTimeout(() => finish(true, [], 'deadline'), Math.max(0, options.deadlineMs - clock()));
        check();
      } catch (_) {
        finish(false, [], 'installation_failed');
      }
    });
  };
  return Object.freeze({decide, probe, observe, stop, inspect});
})()
