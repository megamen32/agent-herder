import { mkdtemp, writeFile, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createHash } from 'node:crypto';
import { describe, expect, it, vi } from 'vitest';
import { createNoticePlaceRuntime, createNoticePlaceSessionIdentity, loadNoticePlaceSecretReferences, createNoticePlaceCompletionRegistrar, createNoticePlaceRustAutopilotPort, createNoticePlaceSessionReadAdapter, noticePlaceSnapshot, noticePlaceSessionPage } from '../src/automation/v1-noticeplace-runtime.js';
import { composeNoticePlaceOwnerRead, noticePlaceOwnerNodeStatus } from '../src/automation/v1-noticeplace-owner-state.js';
import { classifyNoticePlaceExecution } from '../src/automation/v1-noticeplace-runtime.js';

describe('exact operation execution evidence', () => {
  const user={id:'u1',role:'user',text:'request'};
  const assistant={id:'a1',role:'assistant',parent_id:'u1',created:1,completed:2,partial:false,phase:'stop',text:'done'};
  const snapshot=(messages:unknown[],status='idle',complete=true)=>({sessionRef:'s1',nativeSessionId:'n1',revision:'rev',status,messages,complete});
  it('classifies only the exact linked terminal assistant, even with later operations',()=>{
    const history=[user,assistant,{id:'u2',role:'user'},{id:'a2',role:'assistant',parent_id:'u2',created:3,completed:4,phase:'stop',text:'other'}];
    expect(classifyNoticePlaceExecution(snapshot(history),'u1')).toMatchObject({execution_state:'succeeded',result:{text:'done'},execution_evidence:{user_message_id:'u1',assistant_message_id:'a1',revision:'rev'}});
    const failed=classifyNoticePlaceExecution(snapshot([user,{...assistant,terminal_failure:{cause:'provider',httpStatus:503,secret:'never'}}]),'u1');
    expect(failed).toMatchObject({execution_state:'failed',error:{cause:'provider',httpStatus:503}});
    expect(JSON.stringify(failed)).not.toContain('never');
  });
  it('requires exact nonterminal evidence and authoritative running status',()=>{
    const ongoing={...assistant,completed:null,phase:'tool-calls'};
    expect(classifyNoticePlaceExecution(snapshot([user,ongoing],'running'),'u1')).toMatchObject({execution_state:'running'});
    expect(classifyNoticePlaceExecution(snapshot([user,ongoing]),'u1')).toMatchObject({execution_state:'unknown'});
  });
  it.each([
    [[], 'u1', true], [[user,assistant], '', true], [[user,assistant], 'u1', false],
    [[user,{...assistant,parent_id:'wrong'}], 'u1', true], [[user,assistant,assistant], 'u1', true],
    [[user,user,assistant], 'u1', true], [[user,{...assistant,phase:'tool-calls'}], 'u1', true],
    [[user,{...assistant,completed:null}], 'u1', true], [[user,{...assistant,completed:0}], 'u1', true],
  ])('does not infer from incomplete, missing, ambiguous or conflicting evidence', (history,receipt,complete)=>{
    expect(classifyNoticePlaceExecution(snapshot(history as unknown[],'idle',complete as boolean),receipt as string)).toMatchObject({execution_state:'unknown'});
  });
});

