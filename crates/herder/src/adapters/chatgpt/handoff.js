// DOM primitives for a GenUI handoff: the model-authored button that ends a
// ChatGPT assistant turn. What a button means is decided in Rust; this file
// only finds buttons and clicks the one Rust named.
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
// Every enabled GenUI button of the last finished assistant turn, or null when
// the last turn is anything else.
const handoffButtons = (root, visible = () => true) => {
  const turn = lastTurn(root);
  if (!turn || turn.role !== 'assistant' || !turn.final) return null;
  return [...turn.node.querySelectorAll(BUTTONS)]
    .filter(node => clickable(node, visible) && label(node))
    .map(node => ({key: handoffKey(messageId(node), label(node)), text: label(node), messageId: messageId(node)}));
};
const buttonByKey = (root, visible, key) => {
  const turn = lastTurn(root);
  return turn && [...turn.node.querySelectorAll(BUTTONS)]
    .find(node => clickable(node, visible) && label(node) && handoffKey(messageId(node), label(node)) === key) || null;
};
// Some handoffs open a confirmation dialog. Only a dialog that appeared after
// the click is answered, and only by its single non-dismissal GenUI button,
// and only while the tab still shows the chat that was clicked; anything
// else stays on screen for the human.
const confirmation = async (dialogs, before, isDismiss, visible, stillHere, pause = ms => new Promise(resolve => setTimeout(resolve, ms))) => {
  for (let waited = 0; ; waited += 100) {
    const opened = dialogs().filter(node => !before.has(node));
    if (opened.length) {
      // Nested dialog wrappers name the same button twice.
      const buttons = [...new Set(opened.flatMap(node => [...node.querySelectorAll(BUTTONS)]))]
        .filter(node => clickable(node, visible) && label(node) && !isDismiss(label(node)));
      // The person may have moved to another chat while the dialog was opening.
      if (buttons.length !== 1 || !stillHere()) return false;
      buttons[0].click();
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
  if (request.op === 'handoff') return handoffButtons(document, visible);
  // The observation and the click share one task: the key names this exact button of this turn.
  const button = buttonByKey(document, visible, request.key);
  if (!button) return {clicked: false, reason: 'missing'};
  const last = registry.get(request.key);
  if (last !== undefined && Date.now() - last < RECLICK_MS) return {clicked: false, reason: 'already_clicked'};
  const dismiss = new Set((request.dismissLabels || []).map(value => String(value).toLowerCase()));
  const isDismiss = text => dismiss.has(text.toLowerCase());
  const dialogs = () => [...document.querySelectorAll(DIALOGS)].filter(visible);
  const before = new Set(dialogs());
  registry.set(request.key, Date.now());
  button.click();
  return {clicked: true, key: request.key, text: label(button),
    confirmed: await confirmation(dialogs, before, isDismiss, visible, () => exact(id), pause)};
}
Object.assign(chatGptHandoff, {handoffButtons, confirmation, handoffKey, lastTurn});
