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

await call('initialize', { ahapVersion: '0.1', harness: 'hermes' });
await call('subscribeEvents', {});
const created = await call('createSession', { options: { name: 'isolated-hermes-l13', cwd: '/work' } });
const accepted = await call('sendMessage', { id: created.id, options: { message: 'Reply with the test token.' } });
assert.equal(accepted.ok, true);
let state;
for (let i = 0; i < 120; i++) {
  await new Promise(r => setTimeout(r, 250));
  state = await call('getSession', { id: created.id });
  if (state.status !== 'running') break;
}
const transcript = await call('getTranscript', { id: created.id });
await call('shutdown', {});
child.stdin.end();
console.log(JSON.stringify({ session: created.id, status: state.status, transcript, accepted, events }));
assert.equal(state.status, 'stopped');
assert.ok(events.some(event => event.kind === 'turn.completed' && event.nativeType === 'cli-completed'));
assert.ok(JSON.stringify(transcript).includes('HERDER_TEST_MODEL_OK'));
