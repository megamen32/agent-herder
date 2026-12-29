import assert from 'node:assert/strict';
import test from 'node:test';
import { questionAnswer, questionText, pendingQuestions } from '../src/web-ui/human-question-inbox-model.mjs';
test('ordinary forms and shared items keep their option descriptions',()=>{
 const cards=['goal','opencode'].map(source=>({source,id:source+':1',kind:'user',status:'pending',read_only:false,
  fields:[{id:'answer',question:'Pick',options:[{label:'Blue',description:'Ocean'}],allow_free_text:true,multi:false}]}));
 assert.deepEqual(pendingQuestions(cards),cards);
});
const workflow={id:'workflow:r:q',source:'workflow',kind:'user',status:'pending',read_only:false,
  question:'Выберите действие',run_id:'r',question_id:'q'};
test('only exact workflow ordinary question can be answered, no secret or stale row',()=>{
 assert.deepEqual(questionAnswer(workflow,'Ответ'),{run_id:'r',question_id:'q',text:'Ответ'});
 for(const q of [{...workflow,kind:'secret'},{...workflow,read_only:true},{...workflow,source:'human_request'},
  {...workflow,status:'resolved'},{...workflow,question_id:''},{...workflow,id:'workflow:other:q'}])
 assert.equal(questionAnswer(q,'Ответ'),null);
 assert.equal(questionAnswer(workflow,'   '),null);
});
test('secret body never rendered and duplicates are not actionable',()=>{
 assert.equal(questionText({...workflow,kind:'secret',question:'private token'}),'Защищённый вопрос. Откройте исходную сессию.');
 assert.deepEqual(pendingQuestions([workflow,{...workflow,question:'different'},{...workflow,id:'other',status:'resolved'}]),[]);
 assert.deepEqual(pendingQuestions([workflow]),[workflow]);
});

const codex={id:'codex:opaquehash',source:'codex',kind:'user',status:'pending',read_only:false,
 session:{hostId:'node-88',harness:'codex',nativeSessionId:'thread-123'},
 fields:[{id:'choice',question:'Pick one',options:['A','B'],allow_free_text:false},
         {id:'reason',question:'Why?',options:[],allow_free_text:true}]};
test('Codex structured answer binds exact session and complete field set',async()=>{
 const {codexQuestionAnswer, codexFields} = await import('../src/web-ui/human-question-inbox-model.mjs');
 assert.deepEqual(pendingQuestions([codex]),[codex]);
 assert.deepEqual(codexFields(codex),codex.fields);
 assert.deepEqual(codexQuestionAnswer(codex,{choice:'A',reason:'text'}),
   {id:codex.id,session:codex.session,answers:{choice:'A',reason:'text'}});
 for(const answers of [{choice:'A'},{choice:'A',reason:'text',extra:'bad'},
   {choice:'C',reason:'text'},{choice:'A',reason:'  '}])
   assert.equal(codexQuestionAnswer(codex,answers),null);
 for(const q of [{...codex,kind:'secret'},{...codex,read_only:true},{...codex,status:'resolved'},
   {...codex,session:{...codex.session,harness:'dot'}},{...codex,fields:[codex.fields[0],codex.fields[0]]}])
   assert.equal(codexQuestionAnswer(q,{choice:'A',reason:'text'}),null);
 assert.deepEqual(codexFields({...codex,kind:'secret',fields:[{id:'token',question:'private secret',options:[],allow_free_text:true}]}),[]);
 assert.equal(questionAnswer(codex,'unstructured'),null);
});
test('Codex submitted-unconfirmed is not success even on HTTP 202',async()=>{
 const {codexResolution}=await import('../src/web-ui/human-question-inbox-model.mjs');
 assert.equal(codexResolution({ok:true,status:'resolved'}),'resolved');
 assert.equal(codexResolution({ok:false,status:'submitted_unconfirmed'}),'unconfirmed');
 assert.equal(codexResolution({ok:true,status:'other'}),'unconfirmed');
});

const claude={id:'claude:'+'a'.repeat(64),source:'claude',kind:'user',status:'pending',read_only:false,
 session:{hostId:'owner-host',harness:'claude',nativeSessionId:'native-card'},
 fields:[{id:'single',question:'Which?',options:['A','B'],allow_free_text:false,multi_select:false},
 {id:'multi',question:'Which items?',options:['X','Y','Z'],allow_free_text:false,multi_select:true}]};
test('Claude radio and multi-selection preserve exact structured option sets',async()=>{
 const {claudeFields,claudeSelection,claudeQuestionAnswer}=await import('../src/web-ui/human-question-inbox-model.mjs');
 assert.deepEqual(pendingQuestions([claude]),[claude]);
 assert.deepEqual(claudeFields(claude),claude.fields);
 assert.deepEqual(claudeSelection(claude.fields[0],['A'],'B',true),['B']);
 const m=claude.fields[1];
 assert.deepEqual(claudeSelection(m,['Z'],'X',true),['X','Z']);
 assert.deepEqual(claudeSelection(m,['X','Z'],'X',false),['Z']);
 assert.deepEqual(claudeSelection(m,['Z'],'foreign',true),['Z']);
 assert.deepEqual(claudeQuestionAnswer(claude,{single:['B'],multi:['Z','X']}),
   {id:claude.id,session:claude.session,answers:{single:['B'],multi:['X','Z']}});
 for(const answers of [{single:['A','B'],multi:['X']},{single:['A'],multi:[]},
   {single:['A'],multi:['Z','Z']},{single:['foreign'],multi:['Z']},
   {single:'A',multi:['Z']},{single:['A'],multi:['X'],extra:['Z']},{single:['A']}])
   assert.equal(claudeQuestionAnswer(claude,answers),null);
 assert.equal(questionAnswer(claude,'generic text'),null);
});
test('Claude foreign/stale/malformed/secret cards are not actionable',async()=>{
 const {claudeFields,claudeQuestionAnswer,claudeResolution}=await import('../src/web-ui/human-question-inbox-model.mjs');
 for(const q of [{...claude,id:'claude:bad'},{...claude,kind:'secret'},{...claude,status:'resolved'},
   {...claude,read_only:true},{...claude,session:{...claude.session,harness:'codex'}},
   {...claude,fields:[{...claude.fields[0],allow_free_text:true}]},
   {...claude,fields:[{...claude.fields[0],id:'__proto__'}]},
   {...claude,fields:[{...claude.fields[0],options:['A','A']}]},
   {...claude,fields:[claude.fields[0],claude.fields[0]]}]) {
   assert.deepEqual(claudeFields(q),[]);
   assert.equal(claudeQuestionAnswer(q,{single:['A'],multi:['X']}),null);
   assert.deepEqual(pendingQuestions([q]),[]);
 }
 assert.deepEqual(pendingQuestions([claude,claude]),[]);
 assert.equal(claudeResolution({ok:true,status:'resolved'}),'resolved');
 assert.equal(claudeResolution({ok:false,status:'submitted_unconfirmed'}),'unconfirmed');
 assert.equal(claudeResolution({ok:true,status:'submitted_unconfirmed'}),'unconfirmed');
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
