import { Client, StreamableHTTPClientTransport } from '@modelcontextprotocol/client';
import { noticePlaceNativeFetch } from './v1-noticeplace-native-fetch.js';

export const NOTICEPLACE_HERDER_MCP_URL = 'https://agent.bezrabotnyi.com/mcp';

export type NoticePlaceMcpClient = {
  connect(transport: unknown): Promise<void>;
  callTool(input: { name: string; arguments: Record<string, unknown> }, options?: { timeout?: number; signal?: AbortSignal }): Promise<unknown>;
  request?(input:{method:string;params:Record<string,unknown>},options?:{timeout?:number}):Promise<unknown>;
  close(): Promise<void>;
};
export type NoticePlaceMcpTransportFactory = (url: URL, tokenProvider: () => Promise<string>, requestInit: RequestInit) => unknown;

export type NoticePlaceMcpOptions = {endpoint?:string;publicOrigin?:string};

/** Pin native owner ingress; credentials may never follow a redirect or cleartext remote URL. */
export function noticePlaceMcpConnection(options:NoticePlaceMcpOptions={}) {
  const origin=new URL(options.publicOrigin??'https://agent.bezrabotnyi.com');
  const endpoint=new URL(options.endpoint??NOTICEPLACE_HERDER_MCP_URL);
  const loopback=['127.0.0.1','[::1]'].includes(endpoint.hostname);
  if(origin.protocol!=='https:'||origin.pathname!=='/'||origin.search||origin.hash||origin.username||origin.password
    ||endpoint.pathname!=='/mcp'||endpoint.search||endpoint.hash||endpoint.username||endpoint.password
    ||!(endpoint.protocol==='http:'&&loopback||endpoint.protocol==='https:'&&endpoint.origin===origin.origin))
    throw new Error('noticeplace_mcp_endpoint_invalid');
  return {endpoint,requestInit:{redirect:'error' as const,...(loopback?{headers:{Host:origin.host}}:{})}};
}

/** A scoped current-owner MCP client that preserves native receipts and task identity. */
export class NoticePlaceMcpPort {
  private client?: NoticePlaceMcpClient;
  private connecting?: Promise<NoticePlaceMcpClient>;
  private readonly connection:ReturnType<typeof noticePlaceMcpConnection>;
  constructor(
    private readonly tokenProvider: () => Promise<string>,
    private readonly clientFactory: () => NoticePlaceMcpClient = () => new Client({ name: 'agent-herder-noticeplace-v1', version: '1' }) as unknown as NoticePlaceMcpClient,
    private readonly transportFactory: NoticePlaceMcpTransportFactory = (url, tokenProvider, requestInit) =>
      new StreamableHTTPClientTransport(url, { authProvider: { token: tokenProvider }, requestInit, fetch: noticePlaceNativeFetch }),
    options:NoticePlaceMcpOptions={},
  ) { this.connection=noticePlaceMcpConnection(options); }

  private async connected(): Promise<NoticePlaceMcpClient> {
    if (this.client) return this.client;
    if (!this.connecting) {
      this.connecting = (async () => {
        const client = this.clientFactory();
        try {
          await client.connect(this.transportFactory(this.connection.endpoint, this.tokenProvider, this.connection.requestInit));
          this.client = client;
          return client;
        } catch (error) {
          await client.close().catch(() => undefined);
          throw error;
        }
      })().finally(() => { this.connecting = undefined; });
    }
    return this.connecting;
  }

  async call(tool: string, args: Record<string, unknown>): Promise<unknown> {
    const timeout=tool==='session_create'||tool==='deliver_message'?60_000:tool==='compat_task'?5_000:15_000;
    const response = await (await this.connected()).callTool({ name: tool, arguments: args },{timeout});
    if (!response || typeof response !== 'object' || Array.isArray(response)) throw new Error('noticeplace_mcp_invalid_response');
    const result = response as Record<string, unknown>;
    if (result.isError === true) return result; // Keep the exact no-effect/refusal receipt; callers classify it.
    // One layer only: compat_task's status/taskId/result are in structuredContent.
    return result.structuredContent && typeof result.structuredContent === 'object' && !Array.isArray(result.structuredContent)
      ? result.structuredContent : response;
  }

  async readOwnerState():Promise<unknown> {
    const headers=new Headers(this.connection.requestInit.headers);
    const token=await this.tokenProvider();
    if(!token.trim()||/[\r\n\0]/u.test(token))throw new Error('noticeplace_mcp_token_invalid');
    headers.set('Authorization',`Bearer ${token}`);
    const response=await noticePlaceNativeFetch(new URL('/api/settings/automation/disarm',this.connection.endpoint),{
      ...this.connection.requestInit,headers,signal:AbortSignal.timeout(5_000),
    });
    if(!response.ok)throw new Error('noticeplace_owner_read_unavailable');
    return response.json();
  }

  async readTask(taskId:string):Promise<unknown> {
    if(!taskId.trim()||/[\r\n\0]/u.test(taskId))throw new Error('noticeplace_mcp_task_identity_invalid');
    const client=await this.connected();
    if(!client.request)throw new Error('noticeplace_mcp_task_read_unavailable');
    const result=await client.request({method:'tasks/get',params:{taskId}},{timeout:5_000});
    if(!result||typeof result!=='object'||Array.isArray(result)||(result as Record<string,unknown>).taskId!==taskId)
      throw new Error('noticeplace_mcp_task_identity_mismatch');
    const task=result as Record<string,unknown>;
    if(task.status==='completed'&&task.result===undefined){
      const payload=await client.request({method:'tasks/result',params:{taskId}},{timeout:5_000});
      if(!payload||typeof payload!=='object'||Array.isArray(payload))throw new Error('noticeplace_mcp_task_payload_invalid');
      return {...task,result:payload};
    }
    return result;
  }

  async close(): Promise<void> {
    const client = this.client;
    this.client = undefined;
    if (client) await client.close();
  }
}
