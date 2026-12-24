// What a page that is still loading shows: which message box it has (a mark that stays on the same element, so a
// box the page draws again gets another one) and whether the model picker is there yet. Read only.
async function chatGptReady(request, {surface, visible, exact}) {
  if (request.id && !exact(request.id)) return {editor: null, picker: false};
  const editor = surface().editor;
  if (editor && !editor.__herderReadyMark) editor.__herderReadyMark = Math.random().toString(36).slice(2);
  const picker = [...document.querySelectorAll('button[data-selected-reasoning-effort]')].some(visible);
  return {editor: editor ? editor.__herderReadyMark : null, picker};
}
