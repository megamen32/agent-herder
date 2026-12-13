import { readFileSync } from 'node:fs';
import { Script, runInNewContext } from 'node:vm';
import { expect, test } from 'vitest';

test('autopilot contiguous tail starts after the last gap', () => {
  const source = readFileSync(new URL('../crates/herder/src/adapters/chatgpt/read.js', import.meta.url), 'utf8');
  const tail = runInNewContext(source.replace('return readChatGpt;', 'return contiguousTailStart;'));
  const items = (orders: number[]) => orders.map(order => ({ order, message: { id: String(order) } }));
  expect(tail(items([4, 1, 0]))).toBe('1');
  expect(tail(items([4, 2, 0]))).toBe('0');
  expect(tail(items([]))).toBeNull();
});

test('autopilot reader is valid inside the native CDP expression', () => {
  const native = readFileSync(new URL('../crates/herder/src/adapters/chatgpt/native.js', import.meta.url), 'utf8');
  const operation = readFileSync(new URL('../crates/herder/src/adapters/chatgpt/read.js', import.meta.url), 'utf8');
  for (const op of ['read', 'list', 'activity', 'recovery']) {
    const args = JSON.stringify({ op, scope: 'test' });
    expect(() => new Script(`/* herder.chatgpt.${op} */\n(${native})(${operation},\n${args})`)).not.toThrow();
  }
});
