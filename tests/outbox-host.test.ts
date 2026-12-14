import { expect, it } from 'vitest';
import { deliveryHost, hostOutbox } from '../src/web-ui/composer-queue.js';

it('keeps saved delivery addresses independent of the current selection', () => {
  for (const [saved, selected, expected] of [
    [{hostId:'secondary'}, 'primary', 'secondary'],
    [{}, 'primary', undefined],
    [undefined, 'primary', 'primary'],
    [undefined, undefined, 'catalog'],
  ] as const) expect(deliveryHost(saved, selected, 'catalog')).toBe(expected);
  expect(deliveryHost({})).toBeUndefined(); // No destination for steering before cancellation.
});

it('keeps pending and delivered entries on their original host', () => {
  const entries = ['primary', 'secondary', undefined].flatMap(hostId =>
    ['ready','delivered'].map(status => ({hostId,status})));
  expect(hostOutbox(entries,'secondary')).toEqual(entries.slice(2,4));
  expect(hostOutbox(entries,undefined)).toEqual([]);
});
