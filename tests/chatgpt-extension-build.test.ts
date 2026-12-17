import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { expect, test, vi } from 'vitest';

const built = vi.hoisted(() => ({ site: '' }));
vi.mock('node:fs/promises', async (original) => ({
  ...await original<typeof import('node:fs/promises')>(),
  mkdir: async () => {},
  copyFile: async () => {},
  writeFile: async (_path: string, value: string) => { built.site = value; },
}));

test('built extension resolves the ChatGPT reader for each read operation', async () => {
  const { build } = await import('../integrations/chrome/agent-herder/build.mjs');
  await build('/unused');
  expect(readFileSync(new URL('../crates/herder/src/adapters/chatgpt/read.js', import.meta.url), 'utf8')).toContain('return readChatGpt;');
  const execute = runInNewContext(built.site.replace('export async function', 'async function') + '\nexecuteSite', { location: { origin: 'https://example.com' } });
  for (const op of ['list', 'read', 'activity', 'recovery']) {
    expect(JSON.parse(await execute('chatgpt', op, '{}'))).toEqual({ origin: 'https://example.com', error: 'origin' });
  }
});