describe('dedicated-session correlation (operation-created session cardinality)', () => {
  const loneUser={id:'u1',role:'user',text:'request'};
  const loneAssistant={id:'a1',role:'assistant',created:1,completed:2,partial:false,phase:'stop',text:'done'};
  const snap=(messages:unknown[],status='idle',complete=true)=>({sessionRef:'s1',nativeSessionId:'n1',revision:'rev',status,messages,complete});
  it('links the single terminal assistant to the single receipt without order when the operation created the session',()=>{
    expect(classifyNoticePlaceExecution(snap([loneUser,loneAssistant]),'u1',true)).toMatchObject({execution_state:'succeeded',result:{text:'done'},execution_evidence:{user_message_id:'u1',assistant_message_id:'a1',revision:'rev',source:'rust-session-messages'}});
  });
  it('never correlates without the durable created flag',()=>{
    expect(classifyNoticePlaceExecution(snap([loneUser,loneAssistant]),'u1')).toMatchObject({execution_state:'unknown'});
    expect(classifyNoticePlaceExecution(snap([loneUser,loneAssistant]),'u1',false)).toMatchObject({execution_state:'unknown'});
  });
  it('reports the bounded terminal failure through cardinality and hides private details',()=>{
    const failed=classifyNoticePlaceExecution(snap([loneUser,{...loneAssistant,phase:undefined,terminal_failure:{cause:'provider',httpStatus:503,secret:'never'}}]),'u1',true);
    expect(failed).toMatchObject({execution_state:'failed',error:{cause:'provider',httpStatus:503}});
    expect(JSON.stringify(failed)).not.toContain('never');
  });
  it('never grants running through cardinality',()=>{
    const ongoing={...loneAssistant,completed:null,phase:'tool-calls'};
    expect(classifyNoticePlaceExecution(snap([loneUser,ongoing],'running'),'u1',true)).toMatchObject({execution_state:'unknown'});
  });
  it.each([
    [[loneUser,loneAssistant,{id:'a2',role:'assistant',parent_id:'u1',created:3,completed:4,phase:'stop',text:'other'}]],
    [[loneUser,{id:'u2',role:'user',text:'later'},loneAssistant]],
    [[loneUser,loneAssistant,{id:'x',role:'idle'}]],
    [[loneUser,loneAssistant,{role:'user'}]],
    [[loneUser,loneAssistant,{id:'',role:'user'}]],
  ])('stays unknown on extra, conflicting, malformed or unlinked evidence (%#)',(history)=>{
    expect(classifyNoticePlaceExecution(snap(history as unknown[]),'u1',true)).toMatchObject({execution_state:'unknown'});
  });
  it('stays unknown on an incomplete page even with the created flag',()=>{
    expect(classifyNoticePlaceExecution(snap([loneUser,loneAssistant],'idle',false),'u1',true)).toMatchObject({execution_state:'unknown'});
  });
});

describe('operation-created single-prompt turn split into tool-call records (opencode 2.5.1, no assistant parentID)', () => {
  const user={id:'u1',role:'user',text:'request'};
  const step=(index:number)=>({id:`t${index}`,role:'assistant',created:index+1,completed:index+2,partial:false,phase:'tool-calls',text:''});
  const loop=Array.from({length:6},(_,index)=>step(index));
  const terminal={id:'a7',role:'assistant',created:7,completed:8,partial:false,phase:'stop',text:'final answer'};
  const snap=(messages:unknown[],status='idle',complete=true)=>({sessionRef:'s1',nativeSessionId:'n1',revision:'rev',status,messages,complete});
  it('classifies the last assistant record as the terminal answer of the only prompt',()=>{
    expect(classifyNoticePlaceExecution(snap([user,...loop,terminal]),'u1',true)).toMatchObject({execution_state:'succeeded',result:{text:'final answer'},execution_evidence:{user_message_id:'u1',assistant_message_id:'a7',revision:'rev',source:'rust-session-messages'}});
  });
  it('keeps a single-record turn succeeded through the same cardinality',()=>{
    expect(classifyNoticePlaceExecution(snap([user,{...terminal,id:'a1',text:'done'}]),'u1',true)).toMatchObject({execution_state:'succeeded',result:{text:'done'},execution_evidence:{user_message_id:'u1',assistant_message_id:'a1',source:'rust-session-messages'}});
  });
  it('reports a terminal failure that ends the only prompt turn',()=>{
    const failed=classifyNoticePlaceExecution(snap([user,...loop,{...terminal,phase:undefined,terminal_failure:{cause:'provider',httpStatus:503}}]),'u1',true);
    expect(failed).toMatchObject({execution_state:'failed',error:{cause:'provider',httpStatus:503}});
  });
  it.each([
    ['a second user input',[user,{id:'u2',role:'user',text:'later'},...loop,terminal]],
    ['a receipt missing from rows',[{id:'u9',role:'user',text:'other'},...loop,terminal]],
    ['the durable created flag absent',[user,...loop,terminal]],
    ['the last record still being a tool-call step',[user,...loop]],
    ['a second outcome-carrying assistant',[user,...loop,terminal,{id:'a8',role:'assistant',created:9,completed:10,partial:false,phase:'stop',text:'other'}]],
    ['a terminal assistant that is not the last one',[user,{...terminal,id:'a1',created:1,completed:2,text:'early'},...loop]],
    ['a non-message idle record carrying an outcome in rows',[user,...loop,terminal,{id:'x',role:'idle',outcome:'succeeded'}]],
  ])('stays unknown on %s',(label,history)=>{
    expect(classifyNoticePlaceExecution(snap(history as unknown[]),'u1',label!=='the durable created flag absent')).toMatchObject({execution_state:'unknown'});
  });
  it('does not infer the outcome from an idle session when the terminal record is absent from rows',()=>{
    expect(classifyNoticePlaceExecution(snap([user,...loop],'idle'),'u1',true)).toMatchObject({execution_state:'unknown'});
  });
});

