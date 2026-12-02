import { Client, InMemoryTransport } from "@modelcontextprotocol/client";
import { McpServer } from "@modelcontextprotocol/server";
import { expect, it } from "vitest";
import { registerHealthTool } from "../src/mcp/health-tool.js";

it("returns a cheap structured local health result", async () => {
  const server = new McpServer({ name: "health", version: "1" });
  registerHealthTool(server);
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  const client = new Client({ name: "test", version: "1" }, { versionNegotiation: { mode: "auto" } });
  await server.connect(serverTransport); await client.connect(clientTransport);
  try {
    const result = await client.callTool({ name: "health", arguments: {} });
    expect(result.structuredContent).toMatchObject({ ok: true, state: "healthy" });
    expect((result.structuredContent as any).hostId).toEqual(expect.any(String));
  } finally { await client.close(); await server.close(); }
});
