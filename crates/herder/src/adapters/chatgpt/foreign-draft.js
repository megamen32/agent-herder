const foreignDraftPlan = ({available, clean, settled, readable, text, action, saved, prior}) => {
  if (action === 'capture') {
    if (!available || !settled || !clean || !readable) return 'ask';
    return text === '' ? 'empty' : 'save';
  }
  if (!available || !settled || !clean || !readable) return 'proceed_with_warning';
  if (action === 'clear') return text === saved && saved !== '' ? 'clear' : 'proceed_with_warning';
  if (action === 'restore') return text === saved ? 'already' : text === '' ? 'insert' :
    typeof prior === 'string' && prior !== '' && text === prior ? 'replace' : 'proceed_with_warning';
  return 'proceed_with_warning';
};

// Only plain text, paragraph breaks, and the composer's generated autolinks
// are round-trippable. Rich text, embedded objects, and ambiguous DOM refuse.
const readableForeignDraft = editor => {
  const validText = value => !/[\r\0]/.test(value) &&
    new TextDecoder('utf-8', {fatal:true,ignoreBOM:true}).decode(new TextEncoder().encode(value)) === value;
  if (typeof editor.value === 'string') return validText(editor.value) ? editor.value : null;
  const link = node => node.tagName === 'SPAN' && node.hasAttribute('data-rich-text-generated-autolink') &&
    node.children.length === 0 && node.textContent && node.innerText === node.textContent &&
    node.getAttribute('text-link-href') === node.textContent;
  const inline = node => node.nodeType === 3 || node.tagName === 'BR' || link(node);
  const nodes = Array.from(editor.childNodes);
  const paragraphs = nodes.every(node => node.tagName === 'P' && Array.from(node.childNodes).every(inline));
  if (!nodes.every(inline) && !paragraphs) return null;
  const readLine = node => {
    const children = Array.from(node.childNodes);
    if (children.length === 1 && children[0].tagName === 'BR') return '';
    return children.map(child => child.tagName === 'BR' ? '\n' : child.textContent).join('');
  };
  const text = paragraphs ? nodes.map(readLine).join('\n') : readLine(editor);
  // Chrome leaves a single placeholder BR in an empty contenteditable.
  if (text === '' && editor.textContent === '' && (nodes.length === 0 ||
      nodes.length === 1 && (nodes[0].tagName === 'BR' || paragraphs))) return '';
  // Chromium and the provider must agree about the actual text. Reject
  // hidden/extra whitespace, unsupported line structure and malformed UTF-16.
  return validText(text) && text === useChatGptComposer.draft(editor) ? text : null;
};

// Text herder itself left in the box: the prompt it is about to send, or the text its last attempt typed.
// Editors reshape whitespace, so only the words are compared. The same text several times over is herder's too: one paste
// can run twice (live 30.12).
const ownLeftover = (raw, known) => {
  const words = value => typeof value === 'string' ? value.replace(/\s+/g, ' ').trim() : '';
  return words(raw) !== '' && known.some(text => words(text) !== '' && words(raw).split(words(text)).every(rest => rest.trim() === ''));
};