const row = {
  session_ref: 'opaque-rust-ref', address: { native_session_id: 'native-session' },
  native: { id: 'native-session', harness: 'opencode', cwd: '/srv/noticeplace', status: 'idle', lastActivity: '2026-11-08T10:00:00Z', model: 'minimax-coding-plan/MiniMax-M3.1-Flash' },
  human_stop: { held: false },
};
const messages = { page: { messages: [
  { id: 'u1', role: 'user', turnId: 'turn-exact', text: 'incident' },
  { id: 'a1', role: 'assistant', turnId: 'turn-exact', text: 'done' },
] } };

const { noticePlaceMcpPortMock } = vi.hoisted(() => ({ noticePlaceMcpPortMock: vi.fn() }));
vi.mock('../src/automation/v1-noticeplace-mcp.js', () => ({ NoticePlaceMcpPort: noticePlaceMcpPortMock }));
vi.mock('../src/adapters/opencode.js', () => ({ OpenCodeAdapter: class { async init(): Promise<void> {} } }));

describe('createNoticePlaceRuntime protected endpoint wiring', () => {
  it('passes the validated protected profile endpoint to the MCP port', async () => {
    const temp = await mkdtemp(join(tmpdir(), 'herder-noticeplace-endpoint-'));
    const envFile = join(temp, 'fixture.env');
    const profileFile = join(temp, 'gptadmin-profile.json');
    await writeFile(envFile, 'NOTICEPLACE_TEST_BEARER=fixture-bearer\n', { mode: 0o600 });
    await writeFile(profileFile, JSON.stringify({ endpoint: 'https://herder-direct.example/mcp', authorization: 'Bearer fixture-token' }), { mode: 0o600 });
    process.env.NOTICEPLACE_TEST_BEARER = 'fixture-bearer';
    try {
      const config = {
        incidentProgressPlanId: 'repair', noticeplaceBearerEnv: 'NOTICEPLACE_TEST_BEARER', noticeplaceEnvFile: envFile,
        gptadmin: { target: 'test', profileFile }, policyPath: join(temp, 'policy.json'), stateDirectory: temp, cwd: temp,
        instance: { instanceRef: 'opencode-noticeplace-local', harness: 'opencode', model: 'minimax-coding-plan/MiniMax-M3.1-Flash', deliveryMode: 'queue', baseUrl: 'http://127.0.0.1:4095' },
      } as never;
      // The protected policy file is absent on purpose: construction wires the port
      // before the policy gate stops the launch, so the wiring is observable here.
      await expect(createNoticePlaceRuntime(config)).rejects.toThrow('noticeplace_launch_policy_unavailable');
      expect(noticePlaceMcpPortMock.mock.calls.at(-1)?.at(-1)).toBe('https://herder-direct.example/mcp');
    } finally {
      delete process.env.NOTICEPLACE_TEST_BEARER;
      await rm(temp, { recursive: true, force: true });
    }
  });
});

