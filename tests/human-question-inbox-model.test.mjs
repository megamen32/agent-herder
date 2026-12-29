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
