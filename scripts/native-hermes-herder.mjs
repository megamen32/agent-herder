import { spawn } from 'node:child_process';
import { mkdirSync } from 'node:fs';
import assert from 'node:assert/strict';

// Drives the Rust AHAP adapter (herder_hermes_ahap) in CLI job mode over JSON-RPC stdio.
const bin = process.env.HERDER_HERMES_AHAP_BIN || '/fixture/herder_hermes_ahap';
const stateDir = '/work/ahap-state';
mkdirSync(stateDir, { recursive: true });
const child = spawn(bin, [], {
  env: {
    ...process.env,
    AHAP_VERSION: '0.1',
    AHAP_HARNESS: 'hermes',
    AHAP_ROLE: 'adapter',
    HERMES_AHAP_STATE: stateDir,
    HERMES_AHAP_MODE: 'job',
    AHAP_EVENT_DELIVERY: 'push',
    HERMES_BIN: '/home/roomhacker/.hermes/hermes-agent/venv/bin/hermes',
    HERMES_HEALTH_PROVIDER: 'custom',
    HERMES_HEALTH_REASONING: 'low',
    HERMES_HEALTH_TOOLSETS: 'terminal',
  },
  stdio: ['pipe', 'pipe', 'pipe'],
});
child.stderr.on('data', () => {});

const pending = new Map();
const events = [];
let buffer = '';
let nextId = 1;
child.stdout.on('data', chunk => {
  buffer += chunk;
  for (let end = buffer.indexOf('\n'); end >= 0; end = buffer.indexOf('\n')) {
    const line = buffer.slice(0, end);
    buffer = buffer.slice(end + 1);
    if (!line.trim()) continue;
    const frame = JSON.parse(line);
    if (frame.method === 'event') {
      events.push(frame.params);
      continue;
    }
    const waiter = pending.get(frame.id);
    assert.ok(waiter, `unexpected response id ${frame.id}`);
    pending.delete(frame.id);
    if (frame.error) waiter.reject(new Error(JSON.stringify(frame.error)));
    else waiter.resolve(frame.result);
  }
});
child.on('exit', () => {
  for (const waiter of pending.values()) waiter.reject(new Error('adapter exited'));
  pending.clear();
});

const call = (method, params = {}) => new Promise((resolve, reject) => {
  const id = `req_${nextId++}`;
  pending.set(id, { resolve, reject });
  child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
});

const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
try {
  const initialized = await call('initialize', { ahapVersion: '0.1', harness: 'hermes' });
  assert.equal(initialized.capabilities.cancelByInput, true);
  await call('init');
  await call('subscribeEvents');
  const create = name => call('createSession', { options: { name, cwd: '/work' } });
  const send = (id, inputId, message) => call('sendMessage', { id, options: { inputId, message } });
  const completed = await create('isolated-hermes-history');
  assert.equal((await send(completed.id, 'history', 'Reply with the test token.')).ok, true);
  let state;
  for (let i = 0; i < 120; i++) {
    await delay(250);
    state = await call('getSession', { id: completed.id });
    if (state.status !== 'running') break;
  }
  assert.equal(state.status, 'stopped');
  const transcript = await call('getTranscript', { id: completed.id });
  assert.ok(transcript.includes('HERDER_TEST_MODEL_OK'));
  const archive = await call('getRawTranscript', { id: completed.id });
  assert.equal(archive.complete, false);
  assert.ok(Buffer.from(archive.bytes_base64, 'base64').toString().includes('HERDER_TEST_MODEL_OK'));
  assert.ok(events.some(e => e.sessionId === completed.id && e.completionState?.outcome === 'completed'));

  const stopped = await create('isolated-hermes-stop');
  assert.equal((await send(stopped.id, 'current', 'HERDER_TEST_DELAYED_TURN')).ok, true);
  for (let i = 0; i < 100; i++) {
    if (events.some(e => e.sessionId === stopped.id && e.kind === 'message.updated')) break;
    await delay(100);
  }
  assert.ok(events.some(e => e.sessionId === stopped.id && e.kind === 'message.updated'));
  const cancel = inputMessageId => call('cancelTurn', { id: stopped.id, inputMessageId });
  assert.equal((await cancel('stale')).cancelled, false);
  assert.equal((await call('getSession', { id: stopped.id })).status, 'running');
  assert.deepEqual(await cancel('current'), { sessionId: stopped.id, inputMessageId: 'current', cancelled: true });
  assert.equal((await call('getSession', { id: stopped.id })).status, 'stopped');
  const terminal = events.filter(e => e.sessionId === stopped.id && e.completionState);
  assert.equal(terminal.length, 1);
  assert.equal(terminal[0].completionState.outcome, 'stopped');
  assert.equal(terminal[0].completionState.turnId, 'current');
  console.log(JSON.stringify({ history: 'confirmed', wrongInput: 'untouched', stop: 'confirmed', terminal: terminal[0] }));
} finally {
  try {
    await call('shutdown');
  } finally {
    child.stdin.end();
  }
}
