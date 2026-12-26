import test from 'node:test';
import assert from 'node:assert/strict';
const same = (actual, expected, message) => assert.equal(JSON.stringify(actual), JSON.stringify(expected), message);
import vm from 'node:vm';
import { readFile } from 'node:fs/promises';

const SCRIPT = await readFile(new URL('./chatgpt-network.js', import.meta.url), 'utf8');
const SSE = await readFile(new URL('../tests/fixtures/chatgpt-stream/answer_turn.sse', import.meta.url), 'utf8');
const TOOL_SSE = await readFile(new URL('../tests/fixtures/chatgpt-stream/tool_turn.sse', import.meta.url), 'utf8');
const PRO_SSE = await readFile(new URL('../tests/fixtures/chatgpt-stream/pro_turn.sse', import.meta.url), 'utf8');
const CHAT = '6b2b8c27-fab0-83e8-84e9-782dd4d8bd0c';

// The script in a fake page: the events it emits, and the pure functions it exposes.
function load(fetchImpl = async () => new Response(''), globals = {}) {
  const events = [];
  const sockets = [];
  class FakeSocket { constructor() { this.listeners = []; this.readyState = 1; sockets.push(this); } addEventListener(_, fn) { this.listeners.push(fn); } }
  const context = vm.createContext({
    bezbrowser: { emit: (name, data) => events.push([name, data]) },
    location: { href: 'https://chatgpt.com/', origin: 'https://chatgpt.com' },
    fetch: fetchImpl, WebSocket: FakeSocket, __bezbrowserChatgptNetworkStallMs: 30, ...globals, Response, TextDecoder, URL, setTimeout, clearTimeout, Reflect, Object, Date, JSON,
  });
  vm.runInContext(SCRIPT, context);
  return { events, sockets, context, api: context.__bezbrowserChatgptNetworkAnswers };
}
const lines = text => text.split('\n');
const reduce = (api, text) => lines(text).reduce((state, line) => api.reduceAnswers(state, line), api.emptyAnswers());
const sse = (...messages) => messages.map(m => `data: ${JSON.stringify(m)}`).join('\n\n');
const announce = (id, role, channel, extra = {}) => ({ v: { message: { id, author: { role }, channel, content: { content_type: 'text', parts: [extra.text ?? ''] }, status: extra.status ?? 'in_progress', end_turn: extra.endTurn ?? null } } });
const append = v => ({ v: [{ p: '/message/content/parts/0', o: 'append', v }] });
const finish = { v: [{ p: '/message/status', o: 'replace', v: 'finished_successfully' }, { p: '/message/end_turn', o: 'replace', v: true }] };

test('the recorded turn builds one complete final answer from its patches', () => {
  const { api } = load();
  const state = reduce(api, SSE);
  const events = api.answerEvents(CHAT, state);
  assert.equal(events.length, 1);
  const [name, data] = events[0];
  assert.equal(name, 'answer');
  same([data.complete, data.status, data.endTurn, data.part, data.parts, data.channel], [true, 'finished_successfully', true, 1, 1, 'final']);
  assert.equal(data.text.length, 655);
  assert.ok(data.text.startsWith('1. строка 1 — '), data.text.slice(0, 30));
  assert.ok(data.text.endsWith('30. строка 30 — космос\n\nГОТОВО'));
  // The copy of the text in the metadata paths is not appended to it.
  assert.equal(data.text.split('ГОТОВО').length, 2);
});

test('a recorded turn with a tool (code, tool output, reasoning, final text) gives only the final answer, whole', () => {
  const { api } = load();
  const events = api.answerEvents(CHAT, reduce(api, TOOL_SSE));
  assert.equal(events.length, 1, 'thoughts, code and tool output are not answers');
  const [, data] = events[0];
  assert.deepEqual([data.complete, data.channel, data.status, data.endTurn], [true, 'final', 'finished_successfully', true]);
  assert.equal(data.text, '121932631112635269 ГОТОВО');
});

