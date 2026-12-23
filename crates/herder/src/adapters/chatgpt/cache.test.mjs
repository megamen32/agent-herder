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
  // The fixture identity was seen before any row was cached, so no row is pre-switch.
  context[Symbol.for('agent-herder.chatgpt.identity-epoch')] = {key:'fixture\nuser', since:0};
  const native = await load('native.js'), read = await load('read.js');
  const run = (op,id='abc')=>native(read,{op,id,limit:10,gateDenied:true,cachePolicy:{maxAge:30000,reuse:15000,sidebar:true},scope:createHash('sha256').update('fixture').digest('hex')});
  assert.equal((await run('read')).value?.messages[0]?.id,'m');
  const node = (role,id,innerText) => ({getAttribute:key=>key==='data-message-id'?id:key==='data-message-author-role'?role:null,innerText});
  const user=node('user','m','hello'), answer=node('assistant','live','streamed answer');
  const promptNode=(id,innerText)=>({innerText,getClientRects:()=>[],getAttribute:k=>k==='data-accepted-prompt-id'?id:null});
  const finalNode={innerText:'PONG',getAttribute:()=>null,matches:()=>true,getClientRects:()=>[],
    closest:()=>({}),querySelector:()=>({getAttribute:()=> 'new-answer'})};
  context.getComputedStyle=()=>({visibility:'visible'});
  const stopButton={getAttribute:k=>k==='data-testid'?'stop-button':null,getClientRects:()=>[1],matches:()=>false};
  const display=()=>native(read,{op:'read',id:'abc',displayOnly:true,gateDenied:true,
    cachePolicy:{mounted:true,maxAge:30000},scope:createHash('sha256').update('fixture').digest('hex')});
  context.document.querySelectorAll=()=>[promptNode('m','hello'),promptNode('next','ping'),finalNode];
  const live=(await display()).value;
  assert.equal(live.messages.map(m=>m.text).join(','),'hello,ping,PONG');
  assert.equal(live.omitted,true);
  // A reply built from the DOM carries no end-of-turn evidence, whatever the page shows: a hidden tab has no stop button while the
  // turn runs and its DOM lags (live 23.12). Only data of the page or its stream can say that a turn ended.
  const pong=live.messages.find(m=>m.text==='PONG'), ping=live.messages.find(m=>m.text==='ping');
  assert.deepEqual([pong.completionStatus,pong.endTurn,ping.completionStatus,ping.endTurn],[undefined,undefined,undefined,undefined]);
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
  // A long tool-using turn (many silent response rows, one huge answer) still reaches its prompt.
  const silent = () => ({getAttribute:()=>null,matches:()=>true,innerText:''});
  const huge = {getAttribute:()=>null,matches:()=>true,innerText:'x'.repeat(700*1024)+'END'};
  context.document.querySelectorAll = () => [prompt,...Array.from({length:60},silent),huge,silent()];
  const long = (await watchdogRead()).value.watchdog_nodes;
  assert.equal(long[0].accepted,'m');
  assert.equal(long.length,63);
  assert.ok(long.at(-2).text.endsWith('END') && long.at(-2).text.length<=512*1024);
  context.document.querySelectorAll = () => [];
  assert.equal((await watchdogRead()).value?.watchdog_nodes.length,0);
  dataset.themeAccountId = 'other';
  assert.ok((await run('list')).error);
  assert.equal(calls,0);
});

