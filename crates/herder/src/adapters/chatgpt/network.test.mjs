import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {setImmediate as tick} from 'node:timers/promises';
import vm from 'node:vm';
import {test} from 'node:test';

const source = await readFile(new URL('./network.js', import.meta.url), 'utf8');
const validId = value => typeof value === 'string' && /^[a-zA-Z0-9_-]{1,128}$/.test(value);
const prompt = 'Reply exactly: PONG 🦀';
const input = 'user-1';
const chat = 'chat-1';
const post = (overrides = {}) => ({
  action: 'next', parent_message_id: 'parent-1',
  messages: [{id: input, author: {role: 'user'}, content: {content_type: 'text', parts: [prompt]}}],
  ...overrides,
});
const frame = value => 'data: ' + JSON.stringify(value) + '\n\n';
const assistant = (parent = input) => ({
  conversation_id: chat, message: {id: 'assistant-1', author: {role: 'assistant'},
    metadata: {parent_id: parent}, status: 'in_progress',
    content: {content_type: 'text', parts: ['']}},
});
const bytes = value => new TextEncoder().encode(value);

function response(text, split = 65536, status = 200) {
  const data = bytes(text);
  return new Response(new ReadableStream({
    start(controller) {
      for (let i = 0; i < data.length; i += split) controller.enqueue(data.slice(i, i + split));
      controller.close();
    },
  }), {status});
}

function fixture(t, options = {}) {
  const calls = [];
  let current = true;
  const context = vm.createContext({
    document: {}, location: {origin: 'https://chatgpt.com', pathname: '/'},
    URL, Request, Response, TextDecoder, TextEncoder, setTimeout, clearTimeout,
    fetch: function (...args) {
      const result = options.fetch
        ? options.fetch(...args)
        : Promise.resolve(response(options.stream ?? frame(assistant()), options.split, options.status));
      calls.push({receiver: this, args, result});
      return result;
    },
  });
  const original = context.fetch;
  const witness = {clicked: 0};
  const observe = vm.runInContext('(' + source + ')', context);
  const observer = observe({id: null, text: prompt, ticket: 'ticket-1', scope: 'scope'},
    witness, validId, () => current);
  assert.ok(observer);
  t.after(() => observer.stop());
  return {
    context, witness, observer, calls, original,
    detach() { current = false; },
    start() { assert.equal(observer.start(), true); witness.clicked = Date.now(); },
    send(body = post(), init = {}) {
      return context.fetch('/backend-api/f/conversation', {
        method: 'POST', body: JSON.stringify(body), ...init,
      });
    },
    snapshot() { return JSON.parse(JSON.stringify(observer.snapshot())); },
  };
}

async function settle(f) {
  for (let i = 0; i < 30; i++) await tick();
  return f.snapshot();
}

test('split UTF-8/SSE observes accepted input without waiting for a terminal final', async t => {
  const stream = ': heartbeat\r\n\r\n' + frame(assistant()) + frame({type: 'metadata', note: '🦀'});
  const f = fixture(t, {stream, split: 3});
  f.start();
  const result = f.send();
  assert.equal(result, f.calls[0].result, 'the original promise is returned');
  assert.equal(await (await result).text(), stream, 'the site still consumes its original response');
  assert.deepEqual(await settle(f), {state: 'accepted', id: chat, messageId: input});
  assert.equal(f.calls.length, 1);
  assert.equal(f.observer.seal(), true);
  assert.equal(f.context.fetch, f.original);
  assert.deepEqual(f.snapshot(), {state: 'accepted', id: chat, messageId: input});
});

test('the initial full delta object correlates a matching echoed user', async t => {
  const stream = 'event: delta\n' + frame({p: '', o: 'add', v: {
    conversation_id: chat,
    message: {id: input, author: {role: 'user'}, content: {content_type: 'text', parts: [prompt]}},
  }}) + frame('[unused]');
  const f = fixture(t, {stream: stream.replace(frame('[unused]'), 'data: [DONE]\n\n'), split: 1});
  f.start();
  await (await f.send()).text();
  assert.deepEqual(await settle(f), {state: 'accepted', id: chat, messageId: input});
});

