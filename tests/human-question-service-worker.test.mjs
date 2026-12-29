import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const script=()=>readFileSync(new URL('../src/web-ui/public/questions-sw.js',import.meta.url),'utf8');
function fixture() {
  const handlers={}, calls=[];
  const client={url:'https://herder.example/?page=chat',navigate:async path=>{calls.push(['navigate',path]);return client},focus:async()=>calls.push(['focus'])};
  const self={location:{origin:'https://herder.example'},registration:{showNotification:(title,options)=>{calls.push(['notify',title,options]);return Promise.resolve()}},
    clients:{matchAll:async()=>[client],openWindow:async path=>calls.push(['open',path])},
    addEventListener:(name,cb)=>handlers[name]=cb};
  vm.runInNewContext(script(),{self,URL,URLSearchParams});
  return {call:async(name,event)=>{let promise;handlers[name]({...event,waitUntil:p=>{promise=p}});await promise},calls};
}

test('notification contains no question or secret text and no arbitrary URL', async()=>{
 const f=fixture();
 await f.call('push',{data:{json:()=>({id:'q_123',title:'private secret',body:'private text',url:'https://evil.example'})}});
 const [,title,options]=f.calls[0];
 assert.equal(title,'Agent Herder');
 assert.equal(options.body,'Агент ждёт вашего решения.');
 assert.equal(options.data.id,'q_123');
 assert.equal(JSON.stringify(options).includes('private'),false);
 assert.equal(JSON.stringify(options).includes('evil'),false);
 assert.equal(options.actions,undefined);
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
