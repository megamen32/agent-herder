import { describe, expect, it, vi } from 'vitest';
import { NOTICEPLACE_HERDER_MCP_URL, NoticePlaceMcpPort, type NoticePlaceMcpClient } from '../src/automation/v1-noticeplace-mcp.js';

describe('NoticePlace scoped Rust MCP port', () => {
  it('preserves compat_task task identity/status/result from one structuredContent layer', async () => {
    const client: NoticePlaceMcpClient = {
      connect: vi.fn(async () => undefined),
      callTool: vi.fn(async () => ({
        content: [{ type: 'text', text: 'opaque compatibility text' }],
        structuredContent: { taskId: 'create-operation:fixture', resultType: 'complete', status: 'completed', result: { structuredContent: { create: { effect: 'confirmed', session_ref: 'opaque-session' }, prompt: { effect: 'confirmed' } } } },
      })),
      close: vi.fn(async () => undefined),
    };
    const token = vi.fn(async () => 'protected-test-token');
    let endpoint: URL | undefined;
    let auth: (() => Promise<string>) | undefined;
    const port = new NoticePlaceMcpPort(token, () => client, (url, provider) => {
      endpoint = url;
      auth = provider;
      return {};
    });

    const response = await port.call('compat_task', { action: 'get', task_ref: 'create-operation:fixture' }) as Record<string, unknown>;

    expect(endpoint?.href).toBe(NOTICEPLACE_HERDER_MCP_URL);
    expect(await auth?.()).toBe('protected-test-token');
    expect(response).toMatchObject({ taskId: 'create-operation:fixture', resultType: 'complete', status: 'completed' });
    expect((response.result as Record<string, unknown>).structuredContent).toMatchObject({ create: { session_ref: 'opaque-session' } });
    expect(client.callTool).toHaveBeenCalledWith({ name: 'compat_task', arguments: { action: 'get', task_ref: 'create-operation:fixture' } },{timeout:5_000});
  });

  it('uses one authenticated client connection for concurrent calls', async () => {
    const client: NoticePlaceMcpClient = { connect: vi.fn(async () => undefined), callTool: vi.fn(async () => ({ structuredContent: { ok: true } })), close: vi.fn(async () => undefined) };
    const port = new NoticePlaceMcpPort(async () => 'private', () => client, () => ({}));
    await Promise.all([port.call('session_list', {}), port.call('session_list', {})]);
    expect(client.connect).toHaveBeenCalledTimes(1);
    expect(client.callTool).toHaveBeenCalledTimes(2);
  });
});


it('preserves a definitive Rust no-effect refusal instead of losing it as a transport error',async()=>{
 const refusal={isError:true,structuredContent:{code:'human_stop_active',effect:'none'}};
 const client:NoticePlaceMcpClient={connect:async()=>{},callTool:async()=>refusal,close:async()=>{}};
 const port=new NoticePlaceMcpPort(async()=> 'fixture-only',()=>client,()=>({}));
 expect(await port.call('deliver_message',{session_ref:'session:fixture',message:'fixture',mode:'queue',request_key:'fixture'})).toEqual(refusal);
});


describe('current owner MCP transport',()=>{
  it('pins the authenticated native loopback endpoint and public Host without following redirects',async()=>{
    const client:NoticePlaceMcpClient={connect:async()=>{},callTool:async()=>({structuredContent:{ok:true}}),close:async()=>{}};
    const transport=vi.fn(()=>({}));
    const token=async()=> 'fixture-native-only';
    const port=new NoticePlaceMcpPort(token,()=>client,transport,{endpoint:'http://127.0.0.1:18787/mcp',publicOrigin:'https://agent.bezrabotnyi.com'});
    await port.call('session_list',{});
    expect(transport).toHaveBeenCalledWith(new URL('http://127.0.0.1:18787/mcp'),token,{redirect:'error',headers:{Host:'agent.bezrabotnyi.com'}});
  });
  it('refuses remote cleartext credential endpoints before connecting',async()=>{
    const connect=vi.fn();
    expect(()=>new NoticePlaceMcpPort(async()=> 'secret',()=>({connect,callTool:vi.fn(),close:vi.fn()}),()=>({}),{endpoint:'http://remote.invalid/mcp',publicOrigin:'https://agent.bezrabotnyi.com'})).toThrow('noticeplace_mcp_endpoint_invalid');
    expect(connect).not.toHaveBeenCalled();
  });
  it('reads explicitly returned native task identities through tasks/get without another mutation',async()=>{
    const result={isError:false,structuredContent:{create:{effect:'confirmed',session_ref:'session:fresh'},prompt:{effect:'confirmed',native_receipt_id:'initial'}}};
    const request=vi.fn(async()=>({resultType:'complete',taskId:'create-operation:fixture',status:'completed',result}));
    const client={connect:async()=>{},callTool:vi.fn(),request,close:async()=>{}};
    const port=new NoticePlaceMcpPort(async()=> 'fixture',()=>client,()=>({}));
    expect(await port.readTask('create-operation:fixture')).toEqual({resultType:'complete',taskId:'create-operation:fixture',status:'completed',result});
    expect(request).toHaveBeenCalledWith({method:'tasks/get',params:{taskId:'create-operation:fixture'}},{timeout:5_000});
    expect(client.callTool).not.toHaveBeenCalled();
  });
  it('rejects a task result for any other operation',async()=>{
    const client={connect:async()=>{},callTool:vi.fn(),request:async()=>({resultType:'complete',taskId:'other',status:'completed',result:{}}),close:async()=>{}};
    const port=new NoticePlaceMcpPort(async()=> 'fixture',()=>client,()=>({}));
    await expect(port.readTask('expected')).rejects.toThrow('noticeplace_mcp_task_identity_mismatch');
  });
});


it('reads the canonical owner STOP endpoint with the same native bearer and Host',async()=>{
  const {createServer}=await import('node:http');
  const seen:Array<{url?:string;auth?:string;host?:string}>=[];
  const server=createServer((req,res)=>{seen.push({url:req.url,auth:req.headers.authorization,host:req.headers.host});res.setHeader('content-type','application/json');res.end(JSON.stringify({ok:true,state:{disarmed:true}}));});
  await new Promise<void>(resolve=>server.listen(0,'127.0.0.1',resolve));
  try{
    const addr=server.address();if(!addr||typeof addr==='string')throw new Error('test listener missing');
    const port=new NoticePlaceMcpPort(async()=> 'native-fixture',undefined,undefined,{endpoint:`http://127.0.0.1:${addr.port}/mcp`,publicOrigin:'https://agent.bezrabotnyi.com'});
    expect(await port.readOwnerState()).toMatchObject({state:{disarmed:true}});
    expect(seen).toEqual([{url:'/api/settings/automation/disarm',auth:'Bearer native-fixture',host:'agent.bezrabotnyi.com'}]);
  }finally{await new Promise<void>(resolve=>server.close(()=>resolve()));}
});
