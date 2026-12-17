import {test} from 'node:test';
import assert from 'node:assert/strict';
import {webcrypto, createHash} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import vm from 'node:vm';

test('offline activity and page history reuse never start a second fetch', async () => {
  const dataset={themeAccountId:'fixture',themeUserId:'user'};
  const location={origin:'https://chatgpt.com',pathname:'/c/abc',href:'https://chatgpt.com/c/abc'};
  const data={conversation_id:'abc',current_node:'m',mapping:{m:{message:{id:'m',author:{role:'user'},content:{content_type:'text',parts:['hello']}}}}};
  let calls=0;
  const context=vm.createContext({performance,crypto:webcrypto,TextEncoder,TextDecoder,URL,location,setTimeout:(fn,ms)=>setTimeout(fn,ms).unref(),
    document:{documentElement:{dataset},readyState:'loading',querySelector:()=>null},
    fetch:async()=>++calls===1?Response.json(data):new Response(null,{status:429,headers:{'Retry-After':'987'}})});
  vm.runInContext('globalThis.window=globalThis',context);
  const load=async file=>vm.runInContext(`(${await readFile(new URL(file,import.meta.url),'utf8')})`,context);
  const native=await load('native.js'),read=await load('read.js');
  const run=op=>native(read,{op,id:'abc',gateDenied:true,cachePolicy:{localOnly:op==='activity',reuse:15000,maxAge:30000,observeBytes:1048576},scope:createHash('sha256').update('fixture').digest('hex')});
  assert.equal((await run('activity')).value?.activity,'unknown');
  const wrapped=context.fetch;
  assert.equal(calls,0);
  const response=await context.fetch('/backend-api/conversation/abc');
  assert.deepEqual(await response.json(),data);
  assert.equal((await run('read')).value?.messages[0]?.text,'hello');
  assert.equal(context.fetch,wrapped);
  assert.equal((await context.fetch('/backend-api/conversation/abc')).status,429);
  const limited=await run('read');
  assert.equal(limited.status,429);
  assert.equal(limited.retryAfter,'987');
  dataset.themeAccountId='other';
  assert.ok((await run('read')).error);
  assert.equal(calls,2);
});

test('a session recheck propagates 429 and pre-click proof without retry', async () => {
  let calls = 0;
  const native = vm.runInNewContext(`(${await readFile(new URL('native.js',import.meta.url),'utf8')})`, {
    crypto:webcrypto,TextEncoder,location:{origin:'https://chatgpt.com'},
    fetch:async()=>++calls === 1 ? Response.json({account:{id:'fixture'},accessToken:'fixture'}) :
      new Response(null,{status:429,headers:{'Retry-After':'987'}}),
  });
  const result = await native(async (_, {sameAccount}) => {
    try { return await sameAccount(); } catch (error) { throw Object.assign(error,{beforeClick:true}); }
  },{op:'click',scope:createHash('sha256').update('fixture').digest('hex')});
  assert.equal(result.status,429);
  assert.equal(result.retryAfter,'987');
  assert.equal(result.beforeClick,true);
  assert.equal(calls,2);
});