test('the prompt of the turn comes with the id the page gave it, in the same numbered chunks', () => {
  const { api } = load();
  const [[name, data]] = api.promptEvents(CHAT, reduce(api, SSE));
  assert.equal(name, 'prompt');
  same([data.messageId, data.text, data.part, data.parts], ['8bc6a739-b08b-46cf-ba72-aa246f48c12d', 'prompt', 1, 1]);
  const long = 'p'.repeat(25000);
  const events = api.promptEvents(CHAT, reduce(api, sse(announce('u1', 'user', null, { text: 'old', status: 'finished_successfully' }), announce('u2', 'user', null, { text: long, status: 'finished_successfully' }))));
  same(events.map(([, d]) => [d.messageId, d.part, d.parts]), [['u2', 1, 3], ['u2', 2, 3], ['u2', 3, 3]]);
  same(api.promptEvents(CHAT, api.emptyAnswers()), []);
});

test('a stream cut before the end of the answer is not complete', () => {
  const { api } = load();
  const cut = lines(SSE).filter(line => !line.includes('/message/status') && !line.includes('/message/end_turn')).join('\n');
  const [[, data]] = api.answerEvents(CHAT, reduce(api, cut));
  assert.equal(data.complete, false);
  assert.ok(data.text.length > 100);
});

test('finished_successfully alone is not the end: an empty thinking message has it with end_turn false', () => {
  const { api } = load();
  const thinking = sse(announce('t1', 'assistant', 'final', { status: 'finished_successfully', endTurn: false }));
  same(api.answerEvents(CHAT, reduce(api, thinking)), [], 'no text, nothing to say');
  const answer = sse(announce('a1', 'assistant', 'final', { text: 'x', status: 'finished_successfully', endTurn: false }));
  assert.equal(api.answerEvents(CHAT, reduce(api, answer))[0][1].complete, false);
});

test('a turn with tools keeps every assistant message by its id and ignores other channels and roles', () => {
  const { api } = load();
  const stream = sse(
    announce('u1', 'user', null, { text: 'prompt', status: 'finished_successfully' }),
    announce('c1', 'assistant', 'commentary'), append('looking'), finish,
    announce('tool1', 'tool', null), append('tool output'), finish,
    announce('f1', 'assistant', 'final'), { o: 'patch', v: [{ p: '/message/content/parts/0', o: 'append', v: 'part ' }] }, { v: 'one' }, finish,
  );
  const events = api.answerEvents(CHAT, reduce(api, stream));
  same(events.map(([, data]) => [data.messageId, data.text, data.complete]), [['f1', 'part one', true]]);
  const two = stream + '\n\n' + sse(announce('f2', 'assistant', 'final'), append('second'), finish);
  same(api.answerEvents(CHAT, reduce(api, two)).map(([, data]) => data.messageId), ['f1', 'f2']);
});

// Live 26.12.2026, pro100: an answer without one tool call, whose stream ended with the site's own `tool_invoked: false`; the
// page's data did not have the turn yet.
test('the answer says whether its turn called a tool, where the stream says it', () => {
  const { api } = load();
  const word = tool_invoked => ({ type: 'server_ste_metadata', metadata: { tool_name: null, tool_invoked }, conversation_id: CHAT });
  const to = recipient => { const call = announce('c1', 'assistant', 'commentary'); call.v.message.recipient = recipient; return call; };
  const final = [announce('f1', 'assistant', 'final', { text: 'x' }), finish];
  for (const [name, stream, tools] of [
    ['the site says there was none', [...final, word(false)], false],
    ['a call of an app', [to('api_tool.call_tool'), ...final, word(true)], true],
    ['only a look at the list of tools', [to('functions.exec'), ...final, word(false)], false],
    ['a look, and the site speaks of a tool', [to('functions.exec'), ...final, word(true)], undefined],
    ['the stream was cut before the word of the site', final, undefined],
  ]) assert.equal(api.answerEvents(CHAT, reduce(api, sse(...stream)))[0][1].tools, tools, name);
  assert.equal(api.answerEvents(CHAT, reduce(api, TOOL_SSE))[0][1].tools, true, 'the recorded turn with a tool');
});