test('query-cache data from before an account switch is never reused', async () => {
  const epochSlot = Symbol.for('agent-herder.chatgpt.identity-epoch');
  const hashOf = value => createHash('sha256').update(value).digest('hex');
  const dataset = {themeAccountId:'A', themeUserId:'u'};
  const message = text => ({conversation_id:'abc', current_node:'m',
    mapping:{m:{message:{id:'m',author:{role:'user'},content:{content_type:'text',parts:[text]}}}}});
  const fetched = [];
  const state = {status:'success', dataUpdatedAt:Date.now() - 1000, data:message('from-A')};
  const client = {getQueryCache:()=>({getAll:()=>[{queryKey:['chatgpt-conversation','abc'],state,isActive:()=>false}]})};
  const context = vm.createContext({crypto:webcrypto,TextEncoder,TextDecoder,URL,performance,setTimeout,clearTimeout,
    location:{origin:'https://chatgpt.com',pathname:'/c/abc',href:'https://chatgpt.com/c/abc',search:'',hash:''},
    document:{documentElement:{dataset},querySelector:()=>({__reactFiberTest:{memoizedProps:{client}}}),querySelectorAll:()=>[]},
    fetch:async url => {
      fetched.push(String(url));
      if (String(url).includes('/api/auth/session')) {
        return Response.json({account:{id:'B'},user:{id:'u'},accessToken:'t'});
      }
      return Response.json(message('from-B'));
    }});
  vm.runInContext('globalThis.window=globalThis',context);
  // A (account, user) first seen a minute ago; the cached query row was fetched a second ago.
  context[epochSlot] = {key:'A\nu', since:Date.now() - 60000};
  const load = async file => vm.runInContext(`(${await readFile(new URL(file,import.meta.url),'utf8')})`, context);
  const native = await load('native.js'), read = await load('read.js');
  const run = account => native(read,{op:'read',id:'abc',gateDenied:false,
    cachePolicy:{maxAge:30000,reuse:15000,mounted:false},scope:hashOf(account)});
  const cases = [
    {account:'A', text:'from-A', fetches:0},
    {account:'B', text:'from-B', fetches:2},
  ];
  for (const {account, text, fetches} of cases) {
    dataset.themeAccountId = account;
    fetched.length = 0;
    const result = await run(account);
    assert.equal(result.value?.messages[0]?.text, text, `account ${account}`);
    assert.equal(fetched.length, fetches, `fetches for account ${account}`);
  }
});

test('a mounted stale query cache is refetched when the page shows prompts it lacks', async () => {
  const hashOf = value => createHash('sha256').update(value).digest('hex');
  const turn = (id, role, text, parent) => ({id, parent, message:{id, author:{role}, content:{content_type:'text', parts:[text]}}});
  const stale = {conversation_id:'abc', current_node:'m', mapping:{m:turn('m','user','hello')}};
  const fresh = {conversation_id:'abc', current_node:'n', mapping:{m:turn('m','user','hello'), n:turn('n','assistant','later','m')}};
  const prompt = id => ({getAttribute:k=>k==='data-accepted-prompt-id'?id:null});
  const setup = async (live, prompts) => {
    const dataset = {themeAccountId:'A', themeUserId:'u'};
    const state = {status:'success', dataUpdatedAt:Date.now() - 3600_000, data:stale};
    const client = {getQueryCache:()=>({getAll:()=>[{queryKey:['chatgpt-conversation','abc'],state,isActive:()=>true}]})};
    const fetched = [];
    const context = vm.createContext({crypto:webcrypto,TextEncoder,TextDecoder,URL,performance,setTimeout,clearTimeout,
      location:{origin:'https://chatgpt.com',pathname:'/c/abc',href:'https://chatgpt.com/c/abc',search:'',hash:''},
      document:{documentElement:{dataset},querySelector:()=>({__reactFiberTest:{memoizedProps:{client}}}),querySelectorAll:()=>prompts.map(prompt)},
      fetch:async url => {
        fetched.push(String(url));
        if (!live) throw Error('offline');
        if (String(url).includes('/api/auth/session')) return Response.json({account:{id:'A'},user:{id:'u'},accessToken:'t'});
        return Response.json(fresh);
      }});
    vm.runInContext('globalThis.window=globalThis',context);
    context[Symbol.for('agent-herder.chatgpt.identity-epoch')] = {key:'A\nu', since:0};
    const load = async file => vm.runInContext(`(${await readFile(new URL(file,import.meta.url),'utf8')})`, context);
    const native = await load('native.js'), read = await load('read.js');
    const result = await native(read,{op:'read',id:'abc',displayOnly:true,gateDenied:false,
      cachePolicy:{maxAge:30000,reuse:15000,mounted:true},scope:hashOf('A')});
    return {text:result.value.messages.map(m => m.text).join(','), fetched};
  };
  // (live conversation reachable, prompts on the page) -> display text, fetches
  const knownOnly = await setup(true, ['m']);
  assert.deepEqual([knownOnly.text, knownOnly.fetched.length], ['hello', 0]);
  const ahead = await setup(true, ['m', 'next']);
  assert.equal(ahead.text, 'hello,later');
  assert.ok(ahead.fetched.some(url => url.includes('/backend-api/conversations/abc')));
  // The live read failing keeps the cached display instead of an error.
  assert.equal((await setup(false, ['m', 'next'])).text, 'hello');
});

