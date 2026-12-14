const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const source = fs.readFileSync(path.join(__dirname, '../crates/herder/src/adapters/chatgpt/rendered.js'), 'utf8');
const confirm = new Function(`${source};return renderedTurn`)();
const request = {op:'receipt', id:null, scope:'account', ticket:'attempt', text:'hello', before:[]};
const witness = {scope:'account', ticket:'attempt', target:null, clicked:1, route:'chat', known:new Set(), expected:[], local:'local-chatgpt:abc'};
const turn = {route:'chat', local:'local-chatgpt:abc', user:'prompt', text:'hello', answer:'reply', body:'world'};
test('only the matching first receipt settles for four seconds', () => {
  const settle = new Function(`${source};return receiptSettling`)();
  for (const [req, attempt, elapsed, expected] of [
    [{}, {}, 3999, true], [{}, {}, 4000, false], [{op:'read'}, {}, 1, false],
    [{id:'chat'}, {}, 1, false], [{}, {ticket:'other'}, 1, false],
    [{}, {interrupted:true}, 1, false], [{}, {local:null}, 1, false],
  ]) assert.equal(settle({...request,...req}, {...witness,...attempt}, witness.clicked + elapsed), expected);
  assert.equal(settle(request, undefined, 1), false);
});
test('partial inventory: local transition and exact accepted prompt prove first turn', () => {
  assert.deepEqual(confirm(request,witness,turn), {id:'chat',messageId:'prompt'});
  for (const change of [{interrupted:true},{outsideSend:true},{known:new Set(['chat'])},{ticket:'different'},{scope:'other'},{expected:[{}]},{local:null},{route:'old'}]) {
    assert.equal(confirm(request,{...witness,...change},turn), null);
  }
  for (const change of [{local:'other'},{route:'old'},{text:'hello '},{user:null},{answer:'prompt'}]) {
    assert.equal(confirm(request,witness,{...turn,...change}), null);
  }
});
test('a partial DOM read is bound to the previously confirmed prompt', () => {
  const read = {op:'read',scope:'account',id:'chat'};
  assert.equal(confirm(read,witness,turn),null);
  const bound = {...witness,renderedId:'prompt'};
  assert.equal(confirm(read,bound,{...turn,user:'other'}),null);
  const result = confirm(read,bound,turn);
  assert.equal(result.omitted,true);
  assert.deepEqual(result.messages.map(m=>[m.role,m.text]),[['user','hello'],['assistant','world']]);
});