// Live (24.12): a commentary message and the final one stream at the same time; every frame names its message's channel
// (`c`), a frame without `c` goes on in the channel before it. Both texts began with the same letters, and the answer came out
// as the two of them mixed (`КомКомандыанды успешно…`).
test('two messages that stream at once keep their own text: a frame goes to the message of its channel', () => {
  const { api } = load();
  const message = (c, id, channel) => ({ c, ...announce(id, 'assistant', channel) });
  const stream = sse(
    message(2, 'note', 'commentary'),
    { c: 2, v: [{ p: '/message/content/parts/0', o: 'append', v: 'Ком' }] },
    message(9, 'final', 'final'),
    { c: 9, v: [{ p: '/message/content/parts/0', o: 'append', v: 'Команды' }] },
    { c: 2, p: '/message/content/parts/0', o: 'append', v: 'анды' }, { v: ' запущены' },
    { c: 9, p: '/message/content/parts/0', o: 'append', v: ' успешно' }, { v: ' выполнены' },
    { c: 2, v: [{ p: '/message/status', o: 'replace', v: 'finished_successfully' }] },
    { c: 9, v: [{ p: '/message/status', o: 'replace', v: 'finished_successfully' }, { p: '/message/end_turn', o: 'replace', v: true }] },
  );
  const state = reduce(api, stream);
  assert.equal(state.byId.note.text, 'Команды запущены');
  assert.equal(state.byId.final.text, 'Команды успешно выполнены');
  same(api.answerEvents(CHAT, state).map(([, data]) => [data.messageId, data.text, data.complete]), [['final', 'Команды успешно выполнены', true]]);
});

test('frames without a channel behave as before: the last message that has text takes the patches', () => {
  const { api } = load();
  const stream = sse(announce('c1', 'assistant', 'commentary'), append('looking'), announce('t1', 'assistant', null, {}), append('more'));
  assert.equal(reduce(api, stream).byId.t1.text, 'more');
});

test('the short form continues the last path of the same message, and only that path', () => {
  const { api } = load();
  const stream = sse(
    announce('f1', 'assistant', 'final'),
    { v: [{ p: '/message/metadata/fallbackMarkdown', o: 'append', v: 'copy' }] }, { v: 'more copy' },
    { p: '/message/content/parts/0', o: 'append', v: 'text' }, { v: ' goes on' }, finish,
  );
  assert.equal(api.answerEvents(CHAT, reduce(api, stream))[0][1].text, 'text goes on');
});

test('a long answer comes in numbered chunks that join into the whole text, never splitting a surrogate pair', () => {
  const { api } = load();
  const text = 'a'.repeat(11999) + '😀' + 'b'.repeat(30000);
  const events = api.answerEvents(CHAT, reduce(api, sse(announce('f1', 'assistant', 'final'), append(text), finish)));
  assert.ok(events.length >= 4);
  same(events.map(([, data]) => [data.part, data.parts]), events.map((_, i) => [i + 1, events.length]));
  assert.equal(events.map(([, data]) => data.text).join(''), text);
  for (const [, data] of events) assert.ok(data.text.length <= 12000);
  assert.ok(events.every(([, data]) => !/[\ud800-\udbff]$/.test(data.text)));
});

const settle = async (events, name) => { for (let i = 0; i < 200 && !events.some(([n]) => n === name); i++) await new Promise(resolve => setTimeout(resolve, 5)); };

test('the prompt is named once, as soon as the stream took the input, before any answer text', async () => {
  const early = lines(SSE).slice(0, lines(SSE).findIndex(line => line.includes('"o":"patch"'))).join('\n');
  const { events, context } = load(async () => new Response(early, { status: 200 }));
  vm.runInContext("fetch('/backend-api/f/conversation', {method: 'POST'})", context);
  await settle(events, 'done');
  const names = events.map(([name]) => name);
  assert.equal(names.filter(name => name === 'prompt').length, 1, names.join());
  assert.ok(names.indexOf('prompt') < names.indexOf('done'));
  assert.ok(!names.includes('answer') || names.indexOf('prompt') < names.indexOf('answer'), 'the prompt comes first');
  assert.ok(events.filter(([name]) => name === 'answer').every(([, data]) => data.complete === false), 'what had arrived of the answer is not complete');
  assert.equal(events.find(([name]) => name === 'prompt')[1].text, 'prompt');
});

test('the page script emits the answer before done when the stream ends normally', async () => {
  const { events, context } = load(async () => new Response(SSE, { status: 200 }));
  vm.runInContext("fetch('/backend-api/f/conversation', {method: 'POST'})", context);
  await settle(events, 'done');
  const names = events.map(([name]) => name);
  assert.ok(names.indexOf('answer') > names.indexOf('conversation') && names.indexOf('answer') < names.indexOf('done'), names.join());
  assert.equal(events.find(([name]) => name === 'answer')[1].complete, true);
});

