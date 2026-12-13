import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { expect, test } from 'vitest';

test('autopilot contiguous tail starts after the last gap', () => {
  const source = readFileSync(new URL('../crates/herder/src/adapters/chatgpt/read.js', import.meta.url), 'utf8');
  const tail = runInNewContext(`${source}\ncontiguousTailStart`);
  const items = (orders: number[]) => orders.map(order => ({ order, message: { id: String(order) } }));
  expect(tail(items([4, 1, 0]))).toBe('1');
  expect(tail(items([4, 2, 0]))).toBe('0');
  expect(tail(items([]))).toBeNull();
});