test('passive snapshots and sidebar work offline, reject stale or unrelated data', async () => {
  const dataset = {themeAccountId:'fixture', themeUserId:'user'};
  const state = {status:'success', dataUpdatedAt:Date.now(), data:{conversation_id:'abc', current_node:'m',
    mapping:{m:{message:{id:'m',author:{role:'user'},content:{content_type:'text',parts:['hello']}}}}}};
  const client = {getQueryCache:()=>({getAll:()=>[{queryKey:['chatgpt-conversation','abc'],state,isActive:()=>true}]})};
  const sidebarHistory = {accountId:'fixture',chats:Promise.resolve({offset:0,items:[{id:'abc'}],total:1})};
  let calls = 0;
  const context = vm.createContext({crypto:webcrypto,TextEncoder,performance, setTimeout,clearTimeout,
    location:{origin:'https://chatgpt.com',pathname:'/c/abc',href:'https://chatgpt.com/c/abc'},
    document:{documentElement:{dataset},querySelector:()=>({__reactFiberTest:{memoizedProps:{client}}}),querySelectorAll:()=>[user,answer]},
    window:{__reactRouterDataRouter:{state:{loaderData:{root:{sidebarHistory}}}}},
    fetch:()=>{calls++;throw Error('offline')}});
  const load = async file => vm.runInContext(`(${await readFile(new URL(file,import.meta.url),'utf8')})`, context);
  const native = await load('native.js'), read = await load('read.js');
  const run = (op,id='abc')=>native(read,{op,id,limit:10,gateDenied:true,cachePolicy:{maxAge:30000,reuse:15000,sidebar:true},scope:createHash('sha256').update('fixture').digest('hex')});
  assert.equal((await run('read')).value?.messages[0]?.id,'m');
  const node = (role,id,innerText) => ({getAttribute:key=>key==='data-message-id'?id:key==='data-message-author-role'?role:null,innerText});
  const user=node('user','m','hello'), answer=node('assistant','live','streamed answer');
  const promptNode=(id,innerText)=>({innerText,getAttribute:k=>k==='data-accepted-prompt-id'?id:null});
  const finalNode={innerText:'PONG',getAttribute:()=>null,matches:()=>true,
    closest:()=>({}),querySelector:()=>({getAttribute:()=> 'new-answer'})};
  const display=()=>native(read,{op:'read',id:'abc',displayOnly:true,gateDenied:true,
    cachePolicy:{mounted:true,maxAge:30000},scope:createHash('sha256').update('fixture').digest('hex')});
  context.document.querySelectorAll=()=>[promptNode('m','hello'),promptNode('next','ping'),finalNode];
  const live=(await display()).value;
  assert.equal(live.messages.map(m=>m.text).join(','),'hello,ping,PONG');
  assert.equal(live.omitted,true);
  assert.equal(live.contiguous_tail_start,null);
  context.document.querySelectorAll=()=>[promptNode('unrelated','other'),finalNode];
  assert.equal((await display()).value.messages.length,1);
  context.document.querySelectorAll=()=>[user,answer];
  const watchdogRead = () => native(read,{op:'read',id:'abc',watchdogCacheOnly:true,gateDenied:true,cachePolicy:{maxAge:30000,reuse:15000,localOnly:true,mounted:true,sidebar:false},scope:createHash('sha256').update('fixture').digest('hex')});
  assert.equal((await watchdogRead()).value?.messages[0]?.id,'m');
  assert.equal((await watchdogRead()).value?.watchdog_nodes.at(-1).text,'streamed answer');
  state.data.mapping.m.parent='old';
  state.data.mapping.old={message:{id:'old',author:{role:'user'},content:{content_type:'text',parts:['older']}}};
  assert.equal((await watchdogRead()).value?.watchdog_nodes[0].id,'m');
  assert.equal((await run('list')).value?.join(),'abc');
  assert.ok((await run('read','other')).error);
  state.dataUpdatedAt -= 120000;
  assert.equal((await run('read')).error,'cache_miss');
  assert.equal((await watchdogRead()).value?.messages.at(-1)?.id,'m');
  context.document.querySelectorAll = () => [answer,user];
  assert.equal((await watchdogRead()).value.watchdog_nodes.at(-1).id,'m');
  context.document.querySelectorAll = () => [node('user','other','later'),answer];
  assert.equal((await watchdogRead()).value?.watchdog_nodes[0].id,'other');
  client.getQueryCache = () => ({getAll:()=>[]});
  context.document.querySelectorAll = () => [user];
  assert.equal((await watchdogRead()).value?.watchdog_nodes[0].id,'m');
  const prompt = {getAttribute:k=>k==='data-accepted-prompt-id'?'m':null};
  const response = {getAttribute:()=>null,matches:()=>true,innerText:'answer'};
  context.document.querySelectorAll = () => [prompt,response];
  assert.equal((await watchdogRead()).value?.watchdog_nodes.at(-1).text,'answer');
  context.document.querySelectorAll = () => [];
  assert.equal((await watchdogRead()).value?.watchdog_nodes.length,0);
  dataset.themeAccountId = 'other';
  assert.ok((await run('list')).error);
  assert.equal(calls,0);
});
