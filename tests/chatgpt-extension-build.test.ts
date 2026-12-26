import { runInNewContext } from 'node:vm';
import { expect, test, vi } from 'vitest';

const built = vi.hoisted(() => ({ site: '' }));
vi.mock('node:fs/promises', async (original) => ({
  ...await original<typeof import('node:fs/promises')>(),
  mkdir: async () => {},
  copyFile: async () => {},
  writeFile: async (_path: string, value: string) => { built.site = value; },
}));

test('Herder extension refuses retired ChatGPT transport and retains Z.ai', async () => {
  const { providers } = await import('../integrations/chrome/agent-herder/connection.js');
  const { build } = await import('../integrations/chrome/agent-herder/build.mjs');
  await build('/unused');
  expect(Object.keys(providers)).toEqual(['zai']);
  const execute = runInNewContext(built.site.replace('export async function', 'async function') + '\nexecuteSite', { location: { origin: 'https://example.com' } });
  await expect(execute('chatgpt', 'read', '{}')).rejects.toThrow('unsupported_page_operation');
  expect(built.site).toContain('zaiPage');
});

test('Herder extension bundle leaves the native ChatGPT page scripts out', async () => {
  const { build } = await import('../integrations/chrome/agent-herder/build.mjs');
  await build('/unused');
  expect(built.site).not.toMatch(/__[A-Z]+(?:_[A-Z]+)*__/);
  expect(built.site).not.toContain('readChatGpt');
});

test('selectors are filled in from the Rust source and an unknown one stops the build', async () => {
  const { fillSelectors } = await import('../integrations/chrome/agent-herder/build.mjs');
  const rust = String.raw`pub const USER_TURN: &str = "[role=\"user\"]";`;
  expect(fillSelectors("find('__USER_TURN__')", rust)).toBe(`find('[role="user"]')`);
  expect(fillSelectors('no selector', rust)).toBe('no selector');
  expect(() => fillSelectors("find('__OTHER_TURN__')", rust)).toThrow('__OTHER_TURN__');
});