test('unsupported delta operations cannot attest input or conversation identity', async t => {
  const proofs = [
    {p: '', v: assistant()},
    {p: '/message', v: assistant().message},
    {p: '/conversation_id', v: chat},
    {p: '/message/metadata/parent_id', v: input},
  ];
  for (const proof of proofs) {
    for (const operation of ['remove', 'append', 'unknown', null]) {
      const f = fixture(t, {stream: frame(assistant()) + frame({...proof, o: operation})});
      f.start();
      await (await f.send()).text();
      assert.deepEqual(await settle(f), {state: 'unknown'});
      assert.equal(f.calls.length, 1);
    }
  }
});

test('admission can be read while the assistant stream remains open and sealing preserves the original stream', async t => {
  let controller;
  const first = frame(assistant());
  const last = 'data: [DONE]\n\n';
  const f = fixture(t, {fetch: () => Promise.resolve(new Response(new ReadableStream({
    start(value) { controller = value; value.enqueue(bytes(first)); },
  })))});
  f.start();
  const siteResponse = await f.send();
  assert.deepEqual(await settle(f), {state: 'accepted', id: chat, messageId: input});
  assert.equal(f.observer.seal(), true);
  controller.enqueue(bytes(last));
  controller.close();
  assert.equal(await siteResponse.text(), first + last);
  assert.deepEqual(f.snapshot(), {state: 'accepted', id: chat, messageId: input});
  assert.equal(f.calls.length, 1);
});

test('Request bodies are cloned and the original arguments, receiver and body remain usable', async t => {
  const f = fixture(t);
  const originalBody = JSON.stringify(post());
  const request = new Request('https://chatgpt.com/backend-api/conversation', {
    method: 'POST', body: originalBody, headers: {authorization: 'Bearer request-secret'},
  });
  const receiver = {name: 'site receiver'};
  f.start();
  const result = f.context.fetch.call(receiver, request);
  assert.equal(f.calls[0].receiver, receiver);
  assert.equal(f.calls[0].args[0], request);
  const siteResponse = await result;
  assert.equal(await siteResponse.text(), frame(assistant()));
  assert.equal(await request.text(), originalBody);
  assert.deepEqual(await settle(f), {state: 'accepted', id: chat, messageId: input});
  assert.equal(f.calls.length, 1);
});

test('Request cloning precedes the original fetch synchronously consuming its body', async t => {
  const originalBody = JSON.stringify(post());
  let consumed;
  const f = fixture(t, {fetch: request => {
    consumed = request.text();
    return consumed.then(() => response(frame(assistant())));
  }});
  const request = new Request('https://chatgpt.com/backend-api/conversation', {
    method: 'POST', body: originalBody,
  });
  f.start();
  const result = f.context.fetch(request);
  assert.equal(request.bodyUsed, true, 'the original fetch consumed the original Request');
  assert.equal(result, f.calls[0].result);
  assert.equal(await (await result).text(), frame(assistant()));
  assert.equal(await consumed, originalBody);
  assert.deepEqual(await settle(f), {state: 'accepted', id: chat, messageId: input});
  assert.equal(f.calls.length, 1);
});

function tracedResponse(status = 200) {
  const value = response(frame(assistant()), 65536, status);
  const counts = {clones: 0, cancels: 0};
  const clone = value.clone.bind(value);
  value.clone = () => {
    counts.clones++;
    const copy = clone();
    const cancel = copy.body.cancel.bind(copy.body);
    const getReader = copy.body.getReader.bind(copy.body);
    copy.body.cancel = (...args) => { counts.cancels++; return cancel(...args); };
    copy.body.getReader = (...args) => {
      const reader = getReader(...args);
      const cancelReader = reader.cancel.bind(reader);
      reader.cancel = (...args) => { counts.cancels++; return cancelReader(...args); };
      return reader;
    };
    return copy;
  };
  return {value, counts};
}

test('invalid requests and non-success responses release every response clone', async t => {
  for (const [body, status] of [[{}, 200], [post(), 429]]) {
    const traced = tracedResponse(status);
    const f = fixture(t, {fetch: () => Promise.resolve(traced.value)});
    f.start();
    assert.equal(await (await f.send(body)).text(), frame(assistant()));
    assert.deepEqual(await settle(f), {state: 'unknown'});
    f.observer.stop();
    assert.equal(traced.counts.cancels, traced.counts.clones);
    if (status === 429) assert.equal(traced.counts.clones, 1);
    assert.equal(f.calls.length, 1);
  }
});

