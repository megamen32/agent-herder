const useChatGptComposer = (() => {
const allowClear = (s, text, prior) => typeof prior === 'string' && prior.trim().length > 0 &&
  text === prior && s.editor && s.form && s.clean && s.settled && s.account && s.focused && s.selected;
const waitForComposer = (home, {editor, busy}, usable = true) => !editor || (home && (busy || !usable)), insertCommand = text => text.includes('\n') ? {command: 'insertHTML', value: text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/\n/g, '<br>')} : {command: 'insertText', value: text};
const pressedMode = selected => selected.length === 0 ? 'chat' : selected.length !== 1 ? null : /^(Chat|Чат)$/i.test(selected[0]) ? 'chat' : /^(Work|Работа)$/i.test(selected[0]) ? 'work' : null;
const chatToggle = candidates => candidates.find(item => item.visible && /^(Chat|Чат)$/i.test(item.text.trim())) ?? null;
// Accounts without the Chat/Work switch send as is; a present one must say Chat.
const chatModeDecision = ({present, mode, pin}) => !present || mode === 'chat' ? 'proceed' : mode === 'work' && pin ? 'switch' : 'refuse';
const UNCONFIRMED_MS = 120_000; // A click the page never confirmed must not block the tab for good.
// A user message the page accepted after the click proves the click landed, whatever the receipt says.
const landedSince = (before, now) => typeof before?.has === 'function' && now.some(id => !before.has(id));
const submissionUnsettled = ({outsideSend, clicked, confirmed, landed, nowMs, batchPending}) => !!outsideSend || !!batchPending ||
  (!!clicked && !confirmed && !landed && !(Number.isFinite(clicked) && nowMs - clicked >= UNCONFIRMED_MS));
const baselineBlocker = (available, empty, clean, unsettled) =>
  !available ? 'editor_unavailable' : !empty ? 'draft_present' :
  !clean ? 'attachments_pending' : unsettled ? 'attempt_pending' : null;
const widget = node => node.nodeType === 1 && (node.classList?.contains('ProseMirror-widget') || node.hasAttribute?.('data-cumberbatch') || node.hasAttribute?.('inert') || (node.getAttribute?.('aria-hidden') === 'true' && node.getAttribute?.('contenteditable') === 'false')); // The page's own suggestion ("Press Tab to accept") is such a widget: never text of the draft.
const composerText = node => node.nodeType === 3 ? (node.data ?? node.textContent ?? '') : widget(node) ? '' : node.childNodes?.length ? Array.from(node.childNodes, composerText).join('') : (node.textContent ?? '');
const isEmpty = editor => !(typeof editor.value === 'string' ? editor.value : composerText(editor));
// The editor ends a text that closes with a line break by one more break of its own, which is not text.
const lastBreak = editor => editor.lastElementChild?.lastElementChild?.classList?.contains('ProseMirror-trailingBreak');
// Pure: the text of an editor that also draws widgets (the icon in front of every link), with its line breaks.
const written = node => node.tagName === 'BR' ? (node.classList?.contains('ProseMirror-trailingBreak') ? '' : '\n') : node.nodeType === 3 || widget(node) ? composerText(node) : Array.from(node.childNodes || [], written).join('');
const writtenText = lines => lines.map(line => composerText(line) || line.tagName !== 'P' ? written(line) : '').join(lines.every(line => line.tagName === 'P') ? '\n' : '');
const draft = editor => {
  if (typeof editor.value === 'string') return editor.value; const text = composerText(editor); if (!text) return '';
  const lines = Array.from(editor.childNodes || []).filter(node => !widget(node)); // CDP inserts one paragraph per line; innerText adds paragraph spacing.
  const autoLink = el => el.tagName === 'SPAN' && el.hasAttribute('data-rich-text-generated-autolink') && el.textContent && el.innerText === el.textContent && el.getAttribute('text-link-href') === el.textContent;
  const plain = p => p.tagName === 'P' && (Array.from(p.children).filter(child => !widget(child)).every(autoLink) || (!composerText(p) && p.children.length === 1 && p.children[0].tagName === 'BR'));
  return lines.length > 1 && lines.every(plain) ? lines.map(composerText).join('\n') : editor.querySelector?.('.ProseMirror-widget,[data-cumberbatch],[inert]') ? writtenText(lines) : editor.innerText.replace(lastBreak(editor) ? /\n$/ : '', '');
};
const attachmentPreflightDecision = ({sameAttempt, outsideSend, contextValid, ready, expired}) => {
  if (sameAttempt !== true) return 'refuse';
  if (outsideSend === true) return 'unknown';
  if (contextValid !== true) return 'refuse';
  if (ready === true) return 'ready';
  return expired === true ? 'refuse' : 'wait';
};
const uploadReservationDecision = ({sameAttempt, outsideSend, definiteFailure, sameReservation,
  contextReady, captured, changed, hasFiles, hasPreview}) => {
  if (sameAttempt !== true) return 'keep';
  if (outsideSend === true) return 'unknown';
  return definiteFailure === true && sameReservation === true && contextReady === true &&
    captured === false && changed === false && hasFiles === false && hasPreview === false ? 'release' : 'keep';
};
const firstSendWitnessRoute = ({ticketMatches, scopeMatches, targetMatches, target, clicked,
  interrupted, route, knownRoute, locationMatches}) =>
  ticketMatches && scopeMatches && targetMatches && target === null && clicked &&
  !interrupted && route && knownRoute === false && locationMatches ? route : null;
const firstSendBound = ({target, route, known, interrupted, outsideSend}) =>
  !interrupted && !outsideSend && route === target && known === false;
const firstSendReceiptFresh = ({conversationCreated, messageCreated, clickedMs, allowanceMs}) => {
  const conversationMs = typeof conversationCreated === 'string' ? Date.parse(conversationCreated) :
    Number.isFinite(conversationCreated) ? conversationCreated * 1000 : NaN;
  return Number.isFinite(messageCreated) && Number.isFinite(clickedMs) &&
    [conversationMs, messageCreated * 1000].every(time => Number.isFinite(time) && Math.abs(time - clickedMs) <= allowanceMs);
};
return Object.assign(async function useChatGptComposer(request, {list, firstInventory, activity, conversation, newestFirst, messageText, readFailedBoundary, filesOf, validId, exact, surface, visible, sameAccount, fail}) {
  const {id, text} = request;
  const witnessKey = Symbol.for('agent-herder.chatgpt.submission');
  const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
  const renderedMessage = () => document.querySelector('[data-message-author-role],[data-user-message-bubble]');
  const empty = isEmpty;
  const inputs = () => [...document.querySelectorAll('input[type="file"]')];
  const remove = '[data-testid*="remove-file"],[aria-label^="Remove file" i],[aria-label^="Remove attachment" i],' +
    '[aria-label^="Remove image" i],[aria-label^="Удалить файл" i],[aria-label^="Удалить вложение" i],[aria-label^="Удалить изображение" i]';
  const preview = '[data-file-id],[data-attachment-id],[data-testid*="file-thumbnail"],[data-testid*="file-preview"],' +
    '[data-testid*="attachment-preview"],[data-testid*="file-pill"],[data-testid*="attachment-chip"],' +
    '.group\\/composer-attachment,' + remove;
  const clean = form => !inputs().some(input => input.files.length) && !form.querySelector(preview);
  const filePicker = (form, attachments) => {
    const accepts = (input, file) => !input.accept.trim() || input.accept.split(',').some(pattern => {
      const token = pattern.trim().toLowerCase();
      if (token.startsWith('.')) return file.name.toLowerCase().endsWith(token);
      if (token === '*/*') return true;
      if (token.endsWith('/*')) return file.mime_type.toLowerCase().startsWith(token.slice(0, -1));
      return token === file.mime_type.toLowerCase();
    });
    const candidates = inputs().filter(input => (input.form === form ||
      (!input.form && ['upload-files', 'upload-photos'].includes(input.id))) &&
      !input.disabled && (input.multiple || attachments.length === 1) && attachments.every(f => accepts(input, f)));
    const generic = candidates.filter(input => input.id === 'upload-files');
    const pickers = generic.length ? generic : candidates;
    return pickers.length === 1 ? pickers[0] : null;
  };
  const prepareFiles = (form, attachments) => {
    const input = filePicker(form, attachments);
    if (!input) return null;
    const transfer = new DataTransfer();
    for (const {name, mime_type, data_base64} of attachments) {
      const bytes = Uint8Array.from(atob(data_base64), char => char.charCodeAt(0));
      transfer.items.add(new File([bytes], name, {type: mime_type}));
    }
    return {input, files: [...transfer.files], transfer};
  };
  const stageFiles = (form, batch, listeners) => {
    const {input, transfer} = batch;
    input.files = transfer.files;
    const change = new Event('change', {bubbles: true});
    // Reselection invalidates the transaction even with the same filename.
    const options = {capture: true, signal: listeners.signal};
    document.addEventListener('change', event => {
      if (event !== change && event.target.matches?.('input[type="file"]')) batch.changed = true;
    }, options);
    form.addEventListener('click', event => {
      if (event.target.closest?.(remove)) batch.changed = true;
    }, options);
    input.dispatchEvent(new Event('input', {bubbles: true}));
    input.dispatchEvent(change);
  };
  const chipHasName = (chip, form, name) => {
    let box = chip;
    // Some versions expose the filename only in the remove control's wrapper.
    const labelled = node => [node, ...node.querySelectorAll('[title],[alt],[data-file-name],[data-filename]')].some(el =>
      ['title', 'alt', 'data-file-name', 'data-filename'].some(key => el.getAttribute(key) === name));
    while (box && box !== form) {
      if (labelled(box) || (box.innerText || '').split('\n').some(line => line.trim() === name)) return true;
      if (!chip.matches(remove) || !box.parentElement || box.parentElement.querySelectorAll(remove).length !== 1 ||
          box.parentElement.querySelector('textarea,[contenteditable="true"]')) break;
      box = box.parentElement;
    }
    return false;
  };
  const staged = (form, batch) => {
    if (!batch) return clean(form) ? [] : null;
    if (batch.changed) return null;
    if (batch.remote && (batch.form !== form || !batch.verified)) return null;
    const populated = inputs().filter(input => input.files.length);
    const selected = populated.length === 1 && populated[0] === batch.input &&
      batch.files.length === batch.input.files.length && batch.files.every((f, i) => f === batch.input.files[i]);
    if (populated.length && !selected) return null;
    const chips = [...form.querySelectorAll(preview)].filter(el => !el.parentElement?.closest(preview));
    if (batch.remote && !chips.length) return null;
    if (chips.length && chips.length !== batch.files.length) return null;
    if (!chips.length && !selected) return null;
    const expected = [];
    for (const file of batch.files) {
      let id;
      if (chips.length) {
        const i = chips.findIndex(chip => chipHasName(chip, form, file.name));
        if (i < 0) return null;
        const [chip] = chips.splice(i, 1);
        if (chip.matches('[aria-busy="true"]') || chip.querySelector('[role="progressbar"],[aria-busy="true"]')) return null;
        const tagged = chip.matches('[data-file-id],[data-attachment-id]') ? chip :
          chip.querySelector('[data-file-id],[data-attachment-id]');
        id = tagged?.getAttribute('data-file-id') ?? tagged?.getAttribute('data-attachment-id');
      }
      expected.push({id: validId(id) ? id : null, name: file.name, mime_type: file.type, size: file.size});
    }
    return expected;
  };
  const controls = target => {
    if (!exact(target) || (target === null && renderedMessage())) return {};
    const {editor, busy, buttons} = surface();
    const form = editor?.closest('form');
    if (!form || busy || editor.disabled || editor.readOnly || editor.getAttribute('aria-disabled') === 'true') return {};
    const candidates = buttons.filter(b => b.form === form && (
      b.getAttribute('type')?.toLowerCase() === 'submit' || b.getAttribute('data-testid') === 'send-button' ||
      /^(Send|Send message|Send prompt|Отправить сообщение)$/i.test(b.getAttribute('aria-label') || '')
    ));
    if (candidates.length > 1) return {};
    const [button] = candidates;
    return {editor, form, button: button && !button.disabled && button.getAttribute('aria-disabled') !== 'true' ? button : null};
  };
  const SWITCH_LABEL = /^(?:Switch mode, current mode|Переключить режим, текущий режим):\s*(.*)$/i;
  const modeControl = () => {
    const buttons = [...document.querySelectorAll('button')].filter(visible);
    const switcher = buttons.find(button => SWITCH_LABEL.test((button.getAttribute('aria-label') || '').trim()));
    return switcher ?? buttons.find(button => {
      const label = (button.getAttribute('aria-label') || '').trim();
      const testid = button.getAttribute('data-testid') || '';
      const text = (button.innerText || '').trim();
      return /\bmode\b/i.test(label) || /\bmode\b/i.test(testid) ||
        (button.getAttribute('aria-pressed') !== 'false' && /^(Chat|Work|Чат|Работа)$/i.test(text));
    });
  };
  const modeName = () => {
    const button = modeControl();
    if (!button) return null;
    const label = (button.getAttribute('aria-label') || '').trim();
    const text = (button.innerText || '').trim();
    const value = `${label} ${text}`;
    if (/\bWork\b|Работа/i.test(value)) return 'work';
    const current = SWITCH_LABEL.exec(label)?.[1]?.trim();
    if (current !== undefined && /^ChatGPT$/i.test(current)) {
      // The hydrated switch calls Chat “ChatGPT”. Confirm the selected regular Chat toggle.
      const selected = [...document.querySelectorAll('button[aria-pressed="true"]')].filter(visible)
        .map(b => (b.innerText || '').trim()).filter(t => /^(Chat|Work|Чат|Работа)$/i.test(t));
      // Inside a conversation the home toggles are absent: the switch label alone names Chat.
      return pressedMode(selected);
    }
    if (/\bChat\b|Чат/i.test(value)) return 'chat';
    return null;
  };
  // The optimistic /c/local-chatgpt:<uuid> route is not a real chat yet.
  const localRoute = path => /^\/c\/local-chatgpt(?::|%3A)[0-9a-f-]{36}$/i.test(path);
  const ensureChatMode = async pin => {
    const decision = chatModeDecision({present: Boolean(modeControl()), mode: modeName(), pin});
    if (decision !== 'switch') return decision === 'proceed';
    let chat = chatToggle([...document.querySelectorAll('button[aria-pressed]')].map(element => ({element, visible: visible(element), text: element.innerText || ''})))?.element;
    if (!chat) {
      modeControl().click(); await pause(100);
      chat = [...document.querySelectorAll('button,[role="menuitem"]')].find(element => visible(element) && /^(Chat|Чат)$/i.test((element.innerText || element.getAttribute('aria-label') || '').trim()));
    }
    if (!chat) return false;
    chat.click(); await pause(100);
    return modeName() === 'chat';
  };
  // Keep the ordered user IDs even for messages that have no visible text.
  // A changed branch must not turn a previously sent duplicate into a receipt.
  const userTail = async (target, expected = null, offline = false) => {
    const data = await conversation(target, 4, false, false, offline);
    if (!expected && await activity(target, data) === 'busy') fail('preflight');
    const users = [];
    for (const m of newestFirst(data)) {
      if (m?.author?.role !== 'user') continue;
      if (!validId(m.id) || users.length >= 180) fail('invalid');
      const files = filesOf(m);
      const matches = expected && expected.length === files.length && expected.every(wanted => {
        const i = files.findIndex(f => (wanted.id ? f.id === wanted.id :
          f.name === wanted.name && f.mime_type.toLowerCase() === wanted.mime_type) &&
          (f.size === undefined || f.size === wanted.size));
        if (i < 0) return false;
        files.splice(i, 1);
        return true;
      });
      users.push({id: m.id, matches: matches && messageText(m, false) === text, created: m.create_time});
    }
    return users.reverse();
  };
  const inventory = async () => {
    const {items} = await list(0, 100);
    const rows = new Map(items.map(row => [row?.id, row]));
    if (items.length > 100 || rows.size !== items.length || [...rows.keys()].some(key => !validId(key))) fail('invalid');
    return rows;
  };
  const acceptedIds = () => [...document.querySelectorAll('main [data-accepted-prompt-id]')]
    .map(node => node.getAttribute('data-accepted-prompt-id')).filter(Boolean);
  const unsettled = (target, editor) => {
    const previous = globalThis[witnessKey];
    if (previous?.scope !== request.scope || (previous.target !== target && previous.route !== target)) return false;
    // A picker can already be cleared while its first preview is still
    // uploading. Keep that reservation until submit or explicit file removal.
    return submissionUnsettled({outsideSend: previous.outsideSend, clicked: previous.clicked, confirmed: previous.confirmed,
      landed: landedSince(previous.accepted, acceptedIds()),
      nowMs: Date.now(), batchPending: previous.editor === editor && previous.batch && !previous.batch.changed});
  };
  const recovery = request.recovery;
  const recoveryMatches = async () => {
    if (!validId(id) || !validId(recovery.turnId) || !validId(recovery.inputItemId)) return false;
    if (!await sameAccount() || await activity(id) === 'busy') return false;
    const current = await readFailedBoundary(id);
    return current?.turnId === recovery.turnId && current?.inputItemId === recovery.inputItemId;
  };
  if (request.op === 'opened') return exact(id);
  // The site keeps the home composer draft across tabs, and a Send from a
  // background tab can leave it behind. Clear it only when it is exactly the
  // text Herder just sent, so a person's own draft is never touched. A refused fill leaves
  // the same kind of text in the chat it was typed into, so `clearDraft` works on the chat it is asked for.
  const cleared = request.op === 'clearDraft' ? id ?? null : null;
  const clearDraft = async (editor, form, prior) => {
    if (!editor || !form) return false;
    const unchanged = (account, focused = true, selected = true) => {
      const current = controls(cleared);
      return allowClear({editor: current.editor === editor, form: current.form === form,
        clean: clean(form), settled: !unsettled(cleared, editor), account, focused, selected}, draft(editor), prior);
    };
    if (!unchanged(true)) return false;
    // Explicit cleanup already passed native session validation; only baseline reuses old evidence.
    const account = request.op === 'clearDraft' || await sameAccount();
    if (!unchanged(account)) return false;
    editor.focus();
    if (!unchanged(account, document.activeElement === editor)) return false;
    let selected;
    if (typeof editor.select === 'function') {
      editor.select();
      selected = editor.selectionStart === 0 && editor.selectionEnd === prior.length;
    } else {
      const selection = getSelection();
      selection.selectAllChildren(editor);
      selected = selection.rangeCount === 1 && selection.anchorNode === editor && selection.anchorOffset === 0 &&
          selection.focusNode === editor && selection.focusOffset === editor.childNodes.length;
    }
    if (!unchanged(account, document.activeElement === editor, selected)) return false;
    if (request.op === 'baseline' && !(Date.now() < request.clearBefore)) return false;
    document.execCommand('delete');
    if (!empty(editor)) return false;
    // The site persists the draft asynchronously; keep the page alive for it.
    await pause(2000);
    return request.op === 'clearDraft' || (controls(cleared).editor === editor && empty(editor) && clean(form));
  };
  if (request.op === 'clearDraft') {
    for (let i = 0; i < 120 && exact(cleared) && !surface().editor; ++i) await pause(100);
    const {editor, form} = controls(cleared);
    return clearDraft(editor, form, text);
  }
  if (request.op === 'open' || request.op === 'baseline') {
    const target = request.op === 'open' ? null : id;
    for (let i = 0; i < 200 && exact(target) && waitForComposer(target === null, surface(), !!controls(target).editor); ++i) await pause(100);
    const {editor, form} = controls(target);
    if (request.op === 'open') {
      if (!editor || !clean(form) || unsettled(target, editor)) fail('preflight', !editor ? (exact(null) ? 'open_no_editor' : 'open_not_home') : !clean(form) ? 'open_unclean' : 'open_unsettled');
      location.assign('/c/' + encodeURIComponent(id));
      return true;
    }
    if (target === null && editor && !empty(editor)) { const prior = (request.priorHomes || []).find(text => text === draft(editor));
      if (prior === undefined) fail('preflight', 'draft_foreign'); if (!await clearDraft(editor, form, prior)) fail('preflight', 'draft_present'); }
    const blocker = baselineBlocker(Boolean(editor), editor && empty(editor),
      editor && clean(form), editor && unsettled(target, editor));
    if (blocker) fail('preflight', blocker);
    if (!await ensureChatMode(target === null)) fail('preflight', 'mode_unavailable');
    if (recovery && !await recoveryMatches()) fail('preflight', 'recovery_changed');
    const users = id === null ? [] : await userTail(id);
    const before = id === null ? await firstInventory(inventory) : null;
    if (controls(id).editor !== editor || !empty(editor) || !clean(form) || unsettled(id, editor) ||
        (id === null && !globalThis.navigation)) fail('preflight', 'context_changed');
    globalThis[witnessKey]?.navigation?.abort();
    globalThis[witnessKey]?.listeners?.abort();
    globalThis[witnessKey] = {ticket: request.ticket, editor, target: id, scope: request.scope,
      known: new Set(before?.keys()), degraded: id === null && !before, route: null};
    return users.map(user => user.id);
  }
  const witness = globalThis[witnessKey];
  const cdpInserted = typeof request.ticket === 'string' &&
    globalThis.__herderCdpInsertTextTicket === request.ticket;
  const sameAttempt = () => globalThis[witnessKey] === witness && witness?.ticket === request.ticket &&
    witness?.scope === request.scope && witness?.target === id;
  const prepared = editor => editor && globalThis[witnessKey] === witness && witness?.editor === editor && witness.target === id &&
    witness.scope === request.scope && witness.ticket === request.ticket && !witness.clicked;
  const watchSend = form => {
    const listeners = witness.listeners ??= new AbortController();
    if (!witness.watchingSend) {
      witness.watchingSend = true;
      const options = {capture: true, signal: listeners.signal};
      form.addEventListener('submit', () => { witness.outsideSend = true; }, options);
      form.addEventListener('click', event => {
        const button = event.target.closest?.('button');
        if (button && controls(id).button === button) witness.outsideSend = true;
      }, options);
    }
    return listeners;
  };
  if (request.op === 'releaseUpload') {
    const {editor, form} = controls(id);
    const input = witness?.uploadedInput;
    const batch = witness?.batch;
    const decision = uploadReservationDecision({
      sameAttempt: typeof request.ticket === 'string' && sameAttempt(),
      outsideSend: witness?.outsideSend === true,
      definiteFailure: request.definiteFailure === true,
      sameReservation: Boolean(input?.isConnected && input.dataset.herderUpload === request.ticket &&
        batch?.remote && batch.input === input && batch.form === form),
      contextReady: Boolean(prepared(editor) && !witness.started && !witness.network && empty(editor)),
      captured: batch?.captured,
      changed: batch?.changed === true,
      hasFiles: Boolean(batch?.files?.length) || inputs().some(picker => picker.files.length),
      hasPreview: Boolean(form?.querySelector(preview)),
    });
    if (decision !== 'release') return decision === 'unknown' ? 'unknown' : false;
    // The observation and release share one JS task; never clear a draft,
    // selected files, a provider preview or another attempt's reservation.
    input.removeAttribute('data-herder-upload');
    witness.listeners?.abort();
    delete witness.listeners;
    delete witness.watchingSend;
    delete witness.batch;
    delete witness.uploadedInput;
    return true;
  }
  if (request.op === 'picker') {
    const {editor, form} = controls(id);
    if (!prepared(editor) || witness.started || witness.uploadedInput || witness.network || !empty(editor) || !clean(form)) return false;
    const expected = request.attachments;
    if (!Array.isArray(expected) || !expected.length || expected.length > 16 || expected.some(file =>
      typeof file.name !== 'string' || typeof file.mime_type !== 'string' ||
      !Number.isSafeInteger(file.size) || file.size < 0 || !/^[a-f0-9]{64}$/.test(file.sha256)) ||
      expected.reduce((sum, file) => sum + file.size, 0) > 2 * 1024 * 1024) return false;
    const listeners = watchSend(form);
    let input = null;
    for (let i = 0; i < 100 && !input; ++i) {
      if (witness.outsideSend) return 'unknown';
      if (!prepared(editor)) return false;
      input = filePicker(form, expected);
      if (!input) await pause(100);
    }
    if (witness.outsideSend) return 'unknown';
    if (!input || !prepared(editor) || controls(id).form !== form || !empty(editor) || !clean(form)) return false;
    input.dataset.herderUpload = request.ticket;
    witness.uploadedInput = input;
    const batch = witness.batch = {input, form, files: [], remote: true, verified: false, captured: false};
    const options = {capture: true, signal: listeners.signal};
    document.addEventListener('change', event => {
      if (!event.target.matches?.('input[type="file"]')) return;
      if (event.target !== input || batch.captured) { batch.changed = true; return; }
      // Capture the File objects before the provider clears its input. The
      // files remain available while only an upload preview is rendered.
      batch.captured = true;
      batch.files = [...input.files];
      if (batch.files.length !== expected.length || batch.files.some((file, i) =>
        file.name !== expected[i].name || file.type.toLowerCase() !== expected[i].mime_type.toLowerCase() ||
        file.size !== expected[i].size)) { batch.changed = true; return; }
      void Promise.all(batch.files.map(async file => Array.from(new Uint8Array(
        await crypto.subtle.digest('SHA-256', await file.arrayBuffer())), byte => byte.toString(16).padStart(2, '0')).join('')))
        .then(hashes => {
          if (hashes.some((hash, i) => hash !== expected[i].sha256)) batch.changed = true;
          else if (!batch.changed) batch.verified = true;
        }, () => { batch.changed = true; });
    }, options);
    form.addEventListener('click', event => {
      if (event.target.closest?.(remove)) batch.changed = true;
    }, options);
    return `[data-herder-upload="${request.ticket}"]`;
  }
  // A refusal names the step (never page text): it goes to native-diag.log.
  if (request.op === 'fill') {
    const {editor, form} = controls(id);
    const uploaded = witness?.uploadedInput;
    const remoteBatch = uploaded && witness.batch;
    const initial = attachmentPreflightDecision({sameAttempt: sameAttempt(), outsideSend: witness?.outsideSend === true,
      contextValid: Boolean(prepared(editor) && !witness.started && (cdpInserted || empty(editor)) &&
        (uploaded ? remoteBatch?.captured && remoteBatch.form === form && !remoteBatch.changed : clean(form))),
      ready: true, expired: false});
    if (initial !== 'ready') return initial === 'unknown' ? 'unknown' : 'refused:before';
    const attachments = request.attachments ?? [];
    witness.started = true; witness.typed = text;
    const listeners = watchSend(form);
    const options = {capture: true, signal: listeners.signal};
    let batch = remoteBatch || null;
    const preflight = (ready, expired = false) => {
      const current = controls(id);
      return attachmentPreflightDecision({sameAttempt: sameAttempt(), outsideSend: witness.outsideSend === true,
        contextValid: Boolean(prepared(editor) && current.editor === editor && current.form === form &&
          (cdpInserted ? draft(editor) === text : empty(editor)) &&
          (uploaded ? remoteBatch.form === form && !remoteBatch.changed : clean(form)) &&
          (!batch || uploaded || (batch.input.isConnected && filePicker(form, attachments) === batch.input))),
        ready, expired});
    };
    // Resolve picker hydration before inserting any text. Every await returns
    // through the same decision, with outside Send taking precedence.
    for (let i = 0; attachments.length && i < 100 && !batch; ++i) {
      const decision = preflight(false);
      if (decision !== 'wait') return decision === 'unknown' ? 'unknown' : 'refused:picker';
      batch = prepareFiles(form, attachments);
      if (!batch) await pause(100);
    }
    const hydrated = preflight(!attachments.length || Boolean(batch), true);
    if (hydrated !== 'ready') return hydrated === 'unknown' ? 'unknown' : 'refused:hydrated';
    editor.focus();
    const focused = preflight(true);
    if (focused !== 'ready') return focused === 'unknown' ? 'unknown' : 'refused:focus';
    if (document.activeElement !== editor) return 'refused:not_active';
    // Chromium's command fires the input event in this task; a still-hydrating editor ignores it, so retry while empty.
    if (text && !cdpInserted) {
      let accepted = false;
      const input = () => { accepted = true; };
      editor.addEventListener('input', input);
      try { for (let i = 0; i < 10 && !accepted && (!i || (!witness.outsideSend && empty(editor))); ++i) { if (i) await pause(100); const {command, value} = insertCommand(text); document.execCommand(command, false, value); } }
      finally { editor.removeEventListener('input', input); }
      if (witness.outsideSend) return 'unknown';
      if (!accepted) return 'refused:input_ignored';
    }
    if (text && draft(editor) !== text) return `refused:text_differs_${draft(editor)?.length ?? 'none'}_of_${text.length}`;
    delete globalThis.__herderCdpInsertTextTicket;
    if (recovery) editor.addEventListener('input', () => { witness.draftChanged = true; }, options);
    uploaded?.removeAttribute('data-herder-upload');
    if (batch && !uploaded) {
      if (controls(id).form !== form || !clean(form) || draft(editor) !== text) return 'refused:before_files';
      witness.batch = batch;
      stageFiles(form, batch, listeners);
    }
    for (let i = 0; i < (batch ? 100 : 20); ++i) {
      const ready = controls(id);
      if (witness.outsideSend) return 'unknown';
      if (ready.editor !== editor || !prepared(editor) || draft(editor) !== text || batch?.changed) return 'refused:changed';
      const expected = staged(form, batch);
      if (ready.button && expected) {
        witness.expected = expected;
        return true;
      }
      await pause(batch ? 100 : 50);
    }
    return 'refused:no_send_button';
  }
  // When a blank target gains a native route, it must be the site's own
  // transition in this document. A link, Back, redirect to a second chat
  // or document replacement cannot attest a first-send receipt.
  if (request.op === 'click') {
    if (witness?.ticket === request.ticket && witness?.outsideSend) return 'unknown';
    if (recovery) {
      let limited;
      const matches = !request.gateDenied && await recoveryMatches().catch(error => {
        if (error?.status === 429) limited = error;
        return false;
      });
      if (limited || request.gateDenied) {
        const {editor} = controls(id);
        const owned = prepared(editor) && !witness.outsideSend && !witness.interrupted &&
          !witness.draftChanged && draft(editor) === text;
        if (owned && document.activeElement === editor) document.execCommand('undo');
        const beforeClick = !!owned && !witness.outsideSend && !witness.clicked && !witness.interrupted;
        if (limited) throw Object.assign(limited, {beforeClick});
        return beforeClick ? false : 'unknown';
      }
      if (witness?.ticket === request.ticket && witness?.outsideSend) return 'unknown';
      const {editor} = controls(id);
      if (!matches || witness?.draftChanged) {
        if (prepared(editor) && !witness.draftChanged && draft(editor) === text &&
            document.activeElement === editor) document.execCommand('undo');
        return false;
      }
    }
    const {editor, button, form} = controls(id);
    if (!prepared(editor) || !witness.expected || !button || draft(editor) !== text || !await ensureChatMode(false)) return false;
    const expected = staged(form, witness.batch);
    if (!expected || expected.some((f, i) => witness.expected[i].id && witness.expected[i].id !== f.id)) return false;
    witness.expected = expected;
    if (id === null) {
      const navigation = new AbortController();
      witness.navigation = navigation;
      // A client-side link can call pushState without a userInitiated navigate event.
      document.addEventListener('click', event => {
        if (event.composedPath().some(node => node.matches?.('a[href]'))) witness.interrupted = true;
      }, {capture: true, signal: navigation.signal});
      globalThis.navigation.addEventListener('navigate', event => {
        const url = new URL(event.destination.url);
        const next = url.pathname.slice(3);
        if (witness.route === null && localRoute(url.pathname) && url.origin === location.origin &&
            !url.search && !url.hash && !event.userInitiated && event.navigationType !== 'traverse' &&
            !event.sourceElement?.closest('a')) {
          (witness.locals ??= []).push(decodeURIComponent(next));
          return;
        }
        if (event.userInitiated || event.navigationType === 'traverse' || event.sourceElement?.closest('a') ||
            url.origin !== location.origin || url.search || url.hash) witness.interrupted = true;
        if (url.pathname !== '/' || witness.route !== null) {
          if (url.pathname !== '/c/' + next || !validId(next) || (witness.route !== null && witness.route !== next)) {
            witness.interrupted = true;
          } else {
            witness.route = next;
          }
        }
      }, {signal: navigation.signal});
    }
    witness.accepted = new Set(acceptedIds());
    witness.clicked = Date.now();
    witness.editor = null;
    witness.listeners.abort();
    delete witness.batch;
    button.click();
    return true;
  }
  if (request.op === 'witness') {
    const candidate = witness?.route;
    const route = firstSendWitnessRoute({ticketMatches: witness?.ticket === request.ticket,
      scopeMatches: witness?.scope === request.scope, targetMatches: witness?.target === id, target: id,
      clicked: witness?.clicked, interrupted: witness?.interrupted, route: candidate, knownRoute: witness?.known?.has(candidate),
      locationMatches: location.pathname === '/c/' + candidate});
    if (route === null) return null;
    witness.route = route;
    return {route};
  }
  if (request.op !== 'receipt') fail('invalid');
  if (!witness?.clicked || witness.target !== id || witness.scope !== request.scope ||
      witness.ticket !== request.ticket || witness.interrupted) {
    if (witness?.interrupted) witness.navigation?.abort();
    fail('preflight');
  }
  try {
    if (id === null && !request.observedId && (exact(null) || localRoute(location.pathname))) return {id: null, messageId: null};
    const target = id ?? location.pathname.slice(3);
    const bound = () => validId(target) && exact(target) &&
      (!request.observedId || request.observedId === target) &&
      globalThis[witnessKey] === witness &&
      (id !== null || firstSendBound({target, route: witness.route, known: witness.known?.has(target),
        interrupted: witness.interrupted, outsideSend: witness.outsideSend}));
    if (!bound()) fail('preflight');
    let users;
    try { users = await userTail(target, witness.expected, request.offline === true); }
    catch (error) {
      // The new chat is known from our click; its messages are not there yet (a long first turn fills the page's data only at its end).
      if (id !== null || (error.status !== 404 && !(request.offline === true && error.message === 'cache_miss')) || !bound()) throw error;
      return {id: target, messageId: null};
    }
    if (!bound()) fail('preflight');
    const before = request.before, anchor = before.at(-1);
    const position = anchor === undefined ? -1 : users.findIndex(m => m.id === anchor);
    if (anchor !== undefined && position === -1) fail('preflight');
    const after = users.slice(position + 1);
    if (after.length > 1 || after.some(m => before.includes(m.id) || !m.matches)) fail('preflight');
    if (id === null && after.length && witness.degraded) {
      const age = Math.abs(after[0].created * 1000 - witness.clicked);
      if (!Number.isFinite(after[0].created) || !(age <= 180_000)) fail('preflight');
    } else if (id === null && after.length && request.offline === true) { if (!Number.isFinite(after[0].created) || !(Math.abs(after[0].created * 1000 - witness.clicked) <= 180_000)) fail('preflight'); // no list of ours: as new as the click
    } else if (id === null && after.length) {
      const now = await inventory();
      if (!bound()) fail('preflight');
      const row = now.get(target);
      if (!row) return {id: target, messageId: null}; // History can arrive ahead of the new inventory entry.
      if (row.is_archived || row.is_temporary_chat) fail('preflight');
      if (!firstSendReceiptFresh({conversationCreated: row.create_time, messageCreated: after[0].created,
        clickedMs: witness.clicked, allowanceMs: 180_000})) fail('preflight');
    }
    if (after.length) {
      if (!await sameAccount() || !bound()) fail('preflight');
      if (id === null && Array.from(globalThis.document?.querySelectorAll('main [data-accepted-prompt-id]') ?? [])
        .some(node => node.getAttribute('data-accepted-prompt-id') !== after[0].id)) fail('preflight');
      witness.confirmed = true;
    }
    return {id: target, messageId: after[0]?.id ?? null};
  } finally {
    if (witness.confirmed || witness.interrupted) witness.navigation?.abort();
  }
}, {draft, composerText, isEmpty, allowClear, waitForComposer, baselineBlocker, submissionUnsettled, landedSince, attachmentPreflightDecision, uploadReservationDecision, firstSendWitnessRoute, firstSendBound, firstSendReceiptFresh, insertCommand, pressedMode, chatToggle, chatModeDecision});
})();
