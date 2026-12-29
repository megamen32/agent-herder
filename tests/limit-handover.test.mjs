import test from 'node:test';
import assert from 'node:assert/strict';
import main, { needsLetter, nextMove } from '../crates/herder/workflows/limit-handover.ts';

const channel = 'claude-web:chan_01Room';
const reset = 1798260000000;
const minute = 60000;
const limited = { status:'limited', window:'five_hour', resets_at_ms:reset };
const config = { enabled:true, channel, project:'project', brief:'Keep releases paused.', folder:'/repo',
  route:[{ instance_ref:'worker', model:'model' }] };

test('time boundaries and clearance', () => {
  const item = { reset, report:'last', rounds:0, phase:'answered' };
  for (const [prior, reading, remaining, expected] of [
    [null, limited, 10, 'start'], [null, limited, 9, 'wait'], [null, {status:'unknown'}, 12, 'wait'],
    [item, limited, 11, 'continue'], [item, limited, 10, 'wait'], [{...item, rounds:6}, limited, 11, 'continue'],
    [item, {status:'ok'}, 11, 'return'], [item, {status:'unknown'}, 11, 'wait'],
    [item, null, 0, 'return'], [{...item, phase:'asking',report:''}, null, -15, 'return'],
  ]) assert.equal(nextMove(prior, reading, reset - remaining * minute), expected);
});

test('only proven unsent starts retry, with capped delays and one winning tick', async () => {
  const f=setup(); f.time=reset-60*minute;
  f.failure=Object.assign(Error('opaque'),{unsent:true});
  await main();
  for(const [index,delay] of [1,2,5,10,10].entries()) {
    f.time+=delay*minute-1; await main(); assert.equal(f.asks.length,index+1);
    f.time++; await Promise.all([main(),main()]); assert.equal(f.asks.length,index+2);
    assert.equal(f.asks.at(-1).options.session,undefined);
  }
  f.time=reset-9*minute; await main(); assert.equal(f.asks.length,6);
  f.time=reset; await main(); assert.equal(f.rows[0].value.phase,'done');
  assert.equal(f.deliveries.length,0);
});

test('ambiguous start stays claimed even with a busy error', async () => {
  const f=setup(); f.failure=Error('busy 502'); await main();
  f.time+=10*minute; await main(); assert.equal(f.asks.length,1);
});

test('unsent continuation restores report, original session and round budget', async () => {
  const f=setup(); await main(); f.failure={unsent:true}; await main();
  assert.equal(f.rows[0].value.phase,'answered');
  assert.equal(f.rows[0].value.rounds,0);
  f.time+=minute; f.failure=null; await main();
  assert.equal(f.asks.length,3); assert.match(f.asks[2].prompt,/done: sent/);
  assert.equal(f.asks[2].options.session,'session:deputy');
});

function setup() {
  const f = { time:reset-30*minute, reading:limited, asks:[], deliveries:[], letters:[], joins:[], rows:[], warnings:[] };
  globalThis.now = async () => f.time;
  globalThis.log = async value => f.warnings.push(value);
  globalThis.state = {
    get:async () => config, list:async () => structuredClone(f.rows),
    set:async (key,value,{expectedRevision}) => {
      const row = f.rows.find(r=>r.key===key);
      assert.equal(key.includes('chan_01Room'),true);
      if ((row?.revision ?? 0)!==expectedRevision) throw Error('workflow state revision conflict');
      const saved={key,value,revision:expectedRevision+1,last_writer_run:'run'};
      if (row) Object.assign(row,saved); else f.rows.push(saved);
      return structuredClone(saved);
    },
  };
  globalThis.herder = async (tool,args) => {
    if(tool==='session_status') { assert.deepEqual(args,{session_ref:channel,include_limit:true}); return {limit:f.reading}; }
    if(tool==='goal_list') return {goals:[{title:'finish this'}]};
    if(tool==='mailbox_read') return {posts:[{tag:'important',text:'urgent'}]};
    if(tool==='workflow_status') return {run:{child_session_ref:'session:deputy'}};
    if(tool==='mailbox_join') { f.joins.push(args); return {joined:true}; }
    if(tool==='mailbox_post') { f.letters.push(args); if(f.mailError) throw Error('busy'); return {seq:1}; }
    throw Error(tool);
  };
  globalThis.ask = async (prompt, options) => {
    assert.equal(options.onlyUnsent,true);
    assert.equal(f.rows[0].value.phase,'asking');
    f.asks.push({prompt,options});
    if(f.failure) throw f.failure;
    return f.answer ?? 'done: sent';
  };
  globalThis.deliver = async args => {
    f.deliveries.push(args);
    if(f.error) throw Error(JSON.stringify(f.error));
  };
  return f;
}

