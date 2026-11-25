import { Client, StreamableHTTPClientTransport } from '@modelcontextprotocol/client';
import { StdioClientTransport } from '@modelcontextprotocol/client/stdio';
import { homedir } from 'node:os';
import { join } from 'node:path';

export const NOTICEPLACE_HERDER_MCP_URL = 'https://mcp.bezrabotnyi.com/server/shell-roomhacker-server-100-agentherder/mcp';
export const NOTICEPLACE_LOCAL_MCP_PROTOCOL_VERSION = '2026-07-28';

export type NoticePlaceMcpClient = {
  connect(transport: unknown): Promise<void>;
  callTool(input: { name: string; arguments: Record<string, unknown> }, options?: { timeout?: number; signal?: AbortSignal }): Promise<unknown>;
  close(): Promise<void>;
};
export type NoticePlaceMcpTransportFactory = (url: URL, tokenProvider: () => Promise<string>) => unknown;
export type NoticePlaceLocalMcpTransportFactory = (command: string, profile: string) => unknown;

/** A scoped shared-child MCP client that preserves native async-task envelopes. */
export class NoticePlaceMcpPort {
  private client?: NoticePlaceMcpClient;
  private connecting?: Promise<NoticePlaceMcpClient>;
  constructor(
    private readonly tokenProvider: () => Promise<string>,
    private readonly clientFactory: () => NoticePlaceMcpClient = () => new Client({ name: 'agent-herder-noticeplace-v1', version: '1' }) as unknown as NoticePlaceMcpClient,
    private readonly transportFactory: NoticePlaceMcpTransportFactory = (url, tokenProvider) =>
      new StreamableHTTPClientTransport(url, { authProvider: { token: tokenProvider } }),
  ) {}

  private async connected(): Promise<NoticePlaceMcpClient> {
    if (this.client) return this.client;
    if (!this.connecting) {
      this.connecting = (async () => {
        const client = this.clientFactory();
        try {
          await client.connect(this.transportFactory(new URL(NOTICEPLACE_HERDER_MCP_URL), this.tokenProvider));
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
    const timeout=tool==='create'||tool==='deliver'?60_000:tool==='compat_task'?5_000:15_000;
    const response = await (await this.connected()).callTool({ name: tool, arguments: args },{timeout});
    if (!response || typeof response !== 'object' || Array.isArray(response)) throw new Error('noticeplace_mcp_invalid_response');
    const result = response as Record<string, unknown>;
    if (result.isError === true) return result; // Keep the exact no-effect/refusal receipt; callers classify it.
    // One layer only: compat_task's status/taskId/result are in structuredContent.
    return result.structuredContent && typeof result.structuredContent === 'object' && !Array.isArray(result.structuredContent)
      ? result.structuredContent : response;
  }

  async close(): Promise<void> {
    const client = this.client;
    this.client = undefined;
    if (client) await client.close();
  }
}

/** Connect the server-local compatibility facade directly to its Rust owner. */
export class NoticePlaceLocalMcpPort {
  private client?: NoticePlaceMcpClient;
  private connecting?: Promise<NoticePlaceMcpClient>;

  constructor(
    private readonly core: string = process.env.AGENT_HERDER_NOTICEPLACE_NATIVE_CORE ?? join(homedir(), '.local/bin/herder_native_stdio'),
    private readonly profile: string = process.env.AGENT_HERDER_NOTICEPLACE_NATIVE_PROFILE ?? join(homedir(), '.config/agent-herder/noticeplace-profile.json'),
    private readonly clientFactory: () => NoticePlaceMcpClient = () => new Client(
      { name: 'agent-herder-noticeplace-local', version: '1' },
      { versionNegotiation: { mode: { pin: NOTICEPLACE_LOCAL_MCP_PROTOCOL_VERSION } } },
    ) as unknown as NoticePlaceMcpClient,
    private readonly transportFactory: NoticePlaceLocalMcpTransportFactory = (command, selectedProfile) =>
      new StdioClientTransport({
        command,
        args: ['--trusted-owner-profile', selectedProfile],
        env: { HOME: homedir(), PATH: '/usr/bin:/bin' },
        stderr: 'ignore',
      }),
  ) {}

  private async connected(): Promise<NoticePlaceMcpClient> {
    if (this.client) return this.client;
    if (!this.connecting) {
      this.connecting = (async () => {
        const client = this.clientFactory();
        try {
          await client.connect(this.transportFactory(this.core, this.profile));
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
    const timeout = tool === 'create' || tool === 'deliver' ? 60_000 : tool === 'compat_task' ? 5_000 : 15_000;
    const response = await (await this.connected()).callTool({ name: tool, arguments: args }, { timeout });
    if (!response || typeof response !== 'object' || Array.isArray(response)) throw new Error('noticeplace_local_mcp_invalid_response');
    const result = response as Record<string, unknown>;
    if (result.isError === true) return result;
    return result.structuredContent && typeof result.structuredContent === 'object' && !Array.isArray(result.structuredContent)
      ? result.structuredContent : response;
  }

  async close(): Promise<void> {
    const client = this.client;
    this.client = undefined;
    if (client) await client.close();
  }
}
