import { Client, InMemoryTransport } from "@modelcontextprotocol/client";
import { McpServer } from "@modelcontextprotocol/server";
import { expect, it } from "vitest";
import { registerSessionTools } from "../src/mcp/session-tools.js";
import { HerderEventBus } from "../src/herder-events.js";
import { HerderJobRegistry } from "../src/herder-jobs.js";

it("keeps full latest assistant text by default and offers a short preview", async () => {
  const session = { id: "preview-1", harness: "codex", status: "idle", title: "test", cwd: "/tmp", hostId: "fixture", lastActivity: "2026-01-01", needsPermission: false };
  const text = "x".repeat(300);
  const adapter = { type: "codex", name: "fixture", getSession: async () => session, getSessionMessages: async () => [
    { id: "assistant-1", role: "assistant", text, parts: [] },
  ] };
  const events = new HerderEventBus();
  const server = new McpServer({ name: "session-preview", version: "1" });
  registerSessionTools(server, { adapters: new Map([["codex", adapter as any]]), jobs: new HerderJobRegistry(events), events });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  const client = new Client({ name: "test", version: "1" }, { versionNegotiation: { mode: "auto" } });
  await server.connect(serverTransport); await client.connect(clientTransport);
  try {
    const full = await client.callTool({ name: "agent_info", arguments: { sessionId: session.id, harness: "codex" } });
    expect((full.structuredContent as any).conversation.latestAssistant.text).toHaveLength(300);
    const preview = await client.callTool({ name: "agent_info", arguments: { sessionId: session.id, harness: "codex", view: "preview" } });
    expect((preview.structuredContent as any).conversation.latestAssistant).toMatchObject({ text: "x".repeat(240), truncated: true });
  } finally { await client.close(); await server.close(); }
});
