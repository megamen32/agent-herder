import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const script=()=>readFileSync(new URL('../src/web-ui/public/questions-sw.js',import.meta.url),'utf8');
function fixture(fetchImpl=async()=>({ok:true,status:200,headers:{get:()=> 'application/json'},json:async()=>({ok:true})})) {
  const handlers={}, calls=[];
  const client={url:'https://herder.example/?page=chat',navigate:async path=>{calls.push(['navigate',path]);return client},focus:async()=>calls.push(['focus'])};
  const shown=[];
  const self={location:{origin:'https://herder.example'},Notification:{maxActions:2},registration:{showNotification:(title,options)=>{calls.push(['notify',title,options]);shown.push({tag:options.tag,close(){calls.push(['close',options.tag])}});return Promise.resolve()},
    getNotifications:async({tag})=>shown.filter(n=>n.tag===tag)},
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
  assert.equal(f.calls[0][1],'https://herder.example/questions?question=opencode%3Aaa%3Aform');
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
  await f.call('push',{data:{json:()=>({web_push:8030,kind:'question',id:'goal:x',asked_at:at,notification:{title:'Release',body:'Ship?',navigate:'/questions?question=goal:x'}})}});
  const options=f.calls[0][2];
  assert.equal(options.body,'Ship?'+suffix);
  assert.equal(options.timestamp,suffix?Date.parse(at):undefined);
 }
});

test('declarative question notification opens exact inbox URL without worker state', async()=>{
 const f=fixture();
 await f.call('push',{data:{json:()=>({web_push:8030,kind:'question',id:'workflow:r:q',notification:{title:'Build session',body:'Choose a release',navigate:'/questions?question=workflow%3Ar%3Aq',actions:[{action:'0',title:'Ship',navigate:'/questions'}]},reply:{field:'answer',labels:['Ship']}})}});
 const [,title,options]=f.calls[0];
 assert.equal(title,'Build session');
 assert.equal(options.body,'Choose a release');
 assert.equal(options.data.url,'https://herder.example/questions?question=workflow%3Ar%3Aq');
 assert.equal(options.tag,'herder-question-workflow:r:q');
 assert.equal(JSON.stringify(options.actions),JSON.stringify([{action:'0',title:'Ship'}]));
 assert.equal(JSON.stringify(options.data.reply),JSON.stringify({field:'answer',labels:['Ship']}));
});

test('same origin deep link only; malformed IDs go to question inbox', async()=>{
 const f=fixture();
 await f.call('notificationclick',{notification:{data:{id:'q_123'},close(){}}});
 assert.equal(f.calls[0][1],'https://herder.example/questions?question=q_123');
 assert.equal(f.calls[1][0],'focus');
 await f.call('notificationclick',{notification:{data:{id:'https://evil.example/'},close(){}}});
 assert.equal(f.calls[2][1],'https://herder.example/questions');
});

test('malformed push payload still shows generic safe notification',async()=>{
 const f=fixture();
 await f.call('push',{data:{json(){throw Error('bad message')}}});
 assert.equal(f.calls[0][2].data.id,null);
 assert.equal(f.calls[0][2].body,'Агент ждёт вашего решения.');
});

/* Notice Place incidents arrive through the same subscription and carry their own text. */
const incident=(extra={})=>({kind:'incident',id:'inc-1',title:'Сервер 100 недоступен',body:'С 07:01 · ping не отвечает',severity:'critical',url:'https://notify.example/admin/?incident=inc-1',tag:'inc-1',state:'open',...extra});
const pushed=async(f,message)=>f.call('push',{data:{json:()=>message}});

test('an incident push shows its own title and body', async()=>{
 const f=fixture();
 await pushed(f,incident());
 const [,title,options]=f.calls[0];
 assert.equal(title,'Сервер 100 недоступен');
 assert.equal(options.body,'С 07:01 · ping не отвечает');
 assert.equal(options.data.kind,'incident');
 assert.equal(options.data.url,'https://notify.example/admin/?incident=inc-1');
 assert.equal(options.actions,undefined);
});

test('an incident with the same tag replaces the earlier notice', async()=>{
 const f=fixture();
 await pushed(f,incident());
 await pushed(f,incident({title:'Починено: Сервер 100 недоступен',body:'Инцидент закрыт',state:'resolved'}));
 await pushed(f,incident({tag:'inc-2',id:'inc-2'}));
 const tags=f.calls.map(c=>c[2].tag);
 assert.equal(tags[0],tags[1]);
 assert.notEqual(tags[0],tags[2]);
 assert.equal(f.calls[1][2].renotify,true);
 assert.equal(f.calls[1][1],'Починено: Сервер 100 недоступен');
});

