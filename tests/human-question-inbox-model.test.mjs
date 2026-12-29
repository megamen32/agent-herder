import assert from 'node:assert/strict';
import test from 'node:test';
import * as model from '../src/web-ui/human-question-inbox-model.mjs';
const { questionText, pendingQuestions, commonFields, oneTapField } = model;

const one=(over={})=>({id:'answer',question:'Pick',options:[{label:'Blue',description:'Ocean'},{label:'Red'}],allow_free_text:true,multi:false,...over});
const card=(source,fields=[one()],over={})=>({source,id:source+':1',kind:'user',status:'pending',read_only:false,title:'T',fields,...over});

test('Claude Web opens only a native chat and stays read-only',()=>{
 const q={source:'claude',id:'claude-web:abc:a',kind:'user',status:'pending',read_only:true,url:'https://claude.ai/code/cse_ABC',question:'Colour?',fields:[{id:'q0',question:'Colour?',multi:false,allow_free_text:false,options:[{label:'Blue'}]}]};
 assert.deepEqual(pendingQuestions([q]),[q]);
 assert.deepEqual(pendingQuestions([{...q,url:'https://example.org/'}]),[]);
});
test('ordinary forms and shared items keep their option descriptions',()=>{
 const cards=['goal','opencode'].map(source=>card(source));
 assert.deepEqual(pendingQuestions(cards),cards);
});
test('every source is listed in the common shape; duplicates and resolved rows are not',()=>{
 const cards=['workflow','codex','claude','goal','opencode','human_request'].map(s=>card(s));
 assert.deepEqual(pendingQuestions(cards),cards);
 assert.deepEqual(pendingQuestions([cards[0],{...cards[0],title:'other'}]),[]);
 assert.deepEqual(pendingQuestions([{...cards[0],status:'resolved'},{...cards[0],id:'https://evil'}]),[]);
 assert.deepEqual(pendingQuestions([card('claude',[{...one(),options:[{label:''}]}])]),[]);
});
test('secret body never rendered',()=>{
 assert.equal(questionText({...card('workflow'),kind:'secret',question:'private token'}),'Защищённый вопрос. Откройте исходную сессию.');
 assert.deepEqual(commonFields({...card('workflow'),kind:'secret'}),[]);
});
test('one-tap buttons only for one writable single-choice field without conditions',()=>{
 const rows=[
  [card('workflow'),'answer'],
  [card('claude',[one({id:'one',allow_free_text:false})]),'one'],
  [card('opencode',[one({id:'q0',when:[]})]),'q0'],
  [card('opencode',[one({id:'q0',when:[{key:'x',op:'eq',value:'y'}]})]),null],
  [card('claude',[one({multi:true})]),null],
  [card('claude',[one({id:'a'}),one({id:'b'})]),null],
  [card('codex',[one({options:[]})]),null],
  [card('workflow',[one()],{read_only:true}),null],
  [card('workflow',[one()],{kind:'secret'}),null],
 ];
 for(const [q,id] of rows) assert.equal(oneTapField(q)?.id??null,id,JSON.stringify(q.fields));
});
test('old per-source answer helpers are gone',()=>{
 for(const name of ['questionAnswer','codexFields','codexQuestionAnswer','codexResolution','claudeFields','claudeSelection','claudeQuestionAnswer','claudeResolution'])
  assert.equal(model[name],undefined,name);
});

test('a Dot picker is listed read-only with its Dot link only', () => {
  const dot = {id:'dot:'+'a'.repeat(64),source:'chatgpt_dot',kind:'user',status:'pending',read_only:true,title:'Dot',
    question:'Which colour?',url:'https://chatgpt.com/dots/'+'0'.repeat(64)+'~'+'f'.repeat(32),
    fields:[{id:'answer',question:'Which colour?',options:[{label:'Blue'},{label:'Green'}],multi:false,allow_free_text:true}]};
  assert.deepEqual(pendingQuestions([dot]),[dot]);
  assert.deepEqual(pendingQuestions([{...dot,url:'https://evil.example/dots/x'}]),[]);
  assert.deepEqual(pendingQuestions([{...dot,read_only:false}]),[]);
  assert.equal(questionText(dot),'Which colour?');
});
