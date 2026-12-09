import { createServer } from 'node:http';
import assert from 'node:assert/strict';
import { test } from 'vitest';
import { noticePlaceNativeFetch } from '../src/automation/v1-noticeplace-native-fetch.js';

async function fixture(handler, run) {
  const server = createServer(handler);
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const base = `http://127.0.0.1:${server.address().port}`;
  try { await run(base); }
  finally {
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  }
}

test('preserves canonical Host and native authorization on loopback', async () => {
  let observed;
  await fixture(async (req, res) => {
    let body = '';
    for await (const chunk of req) body += chunk;
    observed = { host: req.headers.host, auth: req.headers.authorization, method: req.method, body };
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify({ ok: true }));
  }, async base => {
    const response = await noticePlaceNativeFetch(`${base}/mcp`, {
      method: 'POST', headers: { Host: 'agent.bezrabotnyi.com', Authorization: 'Bearer fixture-only', 'content-type': 'application/json' },
      body: '{"jsonrpc":"2.0"}', redirect: 'error',
    });
    assert.deepEqual(await response.json(), { ok: true });
    assert.deepEqual(observed, { host: 'agent.bezrabotnyi.com', auth: 'Bearer fixture-only', method: 'POST', body: '{"jsonrpc":"2.0"}' });
  });
});

test('never follows a redirect with credentials', async () => {
  let requests = 0;
  await fixture((req, res) => {
    requests++;
    res.writeHead(302, { Location: '/elsewhere' });
    res.end();
  }, async base => {
    await assert.rejects(noticePlaceNativeFetch(`${base}/mcp`, { headers: { Authorization: 'Bearer fixture-only' }, redirect: 'error' }));
    assert.equal(requests, 1);
  });
});

test('honors an aborted read without retrying', async () => {
  let requests = 0;
  let observed!: () => void;
  const arrived = new Promise<void>(resolve => { observed = resolve; });
  const controller = new AbortController();
  await fixture(() => { requests++; observed(); }, async base => {
    const rejected = assert.rejects(noticePlaceNativeFetch(`${base}/mcp`, { signal: controller.signal }));
    await arrived; controller.abort(); await rejected;
    assert.equal(requests, 1);
  });
});
