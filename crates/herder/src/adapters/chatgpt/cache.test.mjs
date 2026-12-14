import {test} from 'node:test';
import assert from 'node:assert/strict';
import {webcrypto, createHash} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import vm from 'node:vm';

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
  const client = {getQueryCache:()=>({getAll:()=>[{queryKey:['chatgpt-conversation','abc'],state}]})};
  const sidebarHistory = {accountId:'fixture',chats:Promise.resolve({offset:0,items:[{id:'abc'}],total:1})};
  let calls = 0;
  const context = vm.createContext({crypto:webcrypto,TextEncoder,performance, setTimeout,clearTimeout,
    location:{origin:'https://chatgpt.com',pathname:'/c/abc',href:'https://chatgpt.com/c/abc'},
    document:{documentElement:{dataset},querySelector:()=>({__reactFiberTest:{memoizedProps:{client}}})},
    window:{__reactRouterDataRouter:{state:{loaderData:{root:{sidebarHistory}}}}},
    fetch:()=>{calls++;throw Error('offline')}});
  const load = async file => vm.runInContext(`(${await readFile(new URL(file,import.meta.url),'utf8')})`, context);
  const native = await load('native.js'), read = await load('read.js');
  const run = (op,id='abc')=>native(read,{op,id,limit:10,gateDenied:true,cachePolicy:{maxAge:30000,reuse:15000,sidebar:true},scope:createHash('sha256').update('fixture').digest('hex')});
  assert.equal((await run('read')).value?.messages[0]?.id,'m');
  assert.equal((await run('list')).value?.join(),'abc');
  assert.ok((await run('read','other')).error);
  state.dataUpdatedAt -= 120000;
  assert.equal((await run('read')).error,'cache_miss');
  dataset.themeAccountId = 'other';
  assert.ok((await run('list')).error);
  assert.equal(calls,0);
});