test('tapping an incident opens its http or https url', async()=>{
 for(const url of ['https://notify.example/admin/?incident=inc-1','http://notify.example/admin/']){
  const f=fixture();
  await pushed(f,incident({url}));
  await f.call('notificationclick',{notification:{data:f.calls[0][2].data,close(){}}});
  assert.deepEqual(f.calls.slice(1),[['open',url]]);
 }
});

test('an incident url that is not http or https opens the herder start page', async()=>{
 for(const url of ['javascript:alert(1)','data:text/html,x','/admin/?incident=inc-1',42,undefined]){
  const f=fixture();
  await pushed(f,incident({url}));
  assert.equal(f.calls[0][2].data.url,null,String(url));
  await f.call('notificationclick',{notification:{data:f.calls[0][2].data,close(){}}});
  assert.deepEqual(f.calls.slice(1),[['open','https://herder.example/']],String(url));
 }
});

test('an unknown kind still shows a plain notice without its text', async()=>{
 const f=fixture();
 await pushed(f,{kind:'mystery',title:'private',body:'private',url:'https://evil.example'});
 const [,title,options]=f.calls[0];
 assert.equal(title,'Пастух');
 assert.equal(options.body,'Агент ждёт вашего решения.');
 assert.equal(JSON.stringify(options).includes('private'),false);
});

test('an incident with broken fields still shows a notice', async()=>{
 const f=fixture();
 await pushed(f,{kind:'incident',title:{x:1},body:null,tag:'x'.repeat(500)});
 const [,title,options]=f.calls[0];
 assert.equal(title,'Авария');
 assert.equal(typeof options.body,'string');
 assert.ok(options.tag.length<=200);
});

test('an answer on another device closes the shown notice; a close never shows anything', async()=>{
 const f=fixture();
 await f.call('push',{data:{json:()=>({web_push:8030,kind:'question',id:'codex:q1',notification:{title:'T',body:'Ship?'}})}});
 await f.call('push',{data:{json:()=>({kind:'close',id:'codex:q1'})}});
 assert.deepEqual(f.calls.filter(c=>c[0]!=='notify'),[['close','herder-question-codex:q1']]);
 assert.equal(f.calls.filter(c=>c[0]==='notify').length,1);
});

test('the end of a session opens its notice on the page, not a missing question', async()=>{
 const f=fixture();
 await f.call('push',{data:{json:()=>({web_push:8030,kind:'finished',id:'notice:abc',notification:{title:'Release review · agent-herder',body:'Merged.',navigate:'/questions?notice=finished:s1:2'}})}});
 const [,title,options]=f.calls[0];
 assert.equal(title,'Release review · agent-herder');
 assert.equal(options.data.kind,'finished');
 await f.call('notificationclick',{notification:{data:options.data,close(){}}});
 const nav=f.calls.find(c=>c[0]==='navigate');
 assert.ok(nav,'opens the page');
 const url=new URL(nav[1]);
 assert.equal(url.searchParams.get('notice'),'finished:s1:2');
 assert.equal(url.searchParams.get('question'),null);
});

test('opens the canonical session from the detailed phone notification and keeps the answer fallback', async()=>{
 const f=fixture();
 const url='/#/session/fast_agent%3Athread?hostId=machine';
 await f.call('push',{data:{json:()=>({web_push:8030,kind:'question',id:'question:1',
  notification:{title:'fast_agent/thread',body:'Продолжить?',navigate:url,questionFallback:'/questions?question=question%3A1'}})}});
 const options=f.calls[0][2];
 assert.equal(f.calls[0][1],'fast_agent/thread');
 await f.call('notificationclick',{notification:{data:options.data,close(){}}});
 assert.ok(f.calls.some(c=>c[0]==='navigate' && c[1]==='https://herder.example'+url));
 await f.call('notificationclick',{action:'0',notification:{data:options.data,close(){}}});
 assert.ok(f.calls.some(c=>c[0]==='navigate' && new URL(c[1]).pathname==='/questions' &&
    new URL(c[1]).searchParams.get('question')==='question:1'));
});
