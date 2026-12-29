import test from 'node:test';
import assert from 'node:assert/strict';
import { enableQuestionPush, disableQuestionPush, silentSourcesLine } from '../src/web-ui/human-question-push-client.mjs';
const key=Buffer.concat([Buffer.from([4]),Buffer.alloc(64,7)]).toString('base64url');

function fixture({permission='granted',failSave=false}={}) {
 const calls=[];
 const sub={endpoint:'https://push.invalid/opaque',options:{applicationServerKey:null},
  toJSON:()=>({endpoint:'https://push.invalid/opaque',keys:{auth:'fake',p256dh:'fake'}}),
  unsubscribe:async()=>{calls.push('unsubscribe');return true}};
 const registration={active:{scriptURL:'https://herder.example/questions-sw.js'},pushManager:{
   getSubscription:async()=>null,subscribe:async options=>{calls.push(['subscribe',options]);return sub}}};
 const dependencies={permission:async()=>{calls.push('permission');return permission},
   workers:{register:async()=>{calls.push('register');return registration},ready:Promise.resolve(registration),
     getRegistration:async()=>({pushManager:{getSubscription:async()=>sub}})},
   request:async(path,init)=>{calls.push([path,init.method,JSON.parse(init.body)]);if(failSave)throw Error('fake save failed');return {ok:true}}};
 return {dependencies,calls};
}
test('missing config or denied permission makes no subscription or server write',async()=>{
 const absent=fixture();await assert.rejects(enableQuestionPush(null,absent.dependencies));assert.deepEqual(absent.calls,[]);
 const denied=fixture({permission:'denied'});await assert.rejects(enableQuestionPush(key,denied.dependencies));assert.deepEqual(denied.calls,['permission']);
});
test('explicit enable registers generic service worker and persists exact browser subscription',async()=>{
 const f=fixture();await enableQuestionPush(key,f.dependencies);
 assert.deepEqual(f.calls.slice(0,2),['permission','register']);
 assert.equal(f.calls[2][1].userVisibleOnly,true);
 assert.equal(f.calls[2][1].applicationServerKey.length,65);
 assert.deepEqual(f.calls[3],['/api/human-questions/push/subscriptions','POST',{endpoint:'https://push.invalid/opaque',keys:{auth:'fake',p256dh:'fake'}}]);
});
test('save failure revokes only fresh local subscription; explicit disable removes server subscription first',async()=>{
 const f=fixture({failSave:true});await assert.rejects(enableQuestionPush(key,f.dependencies));assert.equal(f.calls.at(-1),'unsubscribe');
 const d=fixture();await disableQuestionPush(d.dependencies);
 assert.deepEqual(d.calls,[['/api/human-questions/push/subscriptions','DELETE',{endpoint:'https://push.invalid/opaque'}],'unsubscribe']);
});
test('one plain Russian line names sources silent for 15 minutes, nothing otherwise',()=>{
 assert.equal(silentSourcesLine(undefined),'');
 assert.equal(silentSourcesLine([]),'');
 const since=Date.UTC(2026,11,29,9,5)/1000;
 const line=silentSourcesLine([{source:'codex:server-100:codex-local',since},{source:'goal',since:since+60}]);
 assert.equal(line.split('\n').length,1);
 assert.match(line,/^Не отвечают с \d\d:\d\d: codex на server-100 \(codex-local\), общие дела\. Уведомления о новых вопросах оттуда не придут, пока они не ответят\.$/);
 assert.match(silentSourcesLine([{source:'workflow',since}]),/^Не отвечает с \d\d:\d\d: workflow\. Уведомления о новых вопросах оттуда не придут, пока он не ответит\.$/);
});
