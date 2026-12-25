// DOM observation for ChatGPT reloads only. Use the same composer scope and file markers
// as native.js / foreign-draft.js. Unknown observations never authorize destruction of a draft.
const draftEditorSelector = '[contenteditable="true"][role="textbox"][aria-label="Ask ChatGPT"],[contenteditable="true"][role="textbox"][data-composer-markdown],#prompt-textarea[contenteditable="true"],textarea#prompt-textarea';
const draftPreviewSelector = '[data-file-id],[data-attachment-id],[data-testid*="file-thumbnail"],[data-testid*="file-preview"],' +
  '[data-testid*="attachment-preview"],[data-testid*="file-pill"],[data-testid*="attachment-chip"],' +
  '.group\\/composer-attachment,[data-testid*="remove-file"],[aria-label^="Remove file" i],' +
  '[aria-label^="Remove attachment" i],[aria-label^="Remove image" i],[aria-label^="Удалить файл" i],' +
  '[aria-label^="Удалить вложение" i],[aria-label^="Удалить изображение" i]';

// Pure decision: every observation must affirm that this exact composer has no draft.
const emptyReloadDraft = ({oneEditor, hasForm, filesClear, previewsClear, embeddedClear, text}) =>
  oneEditor === true && hasForm === true && filesClear === true && previewsClear === true &&
  embeddedClear === true && text === '';

const observeEmptyReloadDraft = doc => {
  try {
    const editors = [...doc.querySelectorAll(draftEditorSelector)];
    if (editors.length !== 1) return false;
    const editor = editors[0], form = editor.closest('form');
    if (!form || editor.disabled || editor.readOnly || editor.getAttribute('aria-disabled') === 'true') return false;
    const filesClear = [...doc.querySelectorAll('input[type="file"]')].every(input => input.files?.length === 0);
    const previewsClear = !form.querySelector(draftPreviewSelector);
    const copy = editor.cloneNode(true);
    // These are the composer's own suggestion widgets, not the user's text.
    copy.querySelectorAll('.ProseMirror-widget,[data-cumberbatch],[inert]').forEach(node => node.remove());
    const embeddedClear = !editor.querySelector('img,video,audio,canvas,svg') &&
      !copy.querySelector('[contenteditable="false"]');
    const text = typeof editor.value === 'string' ? editor.value : copy.textContent;
    return emptyReloadDraft({oneEditor: true, hasForm: true, filesClear, previewsClear, embeddedClear, text});
  } catch {
    return false;
  }
};

// An absent stream counter (older/no script) retains the existing behavior. A known
// open or malformed counter does not authorize a reload.
const reloadStreamsClear = streams => streams === undefined || streams === null || streams === 0;

const reloadPageClear = (doc, streams) => {
  try {
    return reloadStreamsClear(streams) && observeEmptyReloadDraft(doc) &&
      ![...doc.querySelectorAll('button')].some(button => button.getAttribute('data-testid') === 'stop-button' ||
        /^(Stop generating|Stop response|Остановить)/i.test(button.getAttribute('aria-label') || ''));
  } catch {
    return false;
  }
};

// The CDP evaluation returns before the document is destroyed. Recheck at the actual
// timer effect, because the owner may type, select a file or start an answer in the gap.
const scheduleGuardedReload = (safe, defer, reload) => {
  if (!safe()) return false;
  defer(() => { if (safe()) reload(); }, 0);
  return true;
};