async function useForeignDraft(request, {exact, surface, sameAccount}) {
  const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
  // A newer native operation, particularly restore, invalidates a delayed
  // earlier clear even if its CDP caller stopped waiting without cancellation.
  const operationKey = Symbol.for('agent-herder.chatgpt.foreignDraftOperation');
  const captureKey = Symbol.for('agent-herder.chatgpt.foreignDraftCapture');
  const token = {};
  globalThis[operationKey] = token;
  const currentOperation = () => globalThis[operationKey] === token;
  if (request.action === 'restore' || request.action === 'fence') delete globalThis[captureKey];
  if (request.action === 'fence') return {status:'fenced'};
  const preview = '[data-file-id],[data-attachment-id],[data-testid*="file-thumbnail"],[data-testid*="file-preview"],' +
    '[data-testid*="attachment-preview"],[data-testid*="file-pill"],[data-testid*="attachment-chip"],' +
    '.group\\/composer-attachment,[data-testid*="remove-file"],[aria-label^="Remove file" i],' +
    '[aria-label^="Remove attachment" i],[aria-label^="Remove image" i],[aria-label^="Удалить файл" i],' +
    '[aria-label^="Удалить вложение" i],[aria-label^="Удалить изображение" i]';
  // Null is the home composer; otherwise the open conversation whose box holds the draft.
  const target = request.id ?? null;
  // The text goes back into a conversation while its answer is still being written.
  const returning = target !== null && request.action === 'restore';
  const snapshot = () => {
    const {editor, busy} = surface();
    const form = editor?.closest('form');
    const w = globalThis[Symbol.for('agent-herder.chatgpt.submission')];
    const available = exact(target) && (!busy || returning) && !!form && !editor.disabled && !editor.readOnly &&
      editor.getAttribute('aria-disabled') !== 'true' &&
      (target !== null || !document.querySelector('[data-message-author-role],[data-user-message-bubble]'));
    const clean = !!editor && !!form && !form.querySelector(preview) &&
      ![...document.querySelectorAll('input[type="file"]')].some(input => input.files?.length) &&
      // What the site itself draws in the text (the icon in front of every link) is no attachment.
      ![...editor.querySelectorAll('img,video,audio,canvas,svg,[contenteditable="false"]')].some(node => !node.closest('.ProseMirror-widget'));
    const settled = returning || w?.scope !== request.scope || w.target !== target || !useChatGptComposer.submissionUnsettled({
      outsideSend: w.outsideSend, clicked: w.clicked, confirmed: w.confirmed, nowMs: Date.now(),
      landed: useChatGptComposer.landedSince(w.accepted, [...document.querySelectorAll('main [data-accepted-prompt-id]')]
        .map(node => node.getAttribute('data-accepted-prompt-id'))),
      batchPending: w.editor === editor && w.batch && !w.batch.changed});
    const text = available ? readableForeignDraft(editor) : null;
    const decision = foreignDraftPlan({available, clean, settled, readable: text !== null,
      text, action: request.action, saved: request.text, prior: request.prior});
    return {editor, form, text, decision, available, clean, settled,
      html: editor?.innerHTML, raw: editor && useChatGptComposer.draft(editor),
      previews: form ? [...form.querySelectorAll(preview)] : [],
      previewHtml: form ? [...form.querySelectorAll(preview)].map(node=>node.outerHTML) : [],
      files: [...document.querySelectorAll('input[type="file"]')].flatMap(input => [...(input.files || [])])};
  };
  for (let i = 0; i < 60 && exact(target) && !surface().editor; ++i) await pause(100);
  if (!await sameAccount()) return {status:'refuse'};
  if (!currentOperation()) return {status:'proceed_with_warning'};
  let current = snapshot();
  if (request.action === 'capture') {
    globalThis[captureKey] = {scope:request.scope, nonce:request.prior, current};
    const last = globalThis[Symbol.for('agent-herder.chatgpt.submission')];
    const typed = last?.scope === request.scope && last.target === target ? last.typed : undefined;
    return {status:current.decision, own:ownLeftover(current.raw, [request.text, typed]), text:current.text ?? (current.available && typeof current.raw === "string" ? new TextDecoder().decode(new TextEncoder().encode(current.raw)) : null),
      reason:!current.clean && current.editor && current.form ? 'attachments' : 'unreadable'};
  }
  if (request.action === 'discard') {
    const captured = globalThis[captureKey];
    delete globalThis[captureKey];
    const before = captured?.current;
    const same = (a,b) => a.length === b.length && a.every((x,i) => x === b[i]);
    if (!before || captured.scope !== request.scope || captured.nonce !== request.prior ||
        !current.available || !current.settled || current.editor !== before.editor ||
        current.form !== before.form || current.html !== before.html || current.raw !== before.raw ||
        !same(current.previews,before.previews) || !same(current.previewHtml,before.previewHtml) || !same(current.files,before.files) ||
        (!current.clean && request.text !== "attachments")) return {status:'proceed_with_warning'};
    // Loss is explicitly approved for this snapshot, not for later owner edits.
    const {editor, form} = current;
    const remove = '[data-testid*="remove-file"],[aria-label^="Remove file" i],[aria-label^="Remove attachment" i],' +
      '[aria-label^="Remove image" i],[aria-label^="Удалить файл" i],[aria-label^="Удалить вложение" i],[aria-label^="Удалить изображение" i]';
    for (const button of form.querySelectorAll(remove)) button.click();
    for (const input of document.querySelectorAll('input[type="file"]')) {
      if (input.files?.length && (input.form === form || input.closest('form') === form || (!input.form && ['upload-files','upload-photos'].includes(input.id)))) {
        input.value = '';
        input.dispatchEvent(new Event('change', {bubbles:true}));
      }
    }
    current = snapshot();
    if (!current.available || !current.settled || current.editor !== editor || current.form !== form ||
        current.raw !== before.raw || current.html !== before.html || current.files.length || current.previews.some(node => !editor.contains(node))) return {status:'proceed_with_warning'};
    editor.focus();
    let selected;
    if (typeof editor.select === 'function') {
      editor.select();
      selected = editor.selectionStart === 0 && editor.selectionEnd === editor.value.length;
    } else {
      const selection = getSelection();
      selection.selectAllChildren(editor);
      selected = selection.rangeCount === 1 && selection.anchorNode === editor && selection.anchorOffset === 0 &&
        selection.focusNode === editor && selection.focusOffset === editor.childNodes.length;
    }
    const focused = snapshot();
    if (!currentOperation() || !selected || document.activeElement !== editor || !focused.available || !focused.settled ||
        focused.editor !== editor || focused.form !== form || focused.html !== current.html ||
        focused.raw !== current.raw || !same(focused.previews,current.previews) || !same(focused.previewHtml,current.previewHtml) || !same(focused.files,current.files))
      return {status:'proceed_with_warning'};
    document.execCommand('delete');
    await pause(2000);
    if (!await sameAccount()) return {status:'refuse'};
    current = snapshot();
    return {status:current.available && current.settled && current.clean && current.text === '' ?
      'cleared' : 'proceed_with_warning'};
  }
  if (request.action === 'clear') {
    const captured=globalThis[captureKey];
    delete globalThis[captureKey];
    if (!captured || captured.scope !== request.scope || captured.nonce !== request.prior ||
        captured.current.editor !== current.editor || captured.current.form !== current.form ||
        captured.current.text !== current.text || captured.current.html !== current.html)
      return {status:'proceed_with_warning'};
  }
  if (current.decision === 'already') return {status:'restored'};
  if (!['clear','insert','replace'].includes(current.decision)) return {status:current.decision};
  const {editor, form, text, decision} = current;
  editor.focus();
  const unchanged = () => {
    const next = snapshot();
    return currentOperation() && next.editor === editor && next.form === form && next.text === text && next.decision === decision &&
      document.activeElement === editor;
  };
  if (!unchanged()) return {status:'refuse'};
  if (decision !== 'insert') {
    let selected;
    if (typeof editor.select === 'function') {
      editor.select();
      selected = editor.selectionStart === 0 && editor.selectionEnd === text.length;
    } else {
      const selection = getSelection();
      selection.selectAllChildren(editor);
      selected = selection.rangeCount === 1 && selection.anchorNode === editor && selection.anchorOffset === 0 &&
        selection.focusNode === editor && selection.focusOffset === editor.childNodes.length;
    }
    if (!selected || !unchanged()) return {status:'refuse'};
  }
  // Replace in one native editing command; never erase a different draft.
  let input = false;
  const observed = () => { input = true; };
  editor.addEventListener('input', observed);
  try {
    if (decision === 'clear') document.execCommand('delete');
    else {
      const {command, value} = useChatGptComposer.insertCommand(request.text);
      document.execCommand(command, false, value);
    }
  } finally { editor.removeEventListener('input', observed); }
  const expected = decision === 'clear' ? '' : request.text;
  if (!input || readableForeignDraft(editor) !== expected) return {status:'refuse'};
  // The home draft is persisted asynchronously by the provider.
  await pause(2000);
  if (!await sameAccount()) return {status:'refuse'};
  if (!currentOperation()) return {status:'proceed_with_warning'};
  current = snapshot();
  if (current.editor !== editor || current.form !== form || current.text !== expected ||
      !current.available || !current.clean || !current.settled) return {status:'refuse'};
  return {status:decision === 'clear' ? 'cleared' : 'restored'};
}