test('after done the held tab refetches the conversation once and reads the whole answer', async () => {
  const hashOf = value => createHash('sha256').update(value).digest('hex');
  const message = (id, role, text, extra = {}) => ({id, message:{id, create_time:extra.t ?? 1, author:{role}, content:{content_type:'text', parts:[text]}, ...extra.m}});
  const partial = 'a'.repeat(84), whole = 'b'.repeat(2573);
  const stale = {conversation_id:'abc', current_node:'n', mapping:{m:{...message('m','user','hello'),parent:null}, n:{...message('n','assistant',partial,{t:2,m:{status:'in_progress',end_turn:false}}),parent:'m'}}};
  const fresh = {conversation_id:'abc', current_node:'n', mapping:{m:{...message('m','user','hello'),parent:null}, n:{...message('n','assistant',whole,{t:2,m:{status:'finished_successfully',end_turn:true}}),parent:'m'}}};
  const run = async (refreshAfter, data = stale, gateDenied = false) => {
    const dataset = {themeAccountId:'A', themeUserId:'u'};
    const state = {status:'success', dataUpdatedAt:Date.now() - 1000, data};
    const client = {getQueryCache:()=>({getAll:()=>[{queryKey:['chatgpt-conversation','abc'],state,isActive:()=>true}]})};
    const fetched = [];
    const context = vm.createContext({crypto:webcrypto,TextEncoder,TextDecoder,URL,performance,setTimeout,clearTimeout,
      location:{origin:'https://chatgpt.com',pathname:'/c/abc',href:'https://chatgpt.com/c/abc',search:'',hash:''},
      document:{documentElement:{dataset},querySelector:()=>({__reactFiberTest:{memoizedProps:{client}}}),querySelectorAll:()=>[]},
      fetch:async url => {
        fetched.push(String(url));
        if (String(url).includes('/api/auth/session')) return Response.json({account:{id:'A'},user:{id:'u'},accessToken:'t'});
        return Response.json(fresh);
      }});
    vm.runInContext('globalThis.window=globalThis',context);
    context[Symbol.for('agent-herder.chatgpt.identity-epoch')] = {key:'A\nu', since:0};
    const load = async file => vm.runInContext(`(${await readFile(new URL(file,import.meta.url),'utf8')})`, context);
    const native = await load('native.js'), read = await load('read.js');
    const result = await native(read,{op:'read',id:'abc',gateDenied,refreshAfter,
      cachePolicy:{maxAge:30000,reuse:15000,mounted:false},scope:hashOf('A')});
    const answer = result.value.messages.find(m => m.role === 'assistant');
    return {length:answer.text.length, endTurn:answer.endTurn, loads:fetched.filter(url => url.includes('/backend-api/conversations/abc')).length};
  };
  assert.deepEqual(await run(undefined), {length:84, endTurn:false, loads:0}, 'no done: the cache as it is, no load');
  assert.deepEqual(await run(1234), {length:2573, endTurn:true, loads:1}, 'done: one load, the whole answer');
  assert.deepEqual(await run(1234, fresh), {length:2573, endTurn:true, loads:0}, 'the cache already has the end: no load');
  assert.deepEqual(await run(1234, stale, true), {length:84, endTurn:false, loads:0}, 'the gate is closed (cooldown, gap): the cache as it is');
});
