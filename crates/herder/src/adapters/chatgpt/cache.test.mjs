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
  // The data of the page end at the prompt (a stream cut mid-turn leaves no text of the answer, live 24.12) while the page shows a
  // finished answer after it: its text is read as drawn, with no claim about the end of the turn; never with a stop button.
  context.document.querySelectorAll=()=>[promptNode('m','hello'),finalNode];
  const afterCut=(await display()).value.messages;
  assert.equal(afterCut.map(m=>m.id).join(),'m,new-answer');
  assert.equal(JSON.stringify([afterCut[1].text,afterCut[1].endTurn??null,afterCut[1].completionStatus??null]),JSON.stringify(['PONG',null,null]));
  context.document.querySelectorAll=()=>[promptNode('m','hello'),finalNode,stopButton];
  assert.equal((await display()).value.messages.map(m=>m.id).join(),'m','a page that is writing');
  // The label of the button that folds a long prompt is no part of it.
  const more={innerText:'Показать ещё'}, folding={...promptNode('next','ping\nПоказать ещё'),querySelectorAll:()=>[more]};
  context.document.querySelectorAll=()=>[promptNode('m','hello'),folding,finalNode];
  assert.equal((await display()).value.messages.find(m=>m.id==='next').text,'ping');
  context.document.querySelectorAll=()=>[promptNode('unrelated','other'),finalNode];
  assert.equal((await display()).value.messages.length,1);
  context.document.querySelectorAll=()=>[user,answer];
  // The page's data are an old copy; the read also carries what the page itself shows, with the prompts' texts.
  const shown=(attributes,innerText,extra={})=>({innerText,getAttribute:k=>attributes[k]??null,...extra});
  const folded=shown({},'long text\nПоказать ещё',{querySelectorAll:()=>[{innerText:'Показать ещё'}]});
  context.document.querySelectorAll=()=>[shown({'data-accepted-prompt-id':'m'},'hello'),
    shown({'data-message-author-role':'user','data-message-id':'p1'},'',{querySelector:()=>folded}),shown({'data-dil-message-id':'a1'},'done')];
  const read1=JSON.parse(JSON.stringify((await run('read')).value));
  assert.deepEqual(read1.messages.map(m=>m.id),['m']);
  assert.deepEqual(read1.page_nodes,[{accepted:'m',role:null,id:null,response:null,text:'hello',buttons:[]},
    {accepted:null,role:'user',id:'p1',response:null,text:'long text\nПоказать ещё',buttons:['Показать ещё']},{accepted:null,role:null,id:null,response:'a1'}]);
  // The nodes are an aid: however long the page is, they stay far below what the bridge carries, the newest first.
  context.document.querySelectorAll=()=>Array.from({length:50},(_,i)=>shown({'data-accepted-prompt-id':'p'+i},'x'.repeat(70000),{querySelectorAll:()=>[{innerText:'y'.repeat(9000)}]}));
  const longPage=JSON.parse(JSON.stringify((await run('read')).value));
  assert.ok(JSON.stringify(longPage.page_nodes).length<400000);
  assert.equal(longPage.page_nodes.at(-1).accepted,'p49');
  assert.ok(longPage.page_nodes.at(-1).text.length>65536,'a cut prompt says that it is cut');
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

test('a list through the bridge shows the sidebar the page holds and never asks the site', async () => {
  const hashOf = value => createHash('sha256').update(value).digest('hex');
  const run = async (sidebar, listLocalOnly) => {
    const dataset = {themeAccountId:'A', themeUserId:'u'};
    const fetched = [];
    const loaderData = sidebar ? {route:{sidebarHistory:{accountId:'A', chats:{offset:0, total:1, items:[{id:'6b2b8c27-fab0-83e8-84e9-782dd4d8bd0c', title:'t'}]}}}} : {};
    const context = vm.createContext({crypto:webcrypto,TextEncoder,TextDecoder,URL,performance,setTimeout,clearTimeout,
      location:{origin:'https://chatgpt.com',pathname:'/',href:'https://chatgpt.com/',search:'',hash:''},
      document:{documentElement:{dataset},querySelector:()=>null,querySelectorAll:()=>[]},
      fetch:async url => {
        fetched.push(String(url));
        if (String(url).includes('/api/auth/session')) return Response.json({account:{id:'A'},user:{id:'u'},accessToken:'t'});
        return Response.json({items:[{id:'6b2b8c27-fab0-83e8-84e9-782dd4d8bd0d'}], total:1});
      }});
    vm.runInContext('globalThis.window=globalThis',context);
    context.__reactRouterDataRouter = {state:{loaderData}};
    context[Symbol.for('agent-herder.chatgpt.identity-epoch')] = {key:'A\nu', since:0};
    const load = async file => vm.runInContext(`(${await readFile(new URL(file,import.meta.url),'utf8')})`, context);
    const native = await load('native.js'), read = await load('read.js');
    const result = await native(read,{op:'list',offset:0,limit:50,gateDenied:false,listLocalOnly,
      cachePolicy:{maxAge:30000,reuse:15000,mounted:false,sidebar:true},scope:hashOf('A')});
    return {ids:(result.value?.items ?? result.value ?? []).map?.(item => item.id ?? item) ?? [], error:result.error, lists:fetched.filter(url => url.includes('/backend-api/conversations')).length};
  };
  const shown = await run(true, true);
  assert.deepEqual([shown.lists, shown.ids.length], [0, 1], 'the sidebar of the page, no request');
  const none = await run(false, true);
  assert.deepEqual([none.lists, none.error], [0, 'cache_miss'], 'nothing the page holds: a miss, no request');
});