test('stopping while a Request body is pending releases its pending response clone', async t => {
  let controller;
  const request = new Request('https://chatgpt.com/backend-api/conversation', {
    method: 'POST', duplex: 'half', body: new ReadableStream({
      start(value) { controller = value; },
    }),
  });
  const traced = tracedResponse();
  const f = fixture(t, {fetch: () => Promise.resolve(traced.value)});
  f.start();
  const result = f.context.fetch(request);
  await settle(f);
  assert.equal(traced.counts.clones, 1);
  assert.equal(traced.counts.cancels, 0);
  f.observer.stop();
  assert.equal(traced.counts.cancels, 1);
  controller.enqueue(bytes(JSON.stringify(post())));
  controller.close();
  assert.equal(await request.text(), JSON.stringify(post()));
  assert.equal(await (await result).text(), frame(assistant()));
  assert.deepEqual(await settle(f), {state: 'unknown'});
  assert.equal(f.calls.length, 1);
});

test('a bare conversation ID and HTTP 200 do not prove admission', async t => {
  const f = fixture(t, {stream: frame({conversation_id: chat}) + 'data: [DONE]\n\n'});
  f.start();
  await (await f.send()).text();
  assert.deepEqual(await settle(f), {state: 'unknown'});
});

test('metadata followed by an error remains unknown without exporting error text', async t => {
  const f = fixture(t, {stream: frame({conversation_id: chat}) +
    frame({error: {message: 'Bearer response-secret', token: 'private'}})});
  f.start();
  await (await f.send()).text();
  const value = await settle(f);
  assert.deepEqual(value, {state: 'unknown'});
  assert.doesNotMatch(JSON.stringify(value), /secret|private|Bearer/);
  assert.equal(f.calls.length, 1);
});

test('conflicting conversation IDs cannot produce a receipt', async t => {
  const f = fixture(t, {stream: frame(assistant()) + frame({conversation_id: 'other-chat'})});
  f.start();
  await (await f.send()).text();
  assert.deepEqual(await settle(f), {state: 'unknown'});
});

test('conflicting user echoes and assistant parent IDs remain unknown', async t => {
  for (const stream of [
    frame({...assistant(), message: {id: 'other-user', author: {role: 'user'}}}),
    frame(assistant('other-user')),
    frame({...assistant(), message: {...assistant().message, parent_id: 'other-user'}}),
    frame(assistant()) + 'event: delta\n' + frame({p: '/message/metadata/parent_id', o: 'replace', v: 'other-user'}),
  ]) {
    const f = fixture(t, {stream});
    f.start();
    await (await f.send()).text();
    assert.deepEqual(await settle(f), {state: 'unknown'});
  }
});

test('two matching POSTs are ambiguous and neither is replayed by the observer', async t => {
  const f = fixture(t);
  f.start();
  const replies = await Promise.all([f.send(), f.send()]);
  await Promise.all(replies.map(value => value.text()));
  assert.deepEqual(await settle(f), {state: 'unknown'});
  assert.equal(f.calls.length, 2, 'only the two calls made by the site');
});

test('no matching POST stays pending; prepare and unrelated requests cannot attest admission', async t => {
  const f = fixture(t);
  assert.equal(f.calls.length, 0, 'installing the observer issues no request');
  f.start();
  await f.context.fetch('/api/auth/session');
  await f.context.fetch('/backend-api/conversation', {method: 'POST', body: JSON.stringify({action: 'prepare'})});
  await f.context.fetch('/backend-api/conversation/init', {method: 'POST', body: '{}'});
  assert.deepEqual(await settle(f), {state: 'pending'});
  assert.equal(f.calls.length, 3);
});

test('a submission before the authorized click is never an accepted proof', async t => {
  const f = fixture(t);
  await f.send();
  assert.deepEqual(await settle(f), {state: 'unknown'});
  assert.equal(f.observer.start(), false);
});