test('the document says how many answer streams it is reading: one while a stream is open, none after its end', async () => {
  let release;
  const body = new ReadableStream({ start(controller) { release = () => { controller.enqueue(new TextEncoder().encode(SSE)); controller.close(); }; } });
  const { events, context } = load(async () => ({ ok: true, status: 200, clone() { return this; }, body }));
  assert.equal(context.__bezbrowserChatgptNetworkStreams, 0);
  vm.runInContext("fetch('/backend-api/f/conversation', {method: 'POST'})", context);
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(context.__bezbrowserChatgptNetworkStreams, 1, 'a stream that says nothing for a long time is open');
  release();
  await settle(events, 'done');
  assert.equal(context.__bezbrowserChatgptNetworkStreams, 0);
});

test('after an aborted stream the turn-complete frame ends the turn and names the message', async () => {
  const cut = lines(SSE).filter(line => !line.includes('[DONE]') && !line.includes('message_stream_complete')).join('\n');
  let pulls = 0;
  const body = new ReadableStream({ pull(controller) { if (pulls++ === 0) controller.enqueue(new TextEncoder().encode(cut + '\n')); else controller.error(new Error('aborted')); } });
  const { events, context, sockets } = load(async () => ({ ok: true, status: 200, clone() { return this; }, body }));
  vm.runInContext("new WebSocket('wss://ws.chatgpt.com/x')", context);
  vm.runInContext("fetch('/backend-api/f/conversation', {method: 'POST'})", context);
  await settle(events, 'stream_end');
  const answer = events.find(([name]) => name === 'answer')[1];
  assert.equal(answer.complete, true);
  const frame = JSON.stringify([{ topic_id: 'conversations', payload: { type: 'conversation-turn-complete', payload: { conversation_id: CHAT, current_message_id: answer.messageId } } }]);
  for (const listener of sockets[0].listeners) listener({ data: frame });
  const done = events.find(([name]) => name === 'done')[1];
  same([done.reason, done.currentMessageId], ['turn_complete', answer.messageId]);
});

// Live 24.12 (pro100): the stream of the page died 4 s into a turn with tools ("network error"), the turn went on and ended 50 s
// later, told on the user WebSocket. The guess after 15 s ended the script's own answer, so the real end found nobody to tell.
const cutStream = () => {
  const cut = lines(SSE).filter(line => !line.includes('[DONE]') && !line.includes('message_stream_complete')).join('\n');
  let pulls = 0;
  const body = new ReadableStream({ pull(controller) { if (pulls++ === 0) controller.enqueue(new TextEncoder().encode(cut + '\n')); else controller.error(new Error('aborted')); } });
  return async () => ({ ok: true, status: 200, clone() { return this; }, body });
};
const turnComplete = id => JSON.stringify([{ topic_id: 'conversations', payload: { type: 'conversation-turn-complete', payload: { conversation_id: CHAT, current_message_id: id } } }]);
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));

test('while the WebSocket is open a cut stream is not ended by a guess, the end on the socket is the end', async () => {
  const { events, context, sockets } = load(cutStream(), { __bezbrowserChatgptNetworkAbortGraceMs: 20, __bezbrowserChatgptNetworkWsGraceMs: 5000 });
  vm.runInContext("new WebSocket('wss://ws.chatgpt.com/x')", context);
  vm.runInContext("fetch('/backend-api/f/conversation', {method: 'POST'})", context);
  await settle(events, 'stream_end');
  await wait(100);
  assert.ok(!events.some(([name]) => name === 'done'), 'no guess while the socket is open');
  for (const listener of sockets[0].listeners) listener({ data: turnComplete('m1') });
  const done = events.filter(([name]) => name === 'done');
  same(done.map(([, data]) => [data.reason, data.uncertain ?? false]), [['turn_complete', false]]);
});

