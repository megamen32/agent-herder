// A GenUI handoff is a model-authored button that ends an assistant turn. The
// chat only continues after someone clicks it. Detection is pure over any
// Document-like root; only the operation at the bottom touches the live page.
// \b is ASCII-only, so a Cyrillic label needs an explicit Unicode boundary.
const CONTINUE = /^\s*(?:продолж(?:ить|ай|и)?|continue|resume|keep\s+going)(?![\p{L}\p{N}])/iu;
const DISMISS = /^(?:cancel|отмена|close|закрыть|back|назад|skip|пропустить|dismiss)$/iu;
const TURNS = '[data-user-message-bubble],[data-chatgpt-assistant-response],[data-message-author-role]';
const BUTTONS = 'button[data-d-component="button"]';
const DIALOGS = '[role="dialog"],[role="alertdialog"],[aria-modal="true"]';
const REGISTRY = Symbol.for('agent-herder.chatgpt.handoff');
// The owner retries a handoff that had no visible effect; a second caller
// inside this window never produces a double click.
const RECLICK_MS = 15_000;
const DIALOG_WAIT_MS = 3_000;
const label = node => String(node.innerText || node.textContent || node.getAttribute('aria-label') || '')
  .replace(/\s+/g, ' ').trim();
const clickable = (node, visible) => !node.disabled && node.getAttribute('aria-disabled') !== 'true' && visible(node);
const handoffKey = (id, text) => JSON.stringify([id, text]);

// Top-level turns of the transcript in order: a nested match is part of its parent.
const turns = root => {
  const all = [...root.querySelectorAll(TURNS)];
  return all.filter(node => !all.some(other => other !== node && other.contains(node)));
};
// Only the last turn matters: a later user message supersedes an older handoff,
// and a turn still in progress has no data-final-response marker.
const lastTurn = root => {
  const node = turns(root).at(-1);
  if (!node) return null;
  const role = node.getAttribute('data-message-author-role') ||
    (node.hasAttribute('data-user-message-bubble') ? 'user' : 'assistant');
  // A wrapper around a finished response counts as finished too.
  return {node, role, final: node.hasAttribute('data-final-response') || node.hasAttribute('data-message-author-role') ||
    !!node.querySelector('[data-final-response]')};
};
const messageId = node => {
  const scoped = node.closest('[data-dil-message-id],[data-response-body],[data-message-id]');
  return scoped?.getAttribute('data-dil-message-id') || scoped?.getAttribute('data-response-body') ||
    scoped?.getAttribute('data-message-id') || null;
};
// The pending handoff button of the last assistant turn, or null. A GenUI
// button with an unknown label is reported as kind "other" so the owner asks
// instead of guessing.
const findHandoff = (root, visible = () => true) => {
  const turn = lastTurn(root);
  if (!turn || turn.role !== 'assistant' || !turn.final) return null;
  const buttons = [...turn.node.querySelectorAll(BUTTONS)].filter(node => clickable(node, visible) && label(node));
  const button = buttons.findLast(node => CONTINUE.test(label(node))) ?? buttons.at(-1);
  if (!button) return null;
  const text = label(button), id = messageId(button);
  return {button, handoff: {key: handoffKey(id, text), text, kind: CONTINUE.test(text) ? 'continue' : 'other', messageId: id}};
};
const pendingHandoff = (root, visible) => findHandoff(root, visible)?.handoff ?? null;
// Some handoffs open a confirmation dialog first. Confirm only its exact label
// or a primary GenUI button; an unrecognized dialog is left to the human.
const confirmation = async (root, visible, expected, pause = ms => new Promise(resolve => setTimeout(resolve, ms))) => {
  for (let waited = 0; ; waited += 100) {
    const dialog = [...root.querySelectorAll(DIALOGS)].find(visible);
    if (dialog) {
      const wanted = expected?.toLowerCase();
      const buttons = [...dialog.querySelectorAll('button')].filter(node => clickable(node, visible));
      const confirm = buttons.find(node => wanted && label(node).toLowerCase() === wanted) ??
        buttons.find(node => !DISMISS.test(label(node)) && node.matches(BUTTONS) &&
          !/secondary|ghost|danger/.test(node.getAttribute('data-color') || node.getAttribute('data-variant') || ''));
      if (!confirm) return false;
      confirm.click();
      return true;
    }
    if (waited >= DIALOG_WAIT_MS) return null;
    await pause(100);
  }
};

async function chatGptHandoff(request, {exact, fail, visible, pause}) {
  const {id} = request;
  if (!exact(id)) fail('identity');
  const registry = globalThis[REGISTRY] ??= new Map();
  const found = findHandoff(document, visible);
  if (request.op === 'handoff') {
    if (!found) return null;
    const last = registry.get(found.handoff.key);
    return {...found.handoff, clicked: last !== undefined && Date.now() - last < RECLICK_MS};
  }
  // The observation and the click share one task: the key names this exact button of this turn.
  if (!found || found.handoff.key !== request.key) return {clicked: false, reason: 'missing'};
  const last = registry.get(found.handoff.key);
  if (last !== undefined && Date.now() - last < RECLICK_MS) return {clicked: false, reason: 'already_clicked'};
  registry.set(found.handoff.key, Date.now());
  found.button.click();
  return {clicked: true, key: found.handoff.key, text: found.handoff.text,
    confirmed: await confirmation(document, visible, request.confirmLabel, pause)};
}
Object.assign(chatGptHandoff, {pendingHandoff, confirmation, handoffKey, lastTurn});