describe('NoticePlace runtime Rust snapshot contract', () => {
  it('derives terminal turn from native messages and a stable revision from row plus messages', () => {
    const snapshot = noticePlaceSnapshot(row, messages);
    expect(snapshot).toMatchObject({ sessionRef: 'opaque-rust-ref', nativeSessionId: 'native-session', humanStopHeld: false, turnId: 'turn-exact', model: row.native.model });
    const canonical = (value: any): any => Array.isArray(value) ? value.map(canonical) : value && typeof value === 'object' ? Object.fromEntries(Object.entries(value).sort(([a], [b]) => a.localeCompare(b)).map(([key, item]) => [key, canonical(item)])) : value;
    expect(snapshot.revision).toBe(createHash('sha256').update(JSON.stringify(canonical({ row, messages: messages.page.messages }))).digest('hex'));
    expect(noticePlaceSnapshot({ ...row, native: Object.fromEntries(Object.entries(row.native).reverse()) }, messages).revision).toBe(snapshot.revision);
  });

  it('fails closed when the authoritative HumanStop row is absent or malformed', () => {
    expect(() => noticePlaceSnapshot({ ...row, human_stop: undefined }, messages)).toThrow('rust_authoritative_snapshot_contract_unavailable');
    expect(() => noticePlaceSnapshot({ ...row, human_stop: { held: 'false' } }, messages)).toThrow('rust_authoritative_snapshot_contract_unavailable');
  });

  it('keeps identity, cwd, status and stop contract strict but tolerates a null or absent session model', () => {
    expect(noticePlaceSnapshot({ ...row, native: { ...row.native, model: null } }, messages)).toMatchObject({ model: null });
    const { model: _absent, ...nativeWithoutModel } = row.native;
    expect(noticePlaceSnapshot({ ...row, native: nativeWithoutModel }, messages)).toMatchObject({ model: undefined });
    expect(() => noticePlaceSnapshot({ ...row, native: { ...row.native, cwd: undefined } }, messages)).toThrow('rust_authoritative_snapshot_contract_unavailable');
    expect(() => noticePlaceSnapshot({ ...row, native: { ...row.native, status: 7 } }, messages)).toThrow('rust_authoritative_snapshot_contract_unavailable');
    expect(() => noticePlaceSnapshot({ ...row, address: { ...row.address, native_session_id: undefined } }, messages)).toThrow('rust_authoritative_snapshot_contract_unavailable');
  });

  it('uses the exact read-only Rust history and rejects incomplete pages',async()=>{
    const calls:Array<{tool:string;args:Record<string,unknown>}>=[];
    const port={async call(tool:string,args:Record<string,unknown>){calls.push({tool,args});
      if(tool==='session_list')return {sessions:[row]};
      return {session_ref:'opaque-rust-ref',page:{messages:[{id:'u1',role:'user'},{id:'a1',role:'assistant',parent_id:'u1',created:1,completed:2,partial:false,phase:'stop',text:'done'}],complete:true,next_cursor:null}};
    }};
    const rust=createNoticePlaceRustAutopilotPort(port,'opencode-noticeplace-local','queue');
    const snapshot=await rust.snapshot('opaque-rust-ref',true);
    expect(classifyNoticePlaceExecution(snapshot,'u1')).toMatchObject({execution_state:'succeeded'});
    expect(calls).toContainEqual({tool:'session_messages',args:{session_ref:'opaque-rust-ref',cursor:'message-read-only-v1'}});
    expect(classifyNoticePlaceExecution({...snapshot,complete:false},'u1')).toMatchObject({execution_state:'unknown'});
  });

  it('keeps a running session with no assistant turn armable without inventing a turn ID', () => {
    const snapshot=noticePlaceSnapshot({...row,native:{...row.native,status:'running'}},{page:{messages:[{role:'user',id:'user-message'}]}});
    expect(snapshot.status).toBe('running');
    expect(snapshot.turnId).toBe('');
    expect(snapshot.revision).toMatch(/^[a-f0-9]{64}$/u);
  });
});

describe('noticePlaceSessionPage pure decision', () => {
  const fifteenth = Array.from({ length: 15 }, (_, index) => `page-${index + 1}`);
  const accepts: Array<[string, unknown, string[], { rows: unknown[]; cursor: string | undefined }]> = [
    ['a last page with a null cursor', { sessions: [{ session_ref: 'a' }], next_cursor: null }, [], { rows: [{ session_ref: 'a' }], cursor: undefined }],
    ['a last page without a cursor field', { sessions: [] }, [], { rows: [], cursor: undefined }],
    ['a page naming the next cursor', { sessions: [], next_cursor: 'page-1' }, [], { rows: [], cursor: 'page-1' }],
    ['the last allowed page ending', { sessions: [], next_cursor: null }, fifteenth, { rows: [], cursor: undefined }],
  ];
  it.each(accepts)('accepts %s', (_name, payload, followed, expected) => {
    expect(noticePlaceSessionPage(payload, followed)).toEqual(expected);
  });
  const refuses: Array<[string, unknown, string[]]> = [
    ['page without rows', { next_cursor: null }, []],
    ['error envelope', { isError: true, content: [] }, []],
    ['numeric cursor', { sessions: [], next_cursor: 50 }, []],
    ['blank cursor', { sessions: [], next_cursor: '\t' }, []],
    ['cursor naming its own page again', { sessions: [], next_cursor: 'page-1' }, ['page-1']],
    ['cursor naming an earlier page again', { sessions: [], next_cursor: 'page-2' }, ['page-1', 'page-2', 'page-3']],
    ['cursor past the page limit', { sessions: [], next_cursor: 'page-16' }, fifteenth],
  ];
  it.each(refuses)('refuses a %s', (_name, payload, followed) => {
    expect(() => noticePlaceSessionPage(payload, followed)).toThrow('rust_session_registry_unknown');
  });
});