test('a guess made without a live socket is followed by the real end of the turn when the socket tells it', async () => {
  const { events, context, sockets } = load(cutStream(), { __bezbrowserChatgptNetworkAbortGraceMs: 20 });
  vm.runInContext("new WebSocket('wss://ws.chatgpt.com/x')", context);
  vm.runInContext("fetch('/backend-api/f/conversation', {method: 'POST'})", context);
  await settle(events, 'stream_end');
  sockets[0].readyState = 3;
  await wait(100);
  assert.equal(events.filter(([name]) => name === 'done').length, 1, 'the guess');
  assert.equal(events.find(([name]) => name === 'done')[1].uncertain, true);
  sockets[0].readyState = 1;
  for (const listener of sockets[0].listeners.filter(fn => fn.length <= 1)) listener({ data: turnComplete('m1') });
  const done = events.filter(([name]) => name === 'done').map(([, data]) => data);
  same(done.map(data => [data.reason, data.uncertain ?? false, data.late ?? false]), [['aborted', true, false], ['turn_complete', false, true]]);
  for (const listener of sockets[0].listeners) listener({ data: turnComplete('m1') });
  assert.equal(events.filter(([name]) => name === 'done').length, 2, 'told once');
});

// A follow-up turn names its chat in the request body; its stream carries no line with the chat id before it is cut
// (live 23.12: every turn after the first went unseen).
const withoutChatId = SSE.split('\n').filter(line => !line.includes(CHAT)).join('\n');

test('a follow-up turn takes its chat from the request body when the stream never names it', async () => {
  assert.ok(!withoutChatId.includes(CHAT));
  const { events, context } = load(async () => new Response(withoutChatId, { status: 200 }));
  vm.runInContext(`fetch('/backend-api/f/conversation', {method: 'POST', body: JSON.stringify({conversation_id: '${CHAT}', messages: []})})`, context);
  await settle(events, 'answer');
  const names = events.map(([name]) => name);
  assert.deepEqual(names.slice(0, 2), ['ready', 'conversation'], names.join());
  same([events[1][1].conversationId], [CHAT]);
  const answer = events.find(([name]) => name === 'answer')[1];
  assert.equal(answer.conversationId, CHAT);
  assert.equal(answer.complete, true);
});

test('a follow-up turn whose stream was cut still ends by the turn-complete frame, naming the message', async () => {
  let pulls = 0;
  const cut = withoutChatId.split('\n').filter(line => !line.includes('[DONE]') && !line.includes('message_stream_complete')).join('\n');
  const body = new ReadableStream({ pull(controller) { if (pulls++ === 0) controller.enqueue(new TextEncoder().encode(cut + '\n')); else controller.error(new Error('aborted')); } });
  const { events, context, sockets } = load(async () => ({ ok: true, status: 200, clone() { return this; }, body }));
  vm.runInContext("new WebSocket('wss://ws.chatgpt.com/x')", context);
  vm.runInContext(`fetch('/backend-api/f/conversation', {method: 'POST', body: JSON.stringify({conversation_id: '${CHAT}'})})`, context);
  await settle(events, 'stream_end');
  const answer = events.find(([name]) => name === 'answer')[1];
  const frame = JSON.stringify([{ topic_id: 'conversations', payload: { type: 'conversation-turn-complete', payload: { conversation_id: CHAT, current_message_id: answer.messageId } } }]);
  for (const listener of sockets[0].listeners) listener({ data: frame });
  const done = events.find(([name]) => name === 'done')[1];
  same([done.reason, done.currentMessageId], ['turn_complete', answer.messageId]);
});

test('the chat of a request body: a follow-up names it, a new chat, a bad body or a foreign id does not', () => {
  const { context } = load();
  const chat = context.__bezbrowserChatgptNetworkBodyChat;
  same([chat(JSON.stringify({ conversation_id: CHAT })), chat(JSON.stringify({ conversation_id: null })), chat('not json'), chat(undefined), chat(JSON.stringify({ conversation_id: 'x' })), chat(new Uint8Array(3))], [CHAT, null, null, null, null, null]);
});

const requestBody = (chat, id = 'cc25ccfd-1e14-4ddd-8da5-9eb94ee2afc8', text = 'second prompt') =>
  JSON.stringify({ conversation_id: chat, messages: [{ id, author: { role: 'user' }, content: { content_type: 'text', parts: [text, { asset_pointer: 'x' }] } }] });

