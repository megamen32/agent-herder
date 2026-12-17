import { mkdtemp, rm } from 'node:fs/promises';
import { createServer, type IncomingMessage, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { HUMAN_STOP_MESSAGE } from '../src/human-stop-actions.js';
import { NOTICEPLACE_V1_MODEL } from '../src/automation/v1-noticeplace-launch.js';
import { NoticePlaceMcpPort } from '../src/automation/v1-noticeplace-mcp.js';
import { createNoticePlaceIncidentRouter, createNoticePlaceRustRunner, type NoticePlaceRustToolPort } from '../src/automation/v1-noticeplace-rust.js';

const coreRef = 'session:26ea81a0ba21a4fe3483e686400df0c1';
const nativeId = 'ses_d7f1a8a23ffeWpspmY2XvVQ65f';
const nativeReceipt = 'msg_280e5765a001y1336YDKHppi73';
const cwd = '/home/roomhacker/agents-projects/agent-herder';
const operation = 'np-qa-terminal-proof-20261216-e883d1d8-01';
const unknown = {ok: false, delivery: 'admission_unknown', admissionUnknown: true, nonRetryable: true};

/**
 * Answer of the deployed direct Agent Herder MCP (Rust 8290b141) to the facade's session_create for the immutable
 * operation above. `create` and `prompt` are byte-exact from the authority store (task
 * create-operation:6e631c9bd73e67e76bf65c9560cb1238, 2026-12-16T22:07:31Z); `callback` is what the server adds for
 * that task's attribution record. The facade client declares no MCP `tasks` capability, so the server reconciles
 * the durable task itself and answers with the final result: session and native receipt are present, a task handle is not.
 */
const reconciliation = {ack_recovered: false, dispatch_scope_generation: 'e4e35c1fd57a6cb11671a6797a1e6e08', kind: 'native_admission', observed_at: '2026-12-16T22:07:31Z', original_dispatch_phase: 'finished', original_intent_state: 'admitted', original_result_json: null, original_task_status: 'prepared'};
const create = {effect: 'confirmed', session_ref: coreRef};
const prompt = {native_receipt_id: nativeReceipt, outcome: 'confirmed', reconciliation};
const directCreate = {
  content: [{type: 'text', text: JSON.stringify({create, prompt})}],
  structuredContent: {create, prompt, callback: {state: 'unsupported', reason: 'no_parent'}},
  isError: false,
};
/** The same operation's confirmed delivery receipt (task create-prompt-task:6cad057f248c9af2…): what deliver_message answers inline. */
const directDelivery = {content: [{type: 'text', text: JSON.stringify(prompt)}], structuredContent: prompt, isError: false};
const sessionList = {content: [{type: 'text', text: '{"sessions":[{"session_ref":"' + coreRef + '"}]}'}], structuredContent: {sessions: [{session_ref: coreRef, address: {native_session_id: nativeId}, native: {harness: 'opencode', status: 'idle', title: 'NoticePlace incident repair'}}]}, isError: false};

const request = (operationId: string, routed = false) => ({harness: 'opencode' as const, cwd, model: NOTICEPLACE_V1_MODEL, mode: 'queue' as const, inputId: `herder-launch:opencode:${operationId}`,
  message: `Repair from trusted telemetry\n${JSON.stringify({id: 'incident-opaque-42', project: 'infra-service', source_id: 'monitor-a', consumer_id: 'consumer-a', host_id: 'server-100', problem_type: 'service'})}`,
  ...(routed ? {incidentRouting: true} : {})});

let directory: string | undefined;
afterEach(async () => { if (directory) await rm(directory, {recursive: true, force: true}); directory = undefined; });

/** A stateless MCP endpoint answering JSON-RPC over POST; the facade reaches it through the real SDK client and port. */
async function facade(routed: boolean, answer: (name: string) => unknown) {
  const calls: Array<{name: string; args: Record<string, unknown>}> = [];
  let capabilities: unknown;
  const server: Server = createServer((request: IncomingMessage, response) => {
    let body = '';
    request.setEncoding('utf8');
    request.on('data', chunk => { body += chunk; });
    request.on('end', () => {
      if (request.method !== 'POST') { response.writeHead(405).end(); return; }
      const message = JSON.parse(body) as {id?: unknown; method: string; params?: {name?: string; arguments?: Record<string, unknown>; protocolVersion?: string; capabilities?: unknown}};
      if (message.method === 'notifications/initialized') { response.writeHead(202).end(); return; }
      const reply = () => {
        if (message.method === 'initialize') {
          capabilities = message.params?.capabilities;
          return {protocolVersion: message.params?.protocolVersion ?? '2025-06-18', capabilities: {tools: {}}, serverInfo: {name: 'direct-fixture', version: '0'}};
        }
        if (message.method === 'tools/list') return {tools: []};
        const name = message.params?.name ?? '';
        calls.push({name, args: message.params?.arguments ?? {}});
        return answer(name);
      };
      let payload: Record<string, unknown>;
      try { payload = {result: reply()}; }
      catch { payload = {error: {code: -32602, message: 'unknown tool'}}; }
      response.writeHead(200, {'content-type': 'application/json'}).end(JSON.stringify({jsonrpc: '2.0', id: message.id ?? null, ...payload}));
    });
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const mcp = new NoticePlaceMcpPort(async () => 'fixture-only-token', undefined, undefined, `http://127.0.0.1:${(server.address() as AddressInfo).port}/mcp`);
  const port = {call: (tool: string, args: Record<string, unknown>) => mcp.call(tool, args)} as unknown as NoticePlaceRustToolPort;
  if (routed) directory = await mkdtemp(join(process.cwd(), '.tmp/noticeplace-rust-'));
  const instance = {instanceRef: 'opencode-noticeplace-local', harness: 'opencode' as const, model: NOTICEPLACE_V1_MODEL, cwd, deliveryMode: 'queue' as const};
  const runner = createNoticePlaceRustRunner({port, instance, incidentRouter: createNoticePlaceIncidentRouter(join(directory ?? process.cwd(), 'incident-bindings.json'), port, instance)});
  const launch = (operationId = operation) => runner(request(operationId, routed));
  return {calls, capabilities: () => capabilities, launch, close: () => new Promise<void>(resolve => server.close(() => resolve()))};
}

describe('NoticePlace Rust runner against the direct Agent Herder MCP', () => {
  it('maps the inline session_create answer of the real client to the durable session and native receipt', async () => {
    const direct = await facade(false, name => name === 'session_create' ? directCreate : undefined);
    try {
      expect(await direct.launch()).toEqual({ok: true, created: true, harness: 'opencode', name: 'noticeplace-incident', cwd, sessionId: coreRef, inputId: `herder-launch:opencode:${operation}`, nativeInputMessageId: nativeReceipt, delivery: 'accepted', model: NOTICEPLACE_V1_MODEL});
      expect(direct.calls).toEqual([{name: 'session_create', args: {instance_ref: 'opencode-noticeplace-local', prompt: request(operation).message, request_key: `herder-launch:opencode:${operation}`}}]);
      expect(direct.capabilities()).toEqual({});
    } finally { await direct.close(); }
  });

  it.each([
    ['create effect unknown', {structuredContent: {create: {effect: 'unknown'}, prompt: {effect: 'unknown'}, diagnostic: {code: 'outcome_unknown', effect: 'unknown', retry: 'forbidden'}}, isError: true}, undefined],
    ['prompt not confirmed', {structuredContent: {create, prompt: {code: 'outcome_unknown', effect: 'unknown', retry: 'forbidden'}}, isError: true}, coreRef],
    ['create confirmed without a session', {structuredContent: {create: {effect: 'confirmed'}, prompt: {outcome: 'confirmed'}}, isError: false}, undefined],
    ['blank session reference', {structuredContent: {create: {effect: 'confirmed', session_ref: ' '}, prompt: {outcome: 'confirmed'}}, isError: false}, undefined],
    ['refusal before any effect', {structuredContent: {code: 'unauthorized', effect: 'none'}, isError: true}, undefined],
    ['text without structured content', {content: [{type: 'text', text: 'durable mutation was admitted but its native receipt is not yet confirmed'}]}, undefined],
    ['task handle of a task-capable client', {task: {taskId: 'create-operation:6e631c9bd73e67e76bf65c9560cb1238', status: 'working'}}, undefined],
  ])('keeps the direct answer UNKNOWN: %s', async (_name, answer, retained) => {
    const direct = await facade(false, name => name === 'session_create' ? answer : undefined);
    try {
      const result = await direct.launch();
      expect(result).toMatchObject({...unknown, created: Boolean(retained), ...(retained ? {sessionId: retained} : {})});
      expect(result.sessionId).toBe(retained);
      expect(result.nativeInputMessageId).toBeUndefined();
      expect(direct.calls.map(call => call.name)).toEqual(['session_create']);
    } finally { await direct.close(); }
  });

  it.each([
    ['nothing was created', {structuredContent: {create: {effect: 'none'}, prompt: {effect: 'none'}, code: 'create_not_sent'}, isError: true}, {ok: false, created: false, delivery: 'not_attempted', nonRetryable: true, error: 'Rust confirmed that create or initial delivery had no effect.'}],
    ['HumanStop held the created session', {structuredContent: {create, prompt: {code: 'human_stop_active', effect: 'none', retry: 'forbidden'}}, isError: true}, {ok: false, created: true, delivery: 'not_attempted', nonRetryable: true, sessionId: coreRef, error: HUMAN_STOP_MESSAGE}],
  ])('keeps the exact Rust terminal answer of the direct endpoint: %s', async (_name, answer, expected) => {
    const direct = await facade(false, name => name === 'session_create' ? answer : undefined);
    try {
      expect(await direct.launch()).toMatchObject(expected);
      expect(direct.calls.map(call => call.name)).toEqual(['session_create']);
    } finally { await direct.close(); }
  });

  it('still reads a task handle through compat_task', async () => {
    const handle = 'create-operation:6e631c9bd73e67e76bf65c9560cb1238';
    const direct = await facade(false, name => name === 'session_create' ? {structuredContent: {state: 'queued', effect: 'pending', task_ref: handle}}
      : name === 'compat_task' ? {structuredContent: {taskId: handle, resultType: 'complete', status: 'completed', result: {isError: false, structuredContent: {create, prompt}}}} : undefined);
    try {
      expect(await direct.launch()).toMatchObject({ok: true, delivery: 'accepted', sessionId: coreRef, nativeInputMessageId: nativeReceipt});
      expect(direct.calls.map(call => call.name)).toEqual(['session_create', 'compat_task']);
    } finally { await direct.close(); }
  });

  it('maps the inline deliver_message answer for the retained session of the same source group', async () => {
    const direct = await facade(true, name => name === 'session_create' ? directCreate : name === 'session_list' ? sessionList : name === 'deliver_message' ? directDelivery : undefined);
    try {
      expect(await direct.launch()).toMatchObject({ok: true, created: true, sessionId: coreRef, nativeInputMessageId: nativeReceipt});
      expect(await direct.launch('np-qa-follow-up-02')).toEqual({ok: true, created: false, harness: 'opencode', name: 'noticeplace-incident', cwd, sessionId: coreRef, inputId: 'herder-launch:opencode:np-qa-follow-up-02', nativeInputMessageId: nativeReceipt, delivery: 'accepted', model: NOTICEPLACE_V1_MODEL, coalesced: true});
      expect(direct.calls.map(call => call.name)).toEqual(['session_create', 'session_list', 'session_list', 'deliver_message']);
      expect(direct.calls.find(call => call.name === 'deliver_message')?.args).toEqual({session_ref: coreRef, message: request('np-qa-follow-up-02', true).message, mode: 'queue', request_key: 'herder-launch:opencode:np-qa-follow-up-02'});
    } finally { await direct.close(); }
  });
});