describe('NoticePlace runtime bounded session registry pages', () => {
  const older = { ...row, session_ref: 'session:older', address: { native_session_id: 'ses_older' }, native: { ...row.native, id: 'ses_older' } };
  const admitted = { ...row, session_ref: 'session:50ea2cfa92ffb88f1560d20a1683f539', address: { native_session_id: 'ses_d7e975706ffetqpb6G4f6umJiO' }, native: { ...row.native, id: 'ses_d7e975706ffetqpb6G4f6umJiO' } };
  const history = { session_ref: admitted.session_ref, page: { messages: [
    { id: 'msg_receipt', role: 'user', turnId: 'turn-exact', text: 'incident' },
    { id: 'msg_answer', role: 'assistant', parent_id: 'msg_receipt', turnId: 'turn-exact', created: 1, completed: 2, partial: false, phase: 'stop', text: 'done' },
  ], complete: true, next_cursor: null } };
  /** Pages keyed by their cursor ('' = first page). Only the two read tools exist; any other call fails the test. */
  const registry = (pages: Record<string, { sessions?: unknown[]; next_cursor?: unknown }>) => {
    const calls: Array<{ tool: string; args: Record<string, unknown>; key?: string }> = [];
    return { calls, port: { async call(tool: string, args: Record<string, unknown>, key?: string) {
      calls.push({ tool, args, ...(key ? { key } : {}) });
      if (tool === 'session_list') return pages[String(args.cursor ?? '')];
      if (tool === 'session_messages') return history;
      throw new Error(`unexpected tool ${tool}`);
    } } };
  };
  /** One row per page; every page but the last names the next, the last names `tail`. */
  const chain = (pages: number, tail: string | null) => Object.fromEntries(Array.from({ length: pages }, (_, index) => [
    index ? `page-${index}` : '', { sessions: [older], next_cursor: index === pages - 1 ? tail : `page-${index + 1}` },
  ]));
  const listing = (pages: number) => Array.from({ length: pages }, (_, index) => ({ tool: 'session_list', args: { instance_ref: 'opencode-noticeplace-local', ...(index ? { cursor: `page-${index}` } : {}) } }));
  /** Listings apart from every other call: the snapshot starts its read-only history read in parallel with its listing. */
  const split = (calls: Array<{ tool: string; args: Record<string, unknown>; key?: string }>) => [calls.filter(call => call.tool === 'session_list'), calls.filter(call => call.tool !== 'session_list')];
  const readOnlyHistory = [{ tool: 'session_messages', args: { session_ref: admitted.session_ref, cursor: 'message-read-only-v1' } }];

  it('reads page two, so the admitted session keeps its exact scoped identity and terminal read-only proof', async () => {
    const { calls, port } = registry({ '': { sessions: [older], next_cursor: 'page-1' }, 'page-1': { sessions: [admitted], next_cursor: null } });
    const rust = createNoticePlaceRustAutopilotPort(port, 'opencode-noticeplace-local', 'queue');
    const identity = createNoticePlaceSessionIdentity(rust.listSessions, row.native.cwd);
    expect((await rust.listSessions()).map(session => session.session_ref)).toEqual([older.session_ref, admitted.session_ref]);
    expect(await identity.toNativeId(admitted.session_ref)).toBe('ses_d7e975706ffetqpb6G4f6umJiO');
    expect(await identity.toCoreRef('ses_d7e975706ffetqpb6G4f6umJiO')).toBe(admitted.session_ref);
    expect(await identity.toNativeId('session:not-admitted')).toBeNull();
    const snapshot = await rust.snapshot(admitted.session_ref, true);
    expect(snapshot).toMatchObject({ sessionRef: admitted.session_ref, nativeSessionId: 'ses_d7e975706ffetqpb6G4f6umJiO', cwd: row.native.cwd, complete: true });
    expect(classifyNoticePlaceExecution(snapshot, 'msg_receipt')).toMatchObject({ execution_state: 'succeeded', result: { text: 'done' }, execution_evidence: { user_message_id: 'msg_receipt', assistant_message_id: 'msg_answer' } });
    // Read-only: five complete listings plus one read-only history, nothing else and no operation key.
    expect(split(calls)).toEqual([[...Array(5).fill(listing(2)).flat()], readOnlyHistory]);
  });

  it.each([
    ['malformed later page', { '': { sessions: [older], next_cursor: 'page-1' }, 'page-1': { next_cursor: null } }],
    ['cursor that is not a string', { '': { sessions: [older], next_cursor: 12 } }],
    ['blank cursor', { '': { sessions: [older], next_cursor: ' ' } }],
    ['self cursor cycle', chain(2, 'page-1')],
    ['cursor cycle', chain(3, 'page-1')],
    ['cursor beyond the page limit', chain(16, 'page-16')],
  ])('fails closed on a %s instead of proving absence or identity', async (_name, pages) => {
    const { calls, port } = registry(pages);
    const rust = createNoticePlaceRustAutopilotPort(port, 'opencode-noticeplace-local', 'queue');
    await expect(rust.listSessions()).rejects.toThrow('rust_session_registry_unknown');
    // The GET route turns this refusal into UNKNOWN without a session block.
    await expect(createNoticePlaceSessionIdentity(rust.listSessions, row.native.cwd).toNativeId(admitted.session_ref)).rejects.toThrow('rust_session_registry_unknown');
    await expect(rust.snapshot(admitted.session_ref, true)).rejects.toThrow('rust_session_registry_unknown');
    // Each of the three listings stops at the bad page or the limit; the only other call is the read-only history.
    expect(split(calls)).toEqual([[...Array(3).fill(listing(Math.min(16, Object.keys(pages).length))).flat()], readOnlyHistory]);
  });

  it('accepts a listing that ends on the last allowed page', async () => {
    const { calls, port } = registry(chain(16, null));
    expect(await createNoticePlaceRustAutopilotPort(port, 'opencode-noticeplace-local', 'queue').listSessions()).toHaveLength(16);
    expect(calls).toEqual(listing(16));
  });

  it('keeps a reference repeated across pages unknown instead of picking one', async () => {
    const { port } = registry({ '': { sessions: [older, admitted], next_cursor: 'page-1' }, 'page-1': { sessions: [admitted], next_cursor: null } });
    const rust = createNoticePlaceRustAutopilotPort(port, 'opencode-noticeplace-local', 'queue');
    expect(await createNoticePlaceSessionIdentity(rust.listSessions, row.native.cwd).toNativeId(admitted.session_ref)).toBeNull();
    await expect(rust.snapshot(admitted.session_ref, true)).rejects.toThrow('exact_rust_session_unavailable');
  });
});

