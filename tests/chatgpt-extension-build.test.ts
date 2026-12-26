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

// The page scripts name the markup of the site with placeholders (dom_selectors.rs). The server fills them in; a package
// built without that has a stop that never finds the message of the user, so it never presses the button.
test('built extension carries the selectors of the page, not their placeholders', async () => {
  const { build } = await import('../integrations/chrome/agent-herder/build.mjs');
  await build('/unused');
  expect(built.site).not.toMatch(/__[A-Z]+(?:_[A-Z]+)*__/);
  expect(built.site).toContain(`querySelectorAll('[data-message-author-role="user"],[data-user-message-bubble]')`);
});

test('selectors are filled in from the Rust source and an unknown one stops the build', async () => {
  const { fillSelectors } = await import('../integrations/chrome/agent-herder/build.mjs');
  const rust = String.raw`pub const USER_TURN: &str = "[role=\"user\"]";`;
  expect(fillSelectors("find('__USER_TURN__')", rust)).toBe(`find('[role="user"]')`);
  expect(fillSelectors('no selector', rust)).toBe('no selector');
  expect(() => fillSelectors("find('__OTHER_TURN__')", rust)).toThrow('__OTHER_TURN__');
});
