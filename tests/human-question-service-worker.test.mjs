import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const script=()=>readFileSync(new URL('../src/web-ui/public/questions-sw.js',import.meta.url),'utf8');
function fixture(fetchImpl=async()=>({ok:true,status:200,headers:{get:()=> 'application/json'},json:async()=>({ok:true})})) {
  const handlers={}, calls=[];
  const client={url:'https://herder.example/?page=chat',navigate:async path=>{calls.push(['navigate',path]);return client},focus:async()=>calls.push(['focus'])};
  const self={location:{origin:'https://herder.example'},Notification:{maxActions:2},registration:{showNotification:(title,options)=>{calls.push(['notify',title,options]);return Promise.resolve()}},
    clients:{matchAll:async()=>[client],openWindow:async path=>calls.push(['open',path])},
    addEventListener:(name,cb)=>handlers[name]=cb};
  vm.runInNewContext(script(),{self,URL,URLSearchParams,fetch:fetchImpl});
  return {call:async(name,event)=>{let promise;handlers[name]({...event,waitUntil:p=>{promise=p}});await promise},calls};
}

test('notification contains no question or secret text and no arbitrary URL', async()=>{
 const f=fixture();
 await f.call('push',{data:{json:()=>({id:'q_123',title:'private secret',body:'private text',url:'https://evil.example'})}});
 const [,title,options]=f.calls[0];
 assert.equal(title,'Пастух');
 assert.equal(options.body,'Агент ждёт вашего решения.');
 assert.equal(options.data.id,'q_123');
 assert.equal(JSON.stringify(options).includes('private'),false);
 assert.equal(JSON.stringify(options).includes('evil'),false);
 assert.equal(options.actions,undefined);
});

test('one selected action posts exactly one ordinary answer and reports receipt', async()=>{
 const requests=[];const f=fixture(async(...args)=>{requests.push(args);return {ok:true,status:200,headers:{get:()=> 'application/json'},json:async()=>({ok:true})}});
 await f.call('notificationclick',{action:'0',notification:{data:{id:'workflow:r:q',answers:{'0':{run_id:'r',question_id:'q',text:'A'}}},close(){}}});
 assert.equal(requests.length,1);
 assert.equal(requests[0][0],'/api/human-questions/answer');
 assert.deepEqual(JSON.parse(requests[0][1].body),{run_id:'r',question_id:'q',text:'A'});
 assert.equal(f.calls[0][1],'Пастух');
 assert.equal(f.calls[0][2].body,'Ответ принят.');
});

test('declarative question notification opens exact inbox URL without worker state', async()=>{
 const f=fixture();
 await f.call('push',{data:{json:()=>({web_push:8030,kind:'question',id:'workflow:r:q',notification:{title:'Build session',body:'Choose a release',navigate:'/?page=questions&question=workflow%3Ar%3Aq',actions:[{action:'0',title:'Ship'}]},answers:{'0':{run_id:'r',question_id:'q',text:'Ship'}}})}});
 const [,title,options]=f.calls[0];
 assert.equal(title,'Build session');
 assert.equal(options.body,'Choose a release');
 assert.equal(options.data.url,'https://herder.example/?page=questions&question=workflow%3Ar%3Aq');
 assert.equal(options.tag,'herder-question-workflow:r:q');
 assert.equal(options.actions.length,1);
});

test('same origin deep link only; malformed IDs go to question inbox', async()=>{
 const f=fixture();
 await f.call('notificationclick',{notification:{data:{id:'q_123'},close(){}}});
 assert.equal(f.calls[0][1],'https://herder.example/?page=questions&question=q_123');
 assert.equal(f.calls[1][0],'focus');
 await f.call('notificationclick',{notification:{data:{id:'https://evil.example/'},close(){}}});
 assert.equal(f.calls[2][1],'https://herder.example/?page=questions');
});

test('malformed push payload still shows generic safe notification',async()=>{
 const f=fixture();
 await f.call('push',{data:{json(){throw Error('bad message')}}});
 assert.equal(f.calls[0][2].data.id,null);
 assert.equal(f.calls[0][2].body,'Агент ждёт вашего решения.');
});
