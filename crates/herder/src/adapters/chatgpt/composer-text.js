// What the page puts into the editor by itself (the suggestion "Press Tab to accept" is an inert ProseMirror widget)
// is not text of the draft: skip such nodes by what they are, never by what they say. Tab is never pressed.
const widget = node => node.nodeType === 1 && (node.classList?.contains('ProseMirror-widget') || node.hasAttribute?.('data-cumberbatch') ||
  node.hasAttribute?.('inert') || (node.getAttribute?.('aria-hidden') === 'true' && node.getAttribute?.('contenteditable') === 'false'));
const composerText = node => node.nodeType === 3 ? (node.data ?? node.textContent ?? '') : widget(node) ? '' : node.childNodes?.length ? Array.from(node.childNodes, composerText).join('') : (node.textContent ?? '');
const isEmpty = editor => !(typeof editor.value === 'string' ? editor.value : composerText(editor));
const draft = editor => {
  if (typeof editor.value === 'string') return editor.value;
  const text = composerText(editor);
  if (!text) return '';
  // CDP inserts one paragraph per line; innerText adds paragraph spacing.
  const lines = Array.from(editor.childNodes || []).filter(node => !widget(node));
  const autoLink = el => el.tagName === 'SPAN' && el.hasAttribute('data-rich-text-generated-autolink') &&
    el.textContent && el.innerText === el.textContent && el.getAttribute('text-link-href') === el.textContent;
  const plain = p => p.tagName === 'P' && (Array.from(p.children).filter(child => !widget(child)).every(autoLink) ||
    (!composerText(p) && p.children.length === 1 && p.children[0].tagName === 'BR'));
  const widgets = typeof editor.querySelector === 'function' && editor.querySelector('.ProseMirror-widget,[data-cumberbatch],[inert]');
  return lines.length > 1 && lines.every(plain) ? lines.map(composerText).join('\n') : widgets ? text : editor.innerText;
};
