import { expect, it } from 'vitest';
import { continuationEntries, deliveryHost, hostOutbox, UnaddressedQueue, draftKey } from '../src/web-ui/composer-queue.js';
import { planContinuation, type OutboxEntry } from '../src/web-ui/composer-delivery.js';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';

const legacy: OutboxEntry = { inputId:'old', sessionKey:'same', status:'ready', mode:'queue', createdAt:1, text:'unsent draft' };

it('blocks a duplicate continuation after reload even with a ready entry first', () => {
  const text = planContinuation([], 'same', ()=>'new').text;
  const entries = [{...legacy, text, hostId:'primary'}, {...legacy, text, status:'unknown' as const}];
  expect(planContinuation(continuationEntries(entries,'primary'),'same',()=>'new').alreadyPending).toBe(true);
  expect(continuationEntries([{...legacy,hostId:'other'}],'primary')).toEqual([]);
});

it('recovers unaddressed text and attachments separately without dispatch controls', () => {
  const images = [{id:'abc', fileName:'note.png', mimeType:'image/png', bytes:10, url:'/api/session-images/abc'}];
  const html = renderToStaticMarkup(createElement(UnaddressedQueue,{entries:[{...legacy,images},{...legacy,hostId:'other',text:'foreign'}]}));
  expect(html).toContain('unsent draft');
  expect(html).toContain('note.png');
  expect(html).not.toMatch(/foreign|<button/);
});

it('isolates drafts across host changes and unresolved addresses', () => {
  expect(new Set(['primary','secondary',undefined].map(host=>draftKey('same',host))).size).toBe(3);
});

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