// Live 24.12, the summarizer of the autopilot: "Failed to fetch", while the site had the question and answered it.
test('a request that failed without a response is a cut turn of its chat with an unconfirmed prompt', async () => {
  const { events, context, sockets } = load(async () => { throw new TypeError('Failed to fetch'); });
  vm.runInContext("new WebSocket('wss://ws.chatgpt.com/x')", context);
  const post = body => vm.runInContext(`fetch('/backend-api/f/conversation', {method: 'POST', body: ${JSON.stringify(body)}}).catch(() => {})`, context);
  post(requestBody(CHAT));
  await settle(events, 'done');
  same(events.map(([name]) => name), ['ready', 'error', 'conversation', 'prompt', 'done']);
  same(events[1][1], { message: 'Failed to fetch' });
  same([events[2][1].conversationId, events[3][1].text, events[3][1].unconfirmed], [CHAT, 'second prompt', true]);
  same(events[4][1], { conversationId: CHAT, reason: 'aborted', uncertain: true }, 'at once: a running chat is not read');
  const frame = JSON.stringify([{ topic_id: 'conversations', payload: { type: 'conversation-turn-complete', payload: { conversation_id: CHAT, current_message_id: 'a1' } } }]);
  for (const listener of sockets[0].listeners) listener({ data: frame });
  same(events.at(-1), ['done', { conversationId: CHAT, reason: 'turn_complete', currentMessageId: 'a1', uncertain: true }], 'nobody read the answer: the page is asked');
  // A new chat has no id yet: only the failure is told.
  const count = events.length;
  post(requestBody(undefined));
  await new Promise(resolve => setTimeout(resolve, 20));
  same(events.slice(count).map(([name]) => name), ['error']);
});

test('a follow-up turn reports its prompt, with the id the page gave it, before any line of the stream', async () => {
  const { events, context } = load(async () => new Response(withoutChatId, { status: 200 }));
  vm.runInContext(`fetch('/backend-api/f/conversation', {method: 'POST', body: ${JSON.stringify(requestBody(CHAT))}})`, context);
  await settle(events, 'answer');
  const names = events.map(([name]) => name);
  assert.deepEqual(names.slice(0, 3), ['ready', 'conversation', 'prompt'], names.join());
  const prompt = events[2][1];
  same([prompt.conversationId, prompt.messageId, prompt.text, prompt.part, prompt.parts], [CHAT, 'cc25ccfd-1e14-4ddd-8da5-9eb94ee2afc8', 'second prompt', 1, 1]);
  assert.equal(names.filter(name => name === 'prompt').length, 1, 'once');
});

test('a new chat reports the prompt of the request body, not a guess from the stream, once the stream names the chat', async () => {
  const { events, context } = load(async () => new Response(SSE, { status: 200 }));
  vm.runInContext(`fetch('/backend-api/f/conversation', {method: 'POST', body: ${JSON.stringify(requestBody(null, 'body-prompt-id', 'the typed text'))}})`, context);
  await settle(events, 'done');
  const prompts = events.filter(([name]) => name === 'prompt');
  assert.equal(prompts.length, 1);
  same([prompts[0][1].messageId, prompts[0][1].text], ['body-prompt-id', 'the typed text']);
});

test('the prompt of a request body: the user message, its text parts joined; nothing for a body without one', () => {
  const { context } = load();
  const prompt = context.__bezbrowserChatgptNetworkBodyPrompt;
  same(prompt(requestBody(CHAT, 'id-1', 'hello')), { id: 'id-1', text: 'hello' });
  same([prompt('{}'), prompt('nope'), prompt(undefined), prompt(JSON.stringify({ messages: [{ id: 'x', author: { role: 'assistant' }, content: { parts: ['t'] } }] }))], [null, null, null, null]);
});


// Live 23.12 on pro100: the page's own data holds the whole answer in the FIRST (final) message, a3272d06 (918 characters, ends in
// ГОТОВО, finished, end_turn true), and the thoughts message 2e544037 that the stream opens in between is empty: a message without
// `parts` takes none of the patches that follow.
test('a thoughts message opened in the middle of an answer takes none of its patches: the answer stays whole in the final message', () => {
  const { api } = load();
  const events = api.answerEvents(CHAT, reduce(api, PRO_SSE));
  same(events.map(([, data]) => [data.messageId.slice(0, 8), data.channel, data.complete]), [['a3272d06', 'final', true]]);
  const text = events.map(([, data]) => data.text).join('');
  assert.ok(text.startsWith('1. строка 1 — солнце'), text.slice(0, 30));
  assert.ok(text.endsWith('40. строка 40 — рассвет\n\nГОТОВО'));
  assert.ok(text.includes('11. строка 11 — звезда'), 'the line that the stream cut in two is whole');
});

