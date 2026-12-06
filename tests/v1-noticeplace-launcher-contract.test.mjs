import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { cp, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

const MODEL = 'minimax-coding-plan/MiniMax-M3.1-Flash';
const OLD_MODEL = 'minimax-coding-plan/MiniMax-M3.1-Flash';

test('NoticePlace launcher and config schema agree with the M4 runtime', async () => {
  const fleet = new URL('../deploy/fleet/', import.meta.url);
  const schema = JSON.parse(await readFile(new URL('v1-noticeplace-config.schema.json', fleet)));
  assert.equal(schema.properties.instance.properties.model.const, MODEL);
  const temp = await mkdtemp(join(tmpdir(), 'herder-noticeplace-launch-'));
  try {
    const launch = join(temp, 'releases', 'f'.repeat(40));
    const entryDir = join(launch, 'deploy/fleet');
    await mkdir(entryDir, { recursive: true });
    await mkdir(join(launch, 'dist/automation'), { recursive: true });
    for (const name of ['launch-v1-noticeplace.mjs', 'noticeplace-release-path.mjs']) {
      await cp(new URL(name, fleet), join(entryDir, name));
    }
    await writeFile(join(launch, 'package.json'), '{"type":"module"}');
    await writeFile(join(launch, 'dist/automation/v1-noticeplace-runtime.js'),
      `export async function createNoticePlaceRuntime(config) {
        if (config.instance.model !== ${JSON.stringify(MODEL)}) throw new Error('wrong runtime model');
        return { policyStore: {}, attempts: {}, runner: {}, ownerState: {} };
      }`);
    await writeFile(join(launch, 'dist/v1-noticeplace-server.js'),
      `export const createV1NoticePlaceServer = () => ({
        on() {}, listen(port, host, ready) { ready(); }
      });`);
    const envFile = join(temp, 'fixture.env');
    const configFile = join(temp, 'fixture.json');
    await writeFile(envFile, 'NOTICEPLACE_TEST_BEARER=synthetic-only\n', { mode: 0o600 });
    for (const model of [MODEL, OLD_MODEL]) {
      await writeFile(configFile, JSON.stringify({
        schemaVersion: 1, noticeplaceBearerEnv: 'NOTICEPLACE_TEST_BEARER',
        noticeplaceEnvFile: envFile, gptadmin: { target: 'test', profileFile: '/test/profile' },
        policyPath: '/test/policy', stateDirectory: '/test/state', cwd: temp,
        instance: { instanceRef: 'opencode-noticeplace-local', harness: 'opencode', model,
          deliveryMode: 'queue', baseUrl: 'http://127.0.0.1:4095' },
        bind: { host: '127.0.0.1', port: 18787 },
      }), { mode: 0o600 });
      const result = spawnSync(process.execPath,
        [join(entryDir, 'launch-v1-noticeplace.mjs'), configFile],
        { encoding: 'utf8', timeout: 5000 });
      assert.ifError(result.error);
      assert.equal(result.status, model === MODEL ? 0 : 2, result.stderr);
      assert.match(result.stderr, model === MODEL ? /listening on 127\.0\.0\.1/ : /does not satisfy/);
    }
  } finally {
    await rm(temp, { recursive: true, force: true });
  }
});
