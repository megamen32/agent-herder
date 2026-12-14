import {test} from 'node:test';
import assert from 'node:assert/strict';
import {webcrypto, createHash} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import vm from 'node:vm';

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
  const run = (op,id='abc')=>native(read,{op,id,limit:10,gateDenied:true,scope:createHash('sha256').update('fixture').digest('hex')});
  assert.equal((await run('read')).value?.messages[0]?.id,'m');
  assert.equal((await run('list')).value?.join(),'abc');
  assert.ok((await run('read','other')).error);
  state.dataUpdatedAt -= 120000;
  assert.ok((await run('read')).error);
  dataset.themeAccountId = 'other';
  assert.ok((await run('list')).error);
  assert.equal(calls,0);
});