describe('NoticePlace fleet disarm preflight', () => {
  it('does not let a local running state mask a remote 44 STOP', () => {
    const local={disarmed:false,records:[{scope:'*',forbidden:false}]};
    const nodes=[{hostId:'server-100',status:'confirmed'},{hostId:'server-44',status:noticePlaceOwnerNodeStatus({disarmed:true,records:[{scope:'*',forbidden:true}]} )},{hostId:'server-88',status:'confirmed'}];
    expect(nodes[1]?.status).toBe('stopped');
    expect(composeNoticePlaceOwnerRead(local,nodes)).toMatchObject({ok:false});
  });
});

describe('NoticePlace runtime composition ports', () => {
  it.each(['unknown-plan',null,''] as const)('rejects invalid incident progress policy %s before reading credentials or connecting native adapters',async(incidentProgressPlanId)=>{
    await expect(createNoticePlaceRuntime({incidentProgressPlanId,instance:{instanceRef:'opencode-noticeplace-local',harness:'opencode',model:row.native.model,deliveryMode:'queue'}} as never)).rejects.toThrow('incidentProgressPlanId');
  });

  it('constructs the session reader with the shared Rust port, exact instance and cwd', async () => {
    const port={call:vi.fn(async()=>({}))};
    const factory=vi.fn((input:{port:typeof port;instanceRef:string;cwd:string})=>({read:async(sessionRef:string,kind:'progress'|'details')=>({sessionRef,kind,instanceRef:input.instanceRef,cwd:input.cwd,samePort:input.port===port,from:'legacy-reader'})}));
    const sessionRead=createNoticePlaceSessionReadAdapter(factory,port,'opencode-noticeplace-local','/srv/noticeplace');
    expect(factory).toHaveBeenCalledWith({port,instanceRef:'opencode-noticeplace-local',cwd:'/srv/noticeplace'});
    expect(await sessionRead.read('opaque-core-ref','details')).toEqual({sessionRef:'opaque-core-ref',kind:'details',instanceRef:'opencode-noticeplace-local',cwd:'/srv/noticeplace',samePort:true,from:'legacy-reader'});
    expect(port.call).not.toHaveBeenCalled();
  });

  it('waits for actual OpenCode connection, propagates disconnect, and unsubscribes', async () => {
    let listener:((event:any)=>void)|undefined;
    const unsubscribe=vi.fn();
    const registrar=createNoticePlaceCompletionRegistrar({subscribeEvents:callback=>{listener=callback;return unsubscribe;}},async()=>[{session_ref:'opaque-rust-ref',address:{native_session_id:'native-session'}}],500);
    const callback=vi.fn(async()=>undefined);
    let settled=false;
    const registering=registrar('opaque-rust-ref',callback).then(value=>{settled=true;return value;});
    await Promise.resolve();
    expect(settled).toBe(false);
    listener!({kind:'process.connected'});
    const registration=await registering;
    expect(registration.isActive()).toBe(true);
    listener!({kind:'turn.completed',sessionId:'native-session',data:{turnId:'turn-from-native'}});
    await vi.waitFor(()=>expect(callback).toHaveBeenCalledWith({sessionRef:'opaque-rust-ref',nativeSessionId:'native-session',turnId:'turn-from-native'}));
    listener!({kind:'process.disconnected'});
    expect(registration.isActive()).toBe(false);
    expect(unsubscribe).toHaveBeenCalledTimes(1);
  });

  it('unsubscribes when the stream disconnects synchronously during registration', async () => {
    const unsubscribe=vi.fn();
    const registrar=createNoticePlaceCompletionRegistrar({subscribeEvents:listener=>{listener({kind:'process.disconnected'});return unsubscribe;}},async()=>[],500);
    await expect(registrar('opaque-rust-ref',async()=>undefined)).rejects.toThrow('opencode_event_stream_disconnected');
    expect(unsubscribe).toHaveBeenCalledTimes(1);
  });

  it('does not invent an automatic delivery mode when configuration is absent',()=>{
    const port={call:vi.fn(async()=>({}))};
    expect(()=>createNoticePlaceRustAutopilotPort(port,'opencode-noticeplace-local',undefined as never)).toThrow('noticeplace_delivery_mode_required');
    expect(port.call).not.toHaveBeenCalled();
  });

  it.each(['queue','start'] as const)('keeps configured %s mode after the exact snapshot recheck and does not send on stale revision', async (deliveryMode) => {
    const calls:Array<{tool:string;args:Record<string,unknown>;key?:string}>=[];
    let currentMessages=messages;
    const port={async call(tool:string,args:Record<string,unknown>,key?:string){
      calls.push({tool,args,...(key?{key}:{})});
      if(tool==='session_list')return {sessions:[row]};
      if(tool==='session_messages')return {page:currentMessages.page};
      if(tool==='deliver_message')return {task_ref:'delivery-task'};
      throw new Error('unexpected_tool');
    }};
    const rust=createNoticePlaceRustAutopilotPort(port,'opencode-noticeplace-local',deliveryMode);
    const snapshot=await rust.snapshot('opaque-rust-ref');
    const input={sessionRef:'opaque-rust-ref',nativeSessionId:'native-session',message:'continue',requestKey:'stable-key',model:row.native.model,expectedRevision:snapshot.revision,turnId:snapshot.turnId};
    currentMessages={page:{messages:[...messages.page.messages,{role:'assistant',turnId:'later-turn',text:'changed'}]}};
    await expect(rust.deliver(input)).rejects.toThrow('noticeplace_snapshot_changed');
    expect(calls.filter(call=>call.tool==='deliver_message')).toHaveLength(0);
    currentMessages=messages;
    await rust.deliver(input);
    expect(calls.filter(call=>call.tool==='deliver_message')).toHaveLength(1);
    const delivery=calls.find(call=>call.tool==='deliver_message')!;
    expect(delivery.args).toEqual({session_ref:'opaque-rust-ref',message:'continue',mode:deliveryMode,request_key:'stable-key'});
    expect(delivery.key).toBe('stable-key');
  });
});