// What our own code asks of the site, counted apart from the page's own requests: the account of an operation comes from
// the document (every operation), and a request of ours is made only when an operation really needs one and the gate allows it.
async function runNative(operation, request, {dataset = {themeAccountId:'A', themeUserId:'u'}} = {}) {
  const hashOf = value => createHash('sha256').update(value).digest('hex');
  const own = [];
  const context = vm.createContext({crypto:webcrypto,TextEncoder,TextDecoder,URL,performance,setTimeout,clearTimeout,
    location:{origin:'https://chatgpt.com',pathname:'/c/abc',href:'https://chatgpt.com/c/abc',search:'',hash:''},
    document:{documentElement:{dataset},querySelector:()=>null,querySelectorAll:()=>[]},
    fetch:async url => {
      own.push(new URL(String(url), 'https://chatgpt.com').pathname);
      if (String(url).includes('/api/auth/session')) return Response.json({account:{id:'A'},user:{id:'u'},accessToken:'t'});
      return Response.json({conversation_id:'abc', mapping:{}, current_node:null});
    }});
  vm.runInContext('globalThis.window=globalThis',context);
  context[Symbol.for('agent-herder.chatgpt.identity-epoch')] = {key:'A\nu', since:0};
  const native = vm.runInContext(`(${await readFile(new URL('native.js',import.meta.url),'utf8')})`, context);
  const result = await native(operation, {scope:hashOf('A'), ...request});
  return {result, own};
}

test('no operation asks the site for the account: the document names it', async () => {
  for (const op of ['baseline', 'fill', 'click', 'receipt', 'list', 'read', 'activity']) {
    const {result, own} = await runNative(async (_, {sameAccount}) => sameAccount(), {op, id:op === 'baseline' ? null : 'abc'});
    assert.equal(result.value, true, op);
    assert.deepEqual(own, [], `${op}: no request of ours`);
  }
});

test('a request of ours is made only when needed, and the token is fetched then, once', async () => {
  const {result, own} = await runNative(async (_, {conversation}) => conversation('abc', 1), {op:'read', id:'abc'});
  assert.equal(result.error, undefined, JSON.stringify(result));
  assert.deepEqual(own, ['/api/auth/session', '/backend-api/conversations/abc'], 'the token for the request, then the request');
});

test('a closed gate stops every request of ours, for any operation', async () => {
  for (const op of ['baseline', 'read', 'list', 'receipt']) {
    const {result, own} = await runNative(async (_, {conversation}) => conversation('abc', 1), {op, id:'abc', gateDenied:true});
    assert.equal(result.error, 'cache_miss', op);
    assert.deepEqual(own, [], `${op}: nothing was asked`);
  }
});

test('a page that does not name its account still asks the site, as before', async () => {
  const {result, own} = await runNative(async (_, {sameAccount}) => sameAccount(), {op:'click', id:'abc'}, {dataset:{}});
  assert.equal(result.value, true);
  assert.deepEqual(own, ['/api/auth/session', '/api/auth/session'], 'once for the account, once for the check, as before');
});

