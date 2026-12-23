function prepareChatGptInput(ticket, guard = null) {
  // The page's own suggestion ("Press Tab to accept") is an inert widget inside the editor, not text of a draft
  // (the same rule as composer.js `composerText`; this script is evaluated on its own).
  const widget = node => node.nodeType === 1 && (node.classList?.contains('ProseMirror-widget') || node.hasAttribute?.('data-cumberbatch') ||
    node.hasAttribute?.('inert') || (node.getAttribute?.('aria-hidden') === 'true' && node.getAttribute?.('contenteditable') === 'false'));
  const ownText = node => node.nodeType === 3 ? (node.data ?? node.textContent ?? '') : widget(node) ? '' : node.childNodes?.length ? Array.from(node.childNodes, ownText).join('') : (node.textContent ?? '');
  const witness = globalThis[Symbol.for('agent-herder.chatgpt.submission')];
  if (guard && witness?.ticket === ticket && witness.scope === guard.scope && witness.outsideSend) return 'unknown';
  const editor = document.querySelector('[contenteditable="true"][aria-label="Ask ChatGPT"],[contenteditable="true"][role="textbox"],[contenteditable="true"][data-composer-markdown],#prompt-textarea[contenteditable="true"],textarea#prompt-textarea');
  if (!editor) return false;
  if (guard) {
    const batch = witness?.batch;
    if (location.origin !== 'https://chatgpt.com' || location.search || location.hash ||
        location.pathname !== (guard.id === null ? '/' : '/c/' + guard.id) ||
        witness?.ticket !== ticket || witness.scope !== guard.scope || witness.target !== guard.id ||
        witness.editor !== editor || witness.clicked || witness.started ||
        !witness.uploadedInput || batch?.input !== witness.uploadedInput ||
        !batch.captured || batch.changed || batch.form !== editor.closest('form') ||
        editor.disabled || editor.readOnly || editor.getAttribute('aria-disabled') === 'true' ||
        (typeof editor.value === 'string' ? editor.value : ownText(editor))) return false;
  }
  editor.focus();
  if (document.activeElement !== editor) return false;
  globalThis.__herderCdpInsertTextTicket = ticket;
  return true;
}
