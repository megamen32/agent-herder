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

process.env.TZ='Europe/Moscow';
const json=(body)=>({ok:true,status:200,headers:{get:()=> 'application/json'},json:async()=>body});
const tap=(f,action='1')=>f.call('notificationclick',{action,notification:{data:{id:'opencode:aa:form',reply:{field:'q0',labels:['Ship','Wait']}},close(){}}});

test('a button answers every source through /reply once; a second press says already answered', async()=>{
 const requests=[];let closed=false;
 const f=fixture(async(...args)=>{requests.push(args);const status=closed?'already_closed':'answered';closed=true;return json({ok:status==='answered',status})});
 await tap(f);
 await tap(f,'0');
 assert.equal(requests.length,2);
 assert.deepEqual(requests.map(r=>r[0]),['/api/human-questions/reply','/api/human-questions/reply']);
 assert.deepEqual(JSON.parse(requests[0][1].body),{id:'opencode:aa:form',answers:{q0:['Wait']}});
 assert.deepEqual(f.calls.map(c=>c[2]?.body),['Ответ принят','Уже отвечено']);
});

test('an unconfirmed or failed button reply opens the exact question instead', async()=>{
 for(const fetchImpl of [async()=>json({ok:false,status:'unconfirmed'}),async()=>{throw Error('offline')},async()=>({ok:false,status:401,headers:{get:()=> 'text/html'}})]){
  const f=fixture(fetchImpl);
  await tap(f);
  assert.equal(f.calls[0][0],'navigate');
  assert.equal(f.calls[0][1],'https://herder.example/?page=questions&question=opencode%3Aaa%3Aform');
 }
 const requests=[];const f=fixture(async(...a)=>{requests.push(a);return json({status:'answered'})});
 await f.call('notificationclick',{action:'7',notification:{data:{id:'workflow:r:q',reply:{field:'answer',labels:['A']}},close(){}}});
 assert.equal(requests.length,0);
});

test('the worker writes the asked time as local time and sets timestamp', async()=>{
 const today=new Date();today.setHours(7,1,0,0);
 const old=new Date(2026,11,28,23,5);
 for(const [at,suffix] of [[today.toISOString(),' · 07:01'],[old.toISOString(),' · 28.12 23:05'],['garbage',''],[undefined,'']]){
  const f=fixture();
  await f.call('push',{data:{json:()=>({web_push:8030,kind:'question',id:'goal:x',asked_at:at,notification:{title:'Release',body:'Ship?',navigate:'/?page=questions&question=goal:x'}})}});
  const options=f.calls[0][2];
  assert.equal(options.body,'Ship?'+suffix);
  assert.equal(options.timestamp,suffix?Date.parse(at):undefined);
 }
});

test('declarative question notification opens exact inbox URL without worker state', async()=>{
 const f=fixture();
 await f.call('push',{data:{json:()=>({web_push:8030,kind:'question',id:'workflow:r:q',notification:{title:'Build session',body:'Choose a release',navigate:'/?page=questions&question=workflow%3Ar%3Aq',actions:[{action:'0',title:'Ship',navigate:'/?page=questions'}]},reply:{field:'answer',labels:['Ship']}})}});
 const [,title,options]=f.calls[0];
 assert.equal(title,'Build session');
 assert.equal(options.body,'Choose a release');
 assert.equal(options.data.url,'https://herder.example/?page=questions&question=workflow%3Ar%3Aq');
 assert.equal(options.tag,'herder-question-workflow:r:q');
 assert.equal(JSON.stringify(options.actions),JSON.stringify([{action:'0',title:'Ship'}]));
 assert.equal(JSON.stringify(options.data.reply),JSON.stringify({field:'answer',labels:['Ship']}));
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