// Live 24.12 (pro100, turn 9): the first step of a turn with tools ends in a final message with `end_turn: true`, and the
// tool calls follow it. A page read in the middle of the turn must not take that message for the end of the turn.
test('a final message with end_turn before the tool calls of its turn is not the end of the turn', async () => {
  const dataset={themeAccountId:'fixture',themeUserId:'user'};
  const location={origin:'https://chatgpt.com',pathname:'/c/abc',href:'https://chatgpt.com/c/abc'};
  const node=(id,parent,author,extra={})=>({id,parent,message:{id,author:{role:author,...(extra.name&&{name:extra.name})},content:{content_type:extra.kind??'text',parts:[extra.text??'']},status:'finished_successfully',end_turn:extra.end??null,channel:extra.channel??null,recipient:extra.recipient??'all',create_time:extra.t??1,...(extra.sources&&{metadata:{is_merged_message:true,source_message_ids:extra.sources}})}});
  const mapping={
    u0:node('u0',null,'user',{text:'first prompt'}),f0:node('f0','u0','assistant',{text:'old answer',end:true,channel:'final',t:2,sources:['p1','p2']}),
    u1:node('u1','f0','user',{text:'second prompt',t:3}),
    f1:node('f1','u1','assistant',{text:'step one',end:true,channel:'final',t:4}),
    c1:node('c1','f1','assistant',{recipient:'api_tool.call_tool',t:5}),
    t1:node('t1','c1','tool',{t:6}),
    f2:node('f2','t1','assistant',{text:'the real end',end:true,channel:'final',t:7}),
    u4:node('u4','f2','user',{text:'fourth prompt',t:8}),c4:node('c4','u4','assistant',{recipient:'functions.exec',t:9}),t4:node('t4','c4','tool',{name:'functions.exec',t:9}),
    f4:node('f4','t4','assistant',{text:'nothing was called',end:true,channel:'final',t:10}),
    u3:node('u3','f2','user',{text:'third prompt',t:8}),h3:node('h3','u3','assistant',{kind:'thoughts',t:9}),f3:node('f3','h3','assistant',{text:'thought about it',end:true,channel:'final',t:10}),
  };
  const called=(...calls)=>({calls,hidden:false});
  const read=async tip=>{
    let calls=0;
    const data={conversation_id:'abc',current_node:tip,mapping};
    const context=vm.createContext({performance,crypto:webcrypto,TextEncoder,TextDecoder,URL,location,setTimeout:(fn,ms)=>setTimeout(fn,ms).unref(),
      document:{documentElement:{dataset},readyState:'loading',querySelector:()=>null},fetch:async()=>Response.json(data)});
    vm.runInContext('globalThis.window=globalThis',context);
    const load=async file=>vm.runInContext(`(${await readFile(new URL(file,import.meta.url),'utf8')})`,context);
    const native=await load('native.js'),readJs=await load('read.js');
    const base={id:'abc',gateDenied:true,cachePolicy:{localOnly:false,reuse:15000,maxAge:30000,observeBytes:1048576},scope:createHash('sha256').update('fixture').digest('hex')};
    await native(readJs,{...base,op:'activity',cachePolicy:{...base.cachePolicy,localOnly:true}});
    await context.fetch('/backend-api/conversation/abc');
    const result=await native(readJs,{op:'read',id:'abc',gateDenied:true,cachePolicy:{localOnly:false,reuse:15000,maxAge:30000,observeBytes:1048576},scope:createHash('sha256').update('fixture').digest('hex')});
    if(!result.value) throw new Error(JSON.stringify(result));
    // The site joined two finals of the older turn into one: the reading names the parts.
    assert.equal(JSON.stringify(result.value.merged),'[{"id":"f0","sources":["p1","p2"]}]');
    return Object.fromEntries(JSON.parse(JSON.stringify(result.value.messages)).filter(m=>m.role==='assistant').map(m=>[m.id,[m.endTurn,m.tools]]));
  };
  // In the middle of the turn: the tool result is the tip of the branch.
  assert.deepEqual(await read('t1'),{f0:[true,called()],f1:[false,undefined]});
  // Ended: only the last final message ends the turn; the earlier answers of the turn do not, the older turn keeps its own end.
  // Live 26.12.2026: a chat answered turn after turn without one tool call; the end of a turn says whether it had any.
  assert.deepEqual(await read('f2'),{f0:[true,called()],f1:[false,undefined],f2:[true,called('tool','api_tool.call_tool')]});
  // Live 26.12.2026 14:03: Instant looked into its own catalogue (`functions.exec`), called no tool of the app and gave up.
  assert.deepEqual((await read('f4')).f4,[true,called('functions.exec')]);
  // A reasoning model hides its calls in its thoughts: nobody can say there was none.
  assert.deepEqual((await read('f3')).f3,[true,{calls:[],hidden:true}]);
});

test('a reading keeps the thinking effort, which tells the levels of one model apart',async()=>{
  const data=JSON.parse(await readFile(new URL('../../../tests/fixtures/chatgpt-runner/level_turn.conversation.json',import.meta.url),'utf8'));
  data.conversation_id='abc';
  const context=vm.createContext({performance,crypto:webcrypto,TextEncoder,TextDecoder,URL,location:{origin:'https://chatgpt.com',href:'https://chatgpt.com/c/abc',pathname:'/c/abc'},
    setTimeout:(fn,ms)=>setTimeout(fn,ms).unref(),document:{documentElement:{dataset:{themeAccountId:'fixture',themeUserId:'user'}},readyState:'loading',querySelector:()=>null},fetch:async()=>Response.json(data)});
  vm.runInContext('globalThis.window=globalThis',context);
  const load=async file=>vm.runInContext(`(${await readFile(new URL(file,import.meta.url),'utf8')})`,context);
  const native=await load('native.js'),readJs=await load('read.js');
  const base={id:'abc',gateDenied:true,cachePolicy:{localOnly:false,reuse:15000,maxAge:30000,observeBytes:1048576},scope:createHash('sha256').update('fixture').digest('hex')};
  await native(readJs,{...base,op:'activity',cachePolicy:{...base.cachePolicy,localOnly:true}});
  await context.fetch('/backend-api/conversation/abc');
  const result=await native(readJs,{...base,op:'read'});
  assert.deepEqual(JSON.parse(JSON.stringify(result.value.messages)).map(m=>[m.role,m.effort]),
    [['user',undefined],...Array(4).fill(['assistant','standard'])]);
});