describe('NoticePlace existing secret references', () => {
  it('resolves a marker through the existing store without changing credentials', async () => {
    const root=await mkdtemp(join(tmpdir(),'noticeplace-secret-'));
    const path=join(root,'secrets.json');
    const bytes=JSON.stringify({version:1,secrets:{NOTICEPLACE_HEALTH_LAUNCH_TOKEN:'test-existing-credential'}});
    try {
      await writeFile(path,bytes,{mode:0o600});
      const env={NOTICEPLACE_HEALTH_LAUNCH_TOKEN:'sha256:0123456789abcdef'};
      await loadNoticePlaceSecretReferences(path,Object.keys(env),env);
      expect(env.NOTICEPLACE_HEALTH_LAUNCH_TOKEN).toBe('test-existing-credential');
      expect(await readFile(path,'utf8')).toBe(bytes);
    } finally {await rm(root,{recursive:true,force:true});}
  });
  it('keeps an explicitly injected real value and rejects unresolved markers', async () => {
    const env={NOTICEPLACE_HEALTH_LAUNCH_TOKEN:'explicit-test-value'};
    await loadNoticePlaceSecretReferences('/does-not-exist',Object.keys(env),env);
    expect(env.NOTICEPLACE_HEALTH_LAUNCH_TOKEN).toBe('explicit-test-value');
    await expect(loadNoticePlaceSecretReferences('/does-not-exist',['TOKEN'],{TOKEN:'sha256:0123456789abcdef'})).rejects.toThrow();
  });
});


