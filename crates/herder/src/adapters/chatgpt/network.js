// Observe only the request and response produced by the site's own Send.
// Authentication headers and raw bodies never leave this document. This
// proves admission of an input; it does not claim the assistant turn is done.
function observeChatGptSend(request, witness, validId, isCurrent) {
  const page = document;
  const origin = location.origin;
  const original = globalThis.fetch;
  if (origin !== 'https://chatgpt.com' || typeof original !== 'function' ||
      !request.ticket || request.id !== null || typeof request.text !== 'string') return null;
  const MAX_REQUEST = 128 * 1024;
  const MAX_STREAM = 1024 * 1024;
  const MAX_EVENT = 64 * 1024;
  const encoder = new TextEncoder();
  const branches = new Set();
  let active = false;
  let sealed = false;
  let stopped = false;
  let failure = null;
  let count = 0;
  let inputId = null;
  let chatId = null;
  let positive = false;
  const current = () => document === page && location.origin === origin && isCurrent();
  const track = stream => {
    if (!stream) return null;
    const branch = {stream, reader: null};
    branches.add(branch);
    return branch;
  };
  const release = branch => {
    if (!branch || !branches.delete(branch)) return;
    // Cancel only a cloned branch; never abort the site's original fetch.
    try { void (branch.reader ?? branch.stream).cancel().catch(() => {}); }
    catch { /* A closed or already released branch needs no cleanup. */ }
  };
  const cancelBranches = () => {
    for (const branch of branches) release(branch);
  };
  const invalidate = reason => {
    if (!sealed) { failure ||= reason; cancelBranches(); }
  };
  const stop = () => {
    stopped = true;
    clearTimeout(timer);
    if (globalThis.fetch === wrapped) globalThis.fetch = original;
    cancelBranches();
  };
  const healthy = () => current() && !failure && (sealed || (!stopped && globalThis.fetch === wrapped));
  const setChat = value => {
    if (!validId(value) || (chatId !== null && chatId !== value)) return invalidate('conversation_conflict');
    chatId = value;
  };
  const parentOf = message => {
    const parents = [message.parent_id, message.metadata?.parent_id].filter(value => value != null);
    if (parents.some(value => !validId(value) || value !== inputId)) {
      invalidate('input_parent_conflict');
      return null;
    }
    return parents[0] ?? null;
  };
  const inspectMessage = message => {
    if (!message || typeof message !== 'object' || Array.isArray(message)) return;
    if (message.author?.role === 'user') {
      if (message.id !== inputId) return invalidate('input_echo_conflict');
      if (message.content !== undefined &&
          (message.content?.content_type !== 'text' || !Array.isArray(message.content.parts) ||
           message.content.parts.some(part => typeof part !== 'string') ||
           message.content.parts.join('\n') !== request.text)) return invalidate('input_echo_conflict');
      positive = true;
    } else if (message.author?.role === 'assistant') {
      const parent = parentOf(message);
      if (failure) return;
      if (validId(message.id) && parent === inputId &&
          ['in_progress', 'finished_successfully'].includes(message.status)) positive = true;
    }
  };
  const inspectObject = value => {
    if (!value || typeof value !== 'object' || Array.isArray(value)) return;
    if ((Object.hasOwn(value, 'error') && value.error != null) || value.type === 'error') {
      return invalidate('provider_error');
    }
    if (value.conversation_id != null) setChat(value.conversation_id);
    if (failure) return;
    inspectMessage(value.message);
  };
  const inspectEvent = (name, payload) => {
    if (!healthy()) return;
    if (name === 'error') return invalidate('provider_error');
    if (payload === '[DONE]') return;
    let value;
    try { value = JSON.parse(payload); }
    catch { return invalidate('stream_shape'); }
    if (!value || typeof value !== 'object' || Array.isArray(value)) return invalidate('stream_shape');
    inspectObject(value);
    if (failure) return;
    // The full initial object in the delta protocol has p:"" and an object v.
    // Append-only content deltas cannot establish admission by themselves.
    if (Object.hasOwn(value, 'p')) {
      const assigns = value.o === 'add' || value.o === 'replace';
      if (!assigns && value.o !== 'append') return invalidate('stream_shape');
      if (value.p === '' && value.v && typeof value.v === 'object' && !Array.isArray(value.v)) {
        if (!assigns) return invalidate('stream_shape');
        inspectObject(value.v);
      } else if (value.p === '/conversation_id') {
        if (!assigns) return invalidate('stream_shape');
        setChat(value.v);
      } else if (['/message/parent_id', '/message/metadata/parent_id'].includes(value.p)) {
        if (!assigns) return invalidate('stream_shape');
        if (value.v !== inputId) invalidate('input_parent_conflict');
      } else if (value.p === '/message') {
        if (!assigns) return invalidate('stream_shape');
        inspectMessage(value.v);
      } else if (typeof value.p !== 'string' ||
          !/^\/message\/(?:content(?:\/|$)|status$|end_turn$|create_time$|update_time$)/.test(value.p)) {
        invalidate('stream_shape');
      }
    }
  };
  const readRequest = async (init, branch) => {
    if (typeof init?.body === 'string') {
      if (init.body.length > MAX_REQUEST || encoder.encode(init.body).length > MAX_REQUEST) {
        throw new Error('request_limit');
      }
      return init.body;
    }
    if (init?.body != null || !branch) throw new Error('request_shape');
    const reader = branch.reader = branch.stream.getReader();
    const decoder = new TextDecoder('utf-8', {fatal: true});
    let body = '';
    let bytes = 0;
    try {
      while (healthy()) {
        const {done, value} = await reader.read();
        if (done) return body + decoder.decode();
        bytes += value.byteLength;
        if (bytes > MAX_REQUEST) throw new Error('request_limit');
        body += decoder.decode(value, {stream: true});
      }
      throw new Error('observer_changed');
    } finally {
      release(branch);
    }
  };
  const inspectRequest = async (init, branch) => {
    let body;
    try { body = JSON.parse(await readRequest(init, branch)); }
    catch { invalidate('request_shape'); return false; }
    if (!healthy()) return false;
    const messages = body?.messages;
    const message = Array.isArray(messages) && messages.length === 1 ? messages[0] : null;
    if (!body || body.action !== 'next' || body.conversation_id != null ||
        body.history_and_training_disabled === true || body.is_temporary_chat === true ||
        !validId(body.parent_message_id) || !validId(message?.id) ||
        body.parent_message_id === message.id || message.author?.role !== 'user' ||
        message.content?.content_type !== 'text' || !Array.isArray(message.content.parts) ||
        message.content.parts.some(part => typeof part !== 'string') ||
        message.content.parts.join('\n') !== request.text ||
        (message.metadata?.attachments != null &&
          (!Array.isArray(message.metadata.attachments) || message.metadata.attachments.length))) {
      invalidate('request_mismatch');
      return false;
    }
    inputId = message.id;
    return true;
  };
  const inspectResponse = async (response, branch) => {
    if (!healthy()) return;
    if (!response?.ok || response.status < 200 || response.status >= 300) return invalidate('provider_status');
    let reader;
    try { reader = branch && (branch.reader = branch.stream.getReader()); }
    catch { return invalidate('response_unavailable'); }
    if (!reader) return invalidate('response_unavailable');
    const decoder = new TextDecoder('utf-8', {fatal: true});
    let bytes = 0;
    let pending = '';
    let eventName = '';
    let data = [];
    let eventSize = 0;
    const line = text => {
      if (text.endsWith('\r')) text = text.slice(0, -1);
      if (text === '') {
        if (data.length) inspectEvent(eventName, data.join('\n'));
        data = []; eventName = ''; eventSize = 0;
      } else if (!text.startsWith(':')) {
        const split = text.indexOf(':');
        const field = split < 0 ? text : text.slice(0, split);
        let value = split < 0 ? '' : text.slice(split + 1);
        if (value.startsWith(' ')) value = value.slice(1);
        if (field === 'event') eventName = value;
        if (field === 'data') {
          eventSize += value.length;
          if (eventSize > MAX_EVENT) invalidate('stream_limit');
          else data.push(value);
        }
      }
    };
    try {
      while (healthy()) {
        const {done, value} = await reader.read();
        if (done) {
          pending += decoder.decode();
          if (pending.length || data.length || !positive || !chatId) invalidate('stream_incomplete');
          return;
        }
        bytes += value.byteLength;
        if (bytes > MAX_STREAM) return invalidate('stream_limit');
        pending += decoder.decode(value, {stream: true});
        let end;
        while ((end = pending.indexOf('\n')) >= 0) {
          line(pending.slice(0, end));
          pending = pending.slice(end + 1);
          if (!healthy()) return;
        }
        if (pending.length > MAX_EVENT) return invalidate('stream_limit');
      }
    } catch { invalidate('stream_interrupted'); }
  };
  function wrapped(input, init) {
    let observe = false;
    try {
      const address = typeof input === 'string' ? input : input?.url ?? input?.href;
      const url = new URL(address, origin);
      const method = String(init?.method ?? input?.method ?? 'GET').toUpperCase();
      observe = url.origin === origin && method === 'POST' &&
        /^\/backend-api\/(?:f\/)?conversation$/.test(url.pathname);
      // The endpoint also accepts harmless preparation; it has no messages.
      // Only a bounded synchronous string can be excluded before dispatch.
      // A Request-shaped preparation stays unknown, never a send receipt.
      if (observe && typeof init?.body === 'string' && init.body.length <= MAX_REQUEST) {
        try {
          const body = JSON.parse(init.body);
          if (body?.action === 'prepare' && !Object.hasOwn(body, 'messages')) observe = false;
        } catch { /* A submission with an unreadable body cannot be attested. */ }
      }
    } catch { /* An unrelated fetch is outside this observer. */ }
    if (observe) {
      count++;
      if (!active || !witness.clicked || !healthy() || count !== 1) invalidate('submission_ambiguous');
    }
    let requestBranch = null;
    if (observe && healthy() && init?.body == null && input instanceof Request) {
      // Native fetch locks a Request's body synchronously. Clone it before
      // calling fetch, without consuming the original or reading its headers.
      try { requestBranch = track(input.clone().body); }
      catch { invalidate('request_unavailable'); }
    }
    // Preserve receiver, arguments, promise identity and rejection semantics.
    let result;
    try { result = original.apply(this, arguments); }
    catch (error) {
      if (observe) invalidate('request_rejected');
      release(requestBranch);
      throw error;
    }
    if (observe && healthy()) {
      const body = inspectRequest(init, requestBranch);
      try {
        void result.then(async response => {
          let branch = null;
          try {
            if (!healthy()) return;
            // Clone before yielding: the site's caller may immediately read
            // the response while its Request object's body is still parsed.
            const copy = response.clone();
            branch = track(copy.body);
            if (await body) await inspectResponse(copy, branch);
          } catch { invalidate('response_unavailable'); }
          finally { release(branch); }
        }, () => { invalidate('request_rejected'); }).catch(() => { invalidate('observer_failure'); });
      } catch { invalidate('observer_failure'); }
    } else release(requestBranch);
    return result;
  }
  globalThis.fetch = wrapped;
  if (globalThis.fetch !== wrapped) return null;
  const timer = setTimeout(() => { invalidate('observer_expired'); stop(); }, 120_000);
  return {
    start() {
      if (active || !healthy()) return false;
      active = true;
      return true;
    },
    snapshot() {
      if (!healthy()) return {state: 'unknown'};
      if (count === 1 && validId(inputId) && validId(chatId) && positive) {
        return {state: 'accepted', id: chatId, messageId: inputId};
      }
      return {state: 'pending'};
    },
    seal() {
      if (!healthy() || count !== 1 || !positive || !validId(inputId) || !validId(chatId)) return false;
      sealed = true;
      stop();
      return true;
    },
    stop,
  };
}