test('the messages of a stream that carry no text are listed, so that a done naming one of them can be told from a cut answer', () => {
  const { api } = load();
  same(api.silentMessages(reduce(api, PRO_SSE)).map(id => id.slice(0, 8)), ['04bb8908', 'f080a68d', '74f69d68', '2e544037']);
});

test('a stream that errors says why, and a stream that does not end says so with the state of the page', async () => {
  const failing = new ReadableStream({ pull(controller) { controller.error(new TypeError('network error')); } });
  const first = load(async () => ({ ok: true, status: 200, clone() { return this; }, body: failing }));
  vm.runInContext("fetch('/backend-api/f/conversation', {method: 'POST'})", first.context);
  await settle(first.events, 'stream_end');
  const failure = first.events.find(([name]) => name === 'stream_error')[1];
  same([failure.name, failure.message], ['TypeError', 'network error']);
  const hanging = new ReadableStream({ pull() { return new Promise(() => {}); } });
  const second = load(async () => ({ ok: true, status: 200, clone() { return this; }, body: hanging }));
  vm.runInContext("fetch('/backend-api/f/conversation', {method: 'POST'})", second.context);
  await settle(second.events, 'stream_stalled');
  assert.equal(second.events.find(([name]) => name === 'stream_stalled')[1].after_ms, 30);
});

test('an abort after a whole answer is the normal end of a turn and says nothing; an abort without one says why', async () => {
  const cut = lines(SSE).filter(line => !line.includes('[DONE]') && !line.includes('message_stream_complete')).join('\n');
  let pulls = 0;
  const body = new ReadableStream({ pull(controller) { if (pulls++ === 0) controller.enqueue(new TextEncoder().encode(cut + '\n')); else controller.error(new DOMException('BodyStreamBuffer was aborted', 'AbortError')); } });
  const { events, context } = load(async () => ({ ok: true, status: 200, clone() { return this; }, body }));
  vm.runInContext("fetch('/backend-api/f/conversation', {method: 'POST'})", context);
  await settle(events, 'stream_end');
  assert.ok(events.some(([name, data]) => name === 'answer' && data.complete), 'the answer is whole');
  assert.ok(!events.some(([name]) => name === 'stream_error'), 'no error for the normal end');
});

// Bridge 0.8.6: a save for the lease and the tab injects the script into the loaded page, and a save again (a new lease, a
// re-save) can inject it a second time into the same document: the second copy must stay silent (no second `ready`, no wrapped
// fetch twice, so no duplicate conversation/answer/done).
test('a second copy of the script in the same document does nothing', () => {
  const { events, context } = load();
  const ready = () => events.filter(([name]) => name === 'ready').length;
  assert.equal(ready(), 1);
  const wrapped = vm.runInContext('fetch', context);
  vm.runInContext(SCRIPT, context);
  assert.equal(ready(), 1, 'no second ready');
  assert.equal(vm.runInContext('fetch', context), wrapped, 'fetch is not wrapped twice');
});