test('Request-shaped preparation is explicitly unsupported and stays unknown', async t => {
  const f = fixture(t);
  const request = new Request('https://chatgpt.com/backend-api/conversation', {
    method: 'POST', body: JSON.stringify({action: 'prepare'}),
  });
  await (await f.context.fetch(request)).text();
  assert.deepEqual(await settle(f), {state: 'unknown'});
  assert.equal(f.observer.start(), false);
  assert.equal(f.calls.length, 1);
});

test('existing conversation, wrong text, non-text parts and attachments fail closed', async t => {
  for (const body of [
    post({conversation_id: 'old-chat'}),
    post({history_and_training_disabled: true}),
    post({messages: [{...post().messages[0], content: {content_type: 'text', parts: ['other prompt']}}]}),
    post({messages: [{...post().messages[0], content: {content_type: 'text', parts: [{text: prompt}]}}]}),
    post({messages: [{...post().messages[0], metadata: {attachments: [{id: 'file-1'}]}}]}),
    post({messages: [...post().messages, ...post().messages]}),
  ]) {
    const f = fixture(t);
    f.start();
    await (await f.send(body)).text();
    assert.deepEqual(await settle(f), {state: 'unknown'});
    assert.equal(f.calls.length, 1);
  }
});

test('HTTP errors and failed response streams remain unknown', async t => {
  const http = fixture(t, {status: 429});
  http.start();
  await http.send();
  assert.deepEqual(await settle(http), {state: 'unknown'});
  const broken = fixture(t, {fetch: () => Promise.resolve(new Response(new ReadableStream({
    start(controller) { controller.enqueue(bytes(frame({conversation_id: chat}))); controller.error(new Error('stream ended')); },
  })))});
  broken.start();
  await broken.send();
  assert.deepEqual(await settle(broken), {state: 'unknown'});
});

test('rejected and synchronously throwing fetch retain the original behavior without retries', async t => {
  const rejection = new Error('original rejection');
  const f = fixture(t, {fetch: () => Promise.reject(rejection)});
  f.start();
  await assert.rejects(f.send(), error => error === rejection);
  assert.deepEqual(await settle(f), {state: 'unknown'});
  assert.equal(f.calls.length, 1);
  const sync = fixture(t, {fetch: () => { throw rejection; }});
  sync.start();
  assert.throws(() => sync.send(), error => error === rejection);
  assert.deepEqual(sync.snapshot(), {state: 'unknown'});
});

test('document, account binding or fetch replacement invalidates pending evidence', async t => {
  for (const change of [
    f => f.detach(),
    f => { f.context.document = {}; },
    f => { f.context.location.origin = 'https://example.com'; },
    f => { f.context.fetch = () => Promise.resolve(response('')); },
  ]) {
    const f = fixture(t);
    f.start();
    await f.send();
    change(f);
    assert.deepEqual(await settle(f), {state: 'unknown'});
  }
});

test('bounded parsing rejects oversized requests and unterminated SSE events', async t => {
  const large = fixture(t);
  large.start();
  await large.send(post({extra: 'x'.repeat(128 * 1024)}));
  assert.deepEqual(await settle(large), {state: 'unknown'});
  const event = fixture(t, {stream: 'data: ' + 'x'.repeat(70 * 1024)});
  event.start();
  await event.send();
  assert.deepEqual(await settle(event), {state: 'unknown'});
  const partial = fixture(t, {stream: 'data: ' + JSON.stringify(assistant())});
  partial.start();
  await partial.send();
  assert.deepEqual(await settle(partial), {state: 'unknown'});
});

test('headers and raw response metadata are not read or exported', async t => {
  const raw = {...assistant(), accessToken: 'response-private', metadata: {cookie: 'cookie-private'}};
  const f = fixture(t, {stream: frame(raw)});
  const headers = new Proxy({}, {get() { throw new Error('headers must not be read'); }});
  f.start();
  await f.send(post({accessToken: 'request-private'}), {headers});
  const result = await settle(f);
  assert.deepEqual(result, {state: 'accepted', id: chat, messageId: input});
  assert.doesNotMatch(JSON.stringify(result), /private|headers|accessToken|cookie/);
});
