import { expect, it, vi } from 'vitest';
import { NoticePlaceMcpPort } from '../src/automation/v1-noticeplace-mcp.js';

it('reads the standard completed task payload without another native mutation', async () => {
  const payload={structuredContent:{session_ref:'session:created',created:true}};
  const request=vi.fn(async(input:{method:string;params:Record<string,unknown>})=>
    input.method==='tasks/get'?{taskId:'task:original',status:'completed'}:payload);
  const callTool=vi.fn();
  const client={connect:async()=>{},close:async()=>{},request,callTool};
  const port=new NoticePlaceMcpPort(async()=> 'fixture-only',()=>client,()=>({}));
  expect(await port.readTask('task:original')).toEqual({taskId:'task:original',status:'completed',result:payload});
  expect(request.mock.calls.map(([input])=>input)).toEqual([
    {method:'tasks/get',params:{taskId:'task:original'}},
    {method:'tasks/result',params:{taskId:'task:original'}},
  ]);
  expect(callTool).not.toHaveBeenCalled();
});