describe('NoticePlace native OpenCode completion without synthetic turn IDs', () => {
 it('uses a terminal native assistant ID only for confirmed idle snapshots', () => {
  const nativeMessages={page:{messages:[{id:'msg-native-final',role:'assistant',phase:'stop',text:'done'}]}};
  expect(noticePlaceSnapshot(row,nativeMessages).turnId).toBe('msg-native-final');
  expect(noticePlaceSnapshot({...row,native:{...row.native,status:'running'}},nativeMessages).turnId).toBe('');
  expect(noticePlaceSnapshot(row,{page:{messages:[{id:'tool-step',role:'assistant',phase:'tool-calls'}]}}).turnId).toBe('');
 });
 it('observes native idle events once and ignores another session', async () => {
  let listener:any;
  const callback=vi.fn(async()=>undefined);
  const snap=vi.fn(async()=>({nativeSessionId:'native-session',status:'idle',turnId:'msg-final'}));
  const register=createNoticePlaceCompletionRegistrar({subscribeEvents:cb=>{listener=cb;queueMicrotask(()=>cb({kind:'process.connected'}));return ()=>{};}},async()=>[{session_ref:'core-ref',address:{native_session_id:'native-session'}}],500,snap);
  const sub=await register('core-ref',callback);
  listener({kind:'session.updated',sessionId:'foreign',data:{nativeType:'session.idle'}});
  listener({kind:'session.updated',sessionId:'native-session',data:{nativeType:'session.idle'}});
  await vi.waitFor(()=>expect(callback).toHaveBeenCalledTimes(1));
  listener({kind:'session.updated',sessionId:'native-session',data:{nativeType:'session.idle'}});
  await new Promise(resolve=>setTimeout(resolve,20));
  expect(callback).toHaveBeenCalledTimes(1);
  expect(callback).toHaveBeenCalledWith({sessionRef:'core-ref',nativeSessionId:'native-session',turnId:'msg-final'});
  sub.close();
 });
});


describe('NoticePlace consumer native identity',()=>{
 it('maps both public native IDs and historical core refs within the configured workspace',async()=>{
  const list=vi.fn(async()=>[row]);const identity=createNoticePlaceSessionIdentity(list,'/srv/noticeplace');
  expect(await identity.toCoreRef('native-session')).toBe('opaque-rust-ref');
  expect(await identity.toCoreRef('opaque-rust-ref')).toBe('opaque-rust-ref');
  expect(await identity.toNativeId('opaque-rust-ref')).toBe('native-session');
  expect(await identity.toCoreRef('unrelated')).toBeNull();
  expect(await createNoticePlaceSessionIdentity(list,'/other').toCoreRef('native-session')).toBeNull();
  expect(await createNoticePlaceSessionIdentity(async()=>[row,row],'/srv/noticeplace').toCoreRef('native-session')).toBeNull();
 });
});