test('the lists the page loads for itself name the chats and the Dots, without a request of ours', async () => {
  const chat = (id, extra = {}) => ({ id, title: 'Чат', create_time: '2026-12-01T00:00:00Z', update_time: '2026-12-24T10:00:00Z', is_archived: false, conversation_origin: null, snippet: 'секрет', ...extra });
  const other = CHAT.replace('6b2b', '6b2c');
  const dot = `${'a'.repeat(64)}~${'b'.repeat(32)}`;
  // On some accounts (live: maha) the prefix of a Dot is a UUID.
  const uuidDot = `${CHAT}~${'d'.repeat(32)}`;
  const bodies = {
    '/backend-api/conversations?offset=0&limit=20': { items: [chat(CHAT), chat(other, { is_archived: true }), chat('bad')], total: 3 },
    '/backend-api/pins': [{ item_type: 'conversation', item: chat(other, { title: ' ' }) }],
    '/backend-api/tbo?limit=10': { items: [{ id: dot, title: 'Точка', is_primary: true, status: 'active' }, { id: dot.replace('b', 'c'), status: 'deleted' }, { id: 'b'.repeat(129) }] },
    '/backend-api/tbo': { items: [{ id: uuidDot, title: null, is_primary: true, status: 'active' }] },
    '/backend-api/tbo/one': { items: [{ id: dot }] },
  };
  const asked = [];
  const { events, context } = load(async href => { asked.push(href); return new Response(JSON.stringify(bodies[href])); });
  context.paths = Object.keys(bodies);
  const own = await vm.runInContext('Promise.all(paths.map(path => fetch(path).then(r => r.json())))', context);
  assert.equal(own[0].total, 3, 'the page still reads its own body');
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.deepEqual(asked, Object.keys(bodies));
  same(events.filter(([name]) => name === 'chats').map(([, data]) => data.chats).sort((a, b) => JSON.stringify(a) < JSON.stringify(b) ? -1 : 1), [
    [{ dot: uuidDot, title: null, primary: true }],
    [{ dot, title: 'Точка', primary: true }],
    [{ id: CHAT, title: 'Чат', at: '2026-12-24T10:00:00Z', origin: null }],
    [{ id: other, title: null, at: '2026-12-24T10:00:00Z', origin: null }],
  ]);
});

test('a list that is not what we know is silence, and a long one comes in pages', async () => {
  const { events, context } = load(async () => new Response('<html>'));
  await vm.runInContext("fetch('/backend-api/conversations')", context);
  await vm.runInContext("fetch('/backend-api/conversations', {method: 'POST'})", context);
  await new Promise(resolve => setTimeout(resolve, 20));
  same(events.filter(([name]) => name !== 'ready'), []);
  const chatEvents = context.__bezbrowserChatgptNetworkChats;
  for (const body of [null, 5, {}, { items: {} }, { items: [null, 7, {}] }]) same(chatEvents(body, false), []);
  const many = Array.from({ length: 120 }, (_, n) => ({ id: CHAT.slice(0, -3) + String(n).padStart(3, '0') }));
  same(chatEvents({ items: many }, false).map(([, data]) => data.chats.length), [50, 50, 20]);
});

// Live 24.12: a fresh document gets the first page of the sidebar inside its HTML, not with a request. The site streams it as
// `streamController.enqueue("P21:[…]\n")`: the arrays of all lines are one table, an object names its keys and values by place.
test('the list that comes inside the HTML names the chats too', () => {
  const other = CHAT.replace('6b2b', '6b2c');
  const enqueue = text => ({ textContent: `window.__reactRouterContext.streamController.enqueue(${JSON.stringify(text)});` });
  const first = [{ _1: 2 }, 'loaderData', { _3: 4 }, 'root', 'x', 'P21'];
  // Places 6…: the list, its keys and two chats; -5 is null.
  const list = [{ _7: 8 }, 'items', [9, 10], { _11: 12, _13: 14, _15: 16, _17: 18, _19: -5 }, { _11: 20, _13: 21, _15: 16, _17: 22 },
    'id', CHAT, 'title', 'Чат "в кавычках"', 'update_time', '2026-12-24T10:00:00Z', 'is_archived', false, 'conversation_origin', other, 'Старый', true];
  const whole = JSON.stringify(first) + '\nP21:' + JSON.stringify(list) + '\nP22:7\n';
  const scripts = [{ textContent: 'var a = "enqueue"' }, enqueue(whole.slice(0, 90)), enqueue(whole.slice(90)), { textContent: 'window.__reactRouterContext.streamController.enqueue(' }];
  const listeners = [];
  const document = { readyState: 'loading', scripts: [], addEventListener: (name, fn) => listeners.push([name, fn]) };
  const { events } = load(undefined, { document });
  const chats = () => events.filter(([name]) => name === 'chats').map(([, data]) => data.chats);
  same(chats(), [], 'the HTML is still coming');
  document.scripts = scripts;
  for (const [name, fn] of listeners) if (name === 'DOMContentLoaded') fn();
  const expected = [[{ id: CHAT, title: 'Чат "в кавычках"', at: '2026-12-24T10:00:00Z', origin: null }]];
  same(chats(), expected);
  const late = load(undefined, { document: { readyState: 'complete', scripts } });
  same(late.events.filter(([name]) => name === 'chats').map(([, data]) => data.chats), expected, 'a script saved into a loaded page reads it at once');
});
