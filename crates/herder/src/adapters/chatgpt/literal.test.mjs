import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {runInNewContext} from 'node:vm';

const source = readFileSync(new URL('./literal.js', import.meta.url), 'utf8');
const type = (text, {ticket = 'mine', takes = true, editable = true} = {}) => {
  const pasted = [];
  const activeElement = {isContentEditable: editable, dispatchEvent(event) { pasted.push(event.clipboardData.text); return !takes; }};
  const typed = runInNewContext(`${source}\ntypeChatGptLiteral`, {document: {activeElement}, __herderCdpInsertTextTicket: 'mine',
    DataTransfer: class { setData(kind, value) { assert.equal(kind, 'text/plain'); this.text = value; } },
    ClipboardEvent: class { constructor(name, init) { assert.equal(name, 'paste'); assert.ok(init.cancelable); Object.assign(this, init); } }})(ticket, text);
  return {typed, pasted};
};

test('a text is pasted whole, a long one in pieces that a paste does not turn into a file', () => {
  assert.deepEqual(type('a\n*.rs'), {typed: true, pasted: ['a\n*.rs']});
  const long = 'a'.repeat(3999) + '😀' + 'b'.repeat(8000);
  const {typed, pasted} = type(long);
  assert.equal(typed, true);
  assert.equal(pasted.join(''), long);
  assert.deepEqual(pasted.map(piece => piece.length), [3999, 4000, 4000, 2]);
});
test('nothing is pasted for another ticket or into a plain box, and a refused paste is tried once', () => {
  assert.deepEqual(type('a', {ticket: 'other'}), {typed: false, pasted: []});
  assert.deepEqual(type('a', {editable: false}), {typed: false, pasted: []});
  assert.deepEqual(type('a'.repeat(9000), {takes: false}).typed, false);
  assert.equal(type('a'.repeat(9000), {takes: false}).pasted.length, 1);
});
