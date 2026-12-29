import assert from 'node:assert/strict';
import test from 'node:test';
import { questionAnswer, questionText, pendingQuestions } from '../src/web-ui/human-question-inbox-model.mjs';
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