test('two ticks, restart, archived session, new current session and one report', async () => {
  const f=setup();
  await Promise.all([main(),main()]);
  assert.equal(f.asks.length,1);
  assert.match(f.asks[0].prompt,/finish this/);
  assert.match(f.asks[0].prompt,/urgent/);
  assert.equal(f.asks[0].options.questions,false);
  assert.equal(f.asks[0].options.route[0].instance,'worker');
  f.rows=JSON.parse(JSON.stringify(f.rows));
  await main();
  assert.equal(f.asks[1].options.session,'session:deputy');
  assert.match(f.asks[1].prompt,/done: sent/);
  f.time=reset;
  f.error={code:'cloud_session_archived',effect:'none'};
  await main();
  f.error=null;
  await main(); await main();
  assert.equal(f.deliveries.length,2);
  assert.equal(f.deliveries[0].session_ref,channel);
  assert.deepEqual(f.deliveries[0],f.deliveries[1]);
  assert.equal(f.letters.length,0);
});

test('only an unconfirmed send needs a letter', () => {
  for (const [phase,expected] of [['done',false],['retry',false],['unknown',true]])
    assert.equal(needsLetter(phase),expected);
});

test('the letter is only a fallback: one hand-back wakes the coordinator once', async () => {
  for (const [error,letters] of [[null,0],[{effect:'none'},0],[{effect:'unknown'},1]]) {
    const f=setup(); await main(); f.time=reset; f.error=error;
    await main();
    assert.equal(f.letters.length,letters);
    if(letters) assert.equal(f.letters[0].nonce,f.deliveries[0].request_key);
  }
});

test('early clearance, ambiguous delivery and mailbox failure never repeat the channel send', async () => {
  for (const error of [null,{effect:'unknown'}]) {
    const f=setup(); await main(); f.reading={status:'ok'}; f.mailError=true; f.error=error;
    await main(); await main();
    assert.equal(f.deliveries.length,1);
    assert.equal(f.warnings.length>0,error!==null);
  }
});

test('three days: continue past six, pause on empty, stop on explicit completion and return once', async () => {
  const f=setup();
  f.time=reset-3*24*60*minute;
  const call=globalThis.herder;
  globalThis.herder=async ()=>{throw Error('busy')};
  await main(); assert.equal(f.asks.length,0);
  globalThis.herder=call;
  for(let i=0;i<8;i++) { f.answer=`progress ${i}`; await main(); }
  assert.equal(f.asks.length,8);
  f.answer=' '; await main();
  f.time+=5*minute-1; await main(); assert.equal(f.asks.length,9);
  f.time++; f.answer='finished\nNO_WORK_LEFT'; await main();
  f.time+=60*minute; await main(); assert.equal(f.asks.length,10);
  assert.match(f.asks.at(-1).prompt,/progress 7/);
  assert.ok(f.asks.slice(1).every(a=>a.options.session==='session:deputy'));
  f.time=reset; f.reading=null; await main(); await main();
  assert.equal(f.deliveries.length,1);
});

test('a second reset can start once the first report has gone back', async () => {
  const f=setup(); await main(); f.time=reset; await main();
  f.reading={...limited,resets_at_ms:reset+3600000};
  globalThis.ask=async (prompt,options)=>{f.asks.push({prompt,options});return 'next report'};
  await main(); assert.equal(f.asks.length,2); assert.equal(f.rows.length,2);
});

test('a lost delivery reply freezes this reset only; another reset can still start', async () => {
  const f=setup(); await main();
  f.rows[0].value.phase='returning';
  await main(); assert.equal(f.deliveries.length,0);
  f.time=reset; f.reading={...limited,resets_at_ms:reset+3600000};
  globalThis.ask=async (prompt,options)=>{f.asks.push({prompt,options});return 'next report'};
  await main(); assert.equal(f.asks.length,2);
});

test('two return ticks share one admission and a rejected fallback letter only warns', async () => {
  const f=setup(); await main(); f.time=reset; f.mailError=true; f.error={effect:'unknown'};
  await Promise.all([main(),main()]);
  assert.equal(f.rows[0].value.phase,'unknown');
  assert.equal(f.deliveries.length,1);
  assert.equal(f.letters.length,1);
  assert.equal(f.letters[0].to[0],'coordinator@project');
  assert.ok(f.warnings.some(w=>w.tool==='mailbox_post'));
});

