function receiptSettling(request, attempt, nowMs) {
  return request.op === 'receipt' && request.id === null && !!attempt?.local &&
    attempt.ticket === request.ticket && !attempt.interrupted && nowMs - attempt.clicked < 4000;
}

// A local conversation identifier links the click to the rendered response even
// when the first inventory page did not cover all prior conversations.
function renderedTurn(request, witness, turn) {
  const valid = id => typeof id === 'string' && /^[a-zA-Z0-9_-]{1,128}$/.test(id);
  if (!turn || !witness?.clicked || witness.scope !== request.scope || witness.target !== null ||
      witness.interrupted || witness.outsideSend || witness.expected?.length !== 0 ||
      !witness.local || witness.local !== turn.local || witness.route !== turn.route ||
      !valid(turn.route) || witness.known.has(turn.route) || !valid(turn.user) ||
      !valid(turn.answer) || turn.answer === turn.user || !turn.text || !turn.body) return null;
  if (request.op === 'receipt' && request.id === null && request.ticket === witness.ticket &&
      request.before?.length === 0 && request.text === turn.text &&
      (!request.observedId || request.observedId === turn.route)) {
    return {id:turn.route, messageId:turn.user};
  }
  if (request.op !== 'read' || request.id !== turn.route || witness.renderedId !== turn.user) return null;
  return {id:turn.route, omitted:true, messages:[
    {id:turn.user, role:'user', text:turn.text},
    {id:turn.answer, role:'assistant', text:turn.body},
  ]};
}

function readRenderedTurn(request, exact, surface) {
  const witness = globalThis[Symbol.for('agent-herder.chatgpt.submission')];
  if (!witness?.local || !witness.route || !exact(witness.route)) return null;
  const one = (parent, selector) => {
    const nodes = parent?.querySelectorAll(selector);
    return nodes?.length === 1 ? nodes[0] : null;
  };
  const prompt = one(document, 'main [data-accepted-prompt-id]');
  const response = one(document, 'main [data-response-body]');
  const answer = one(response, '[data-dil-response][data-dil-message-id]');
  const passage = one(prompt, '[data-user-message-bubble] [data-thread-reading-passage]');
  if (!passage || !answer || !(prompt.compareDocumentPosition(response) & Node.DOCUMENT_POSITION_FOLLOWING) ||
      prompt.dataset.acceptedPromptId !== prompt.dataset.chatgptSearchMessageIds ||
      response.dataset.responseBody !== answer.dataset.dilMessageId ||
      (request.op === 'read' && surface().busy)) return null;
  const result = renderedTurn(request, witness, {
    route:location.pathname.slice(3), local:answer.closest('[data-response-annotation-conversation]')?.dataset.responseAnnotationConversation,
    user:prompt.dataset.acceptedPromptId, text:passage.innerText,
    answer:answer.dataset.dilMessageId, body:answer.innerText,
  });
  if (result?.messageId) {
    witness.renderedId = result.messageId;
    witness.confirmed = true;
    witness.navigation?.abort();
  }
  return result;
}
