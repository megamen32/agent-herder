import { mkdtemp, mkdir, writeFile, copyFile, rm, chmod } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';
import assert from 'node:assert/strict';
import { test } from 'vitest';

async function fixture(run) {
  const root = await mkdtemp(join(tmpdir(), 'noticeplace-launcher-'));
  const release = join(root, 'releases', 'a'.repeat(40));
  await mkdir(join(release, 'deploy/fleet'), { recursive: true });
  await mkdir(join(release, 'dist/automation'), { recursive: true });
  await writeFile(join(release, 'package.json'), '{"type":"module"}');
  const launcher = join(release, 'deploy/fleet/launch-noticeplace-diagnosis.mjs');
  await copyFile(fileURLToPath(new URL('../deploy/fleet/launch-noticeplace-diagnosis.mjs', import.meta.url)), launcher);
  await writeFile(join(release, 'dist/automation/v1-noticeplace-diagnosis-runtime.js'), `
    export async function createNoticePlaceDiagnosisRuntime(config) {
      if (process.env.AGENT_HERDER_HTTP_TOKEN !== 'fixture-native' || process.env.NOTICEPLACE_HEALTH_LAUNCH_TOKEN !== 'fixture-notice') throw new Error('missing fixture references');
      return { executionMode: 'diagnosis_once', policyStore: {}, attempts: {}, runner: {}, ownerState: {}, close: async () => {} };
    }
  `);
  await writeFile(join(release, 'dist/v1-noticeplace-server.js'), `
    export function createV1NoticePlaceServer(deps) {
      return { on() {}, listen(port, host, callback) { if (deps.executionMode !== 'diagnosis_once') process.exit(9); callback(); process.exit(0); } };
    }
  `);
  const env = join(root, 'private.env');
  await writeFile(env, 'NOTICEPLACE_HEALTH_LAUNCH_TOKEN=fixture-notice\nAGENT_HERDER_HTTP_TOKEN=fixture-native\n', { mode: 0o600 });
  const config = { schemaVersion: 1, executionMode: 'diagnosis_once', noticeplaceBearerEnv: 'NOTICEPLACE_HEALTH_LAUNCH_TOKEN', noticeplaceEnvFile: env,
    ownerProfileFile: join(root, 'owner.json'), policyPath: join(root, 'policy.json'), stateDirectory: join(root, 'state'), cwd: '/fixture',
    mcp: { endpoint: 'http://127.0.0.1:18787/mcp', publicOrigin: 'https://agent.bezrabotnyi.com', bearerEnv: 'AGENT_HERDER_HTTP_TOKEN' },
    instance: { instanceRef: 'opencode-noticeplace-local', harness: 'opencode', model: 'minimax-coding-plan/MiniMax-M3.1-Flash', deliveryMode: 'queue', baseUrl: 'http://127.0.0.1:4095' }, bind: { host: '127.0.0.1', port: 18797 } };
  const path = join(root, 'config.json');
  await writeFile(path, JSON.stringify(config), { mode: 0o600 });
  try { await run({ launcher, path, config }); }
  finally { await rm(root, { recursive: true, force: true }); }
}

test('immutable launcher reads only explicit references and loads diagnosis runtime', () => fixture(async ({ launcher, path }) => {
  const result = spawnSync(process.execPath, [launcher, path], { encoding: 'utf8' });
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stderr, /listening on 127.0.0.1:18797/);
  assert.doesNotMatch(result.stdout + result.stderr, /fixture-native|fixture-notice/);
}));
test('refuses a config without explicit diagnosis_once mode', () => fixture(async ({ launcher, path, config }) => {
  delete config.executionMode;
  await writeFile(path, JSON.stringify(config));
  const result = spawnSync(process.execPath, [launcher, path], { encoding: 'utf8' });
  assert.equal(result.status, 2);
  assert.match(result.stderr, /diagnosis_once/);
}));
test('refuses readable-by-others protected config', () => fixture(async ({ launcher, path }) => {
  await chmod(path, 0o644);
  const result = spawnSync(process.execPath, [launcher, path], { encoding: 'utf8' });
  assert.equal(result.status, 2);
  assert.match(result.stderr, /0600/);
}));