test('early clearance returns the last report even during a continuation', async () => {
  const f=setup(); await main();
  f.rows[0].value.phase='asking';
  f.reading={status:'ok'};
  await main(); assert.equal(f.deliveries.length,1);
  assert.match(f.deliveries[0].message,/done: sent/);
});

test('a silent deputy is named after grace, late answers cannot reopen the return', async () => {
  const f=setup();
  let finish, started;
  const signal=new Promise(r=>{started=r});
  f.answer=new Promise(r=>{finish=r});
  const ask=globalThis.ask;
  globalThis.ask=(...args)=>{started();return ask(...args)};
  const active=main(); await signal;
  f.time=reset+14*minute; await main(); assert.equal(f.deliveries.length,0);
  f.time+=minute; await main(); finish('late'); await active; await main();
  assert.equal(f.deliveries.length,1);
  assert.match(f.deliveries[0].message,/session:deputy/);
});

test('the working deputy holds the role once and gives it back with the work', async () => {
  const f=setup(); let answer;
  const ask=globalThis.ask;
  globalThis.ask=async (...args) => { await new Promise(done=>{answer=done}); return ask(...args); };
  const first=main();
  while(!answer) await new Promise(setImmediate);
  await main(); await main();
  assert.equal(f.joins.length,1);
  assert.equal(f.joins[0].role,'deputy');
  assert.equal(f.joins[0].topic,'project');
  assert.equal(f.joins[0].session,'session:deputy');
  answer(); await first;
  assert.equal(f.rows[0].value.phase,'answered');
  f.time=reset; await main(); await main();
  assert.equal(f.joins.length,2);
  assert.equal(f.joins[1].release,true);
  assert.equal(f.deliveries.length,1);
});

const seen = (reading, time) => ({ ...reading, seen_at:new Date(time).toISOString() });

test('the same reset used up again after an early hand-back gets a second deputy, report and role', async () => {
  const f=setup(); f.answer='first\nNO_WORK_LEFT'; await main(); await main();
  f.reading=seen({status:'ok'},f.time); await main();
  assert.equal(f.rows.find(r=>r.key.includes('handover:')).value.phase,'done'); assert.equal(f.asks.length,1);
  f.reading=seen(limited,f.time-minute); f.time+=minute; await main();
  assert.equal(f.asks.length,1,'a rejection older than the clearance starts nothing');
  f.answer='second report\nNO_WORK_LEFT'; f.reading=seen(limited,f.time); await main();
  assert.equal(f.asks.length,2);
  assert.equal(f.asks[1].options.session,undefined);
  assert.doesNotMatch(f.asks[1].prompt,/Last report/);
  await main(); assert.equal(f.joins.filter(j=>j.role==='deputy'&&!j.release).length,2);
  f.time=reset; await main();
  assert.equal(f.deliveries.length,2);
  assert.notEqual(f.deliveries[0].request_key,f.deliveries[1].request_key);
  assert.match(f.deliveries[1].message,/second report/);
  await main(); assert.equal(f.deliveries.length,2);
});

test('only a finished hand-back can start again, and only by a newer rejection', () => {
  const time=reset-30*minute, done={ reset, report:'last', rounds:2, phase:'done', endedAt:new Date(time-minute).toISOString().replace('Z','') };
  for (const [item, reading, expected] of [
    [done, seen(limited,time), 'start'], [done, seen(limited,time-minute), 'wait'], [done, limited, 'wait'],
    [done, seen({status:'ok'},time), 'wait'], [{...done,endedAt:undefined}, seen(limited,time), 'start'],
    [{...done,phase:'unknown'}, seen(limited,time), 'wait'], [{...done,phase:'returning'}, seen(limited,time), 'wait'],
  ]) assert.equal(nextMove(item, reading, time), expected);
  assert.equal(nextMove(done, seen(limited,time), reset-9*minute), 'wait');
});

test('a refused return keeps the time of its clearance, so a newer rejection still starts a deputy', async () => {
  const f=setup(); await main(); f.reading=seen({status:'ok'},f.time); f.error={effect:'none'}; await main();
  f.error=null; f.time+=minute; f.reading=seen(limited,f.time); await main();
  assert.equal(f.deliveries.length,2); assert.equal(f.deliveries[0].request_key,f.deliveries[1].request_key);
  await main(); assert.equal(f.asks.length,2);
});
