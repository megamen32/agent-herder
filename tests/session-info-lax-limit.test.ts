import { Client, InMemoryTransport } from "@modelcontextprotocol/client";
import { afterEach, describe, expect, it } from "vitest";
import { createAgentHerderMcpServer } from "../src/index.js";

// ZCode sent session_info with "limit": "40" (a string) and the client-side
// inputSchema validation rejected the call before any handler ran. LLM
// clients spell JSON numbers as strings; integer inputs must accept both.
const cleanup: Array<() => Promise<void>> = [];
afterEach(async () => { for (const close of cleanup.splice(0).reverse()) await close(); });

async function connect() {
  const server = createAgentHerderMcpServer(undefined, {});
  const client = new Client({ name: "lax-int-probe", version: "1" }, { versionNegotiation: { mode: "auto" } });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await client.connect(clientTransport);
  cleanup.push(async () => { await client.close(); await server.close(); });
  return client;
}

// The exact arguments ZCode sent when the call failed.
const zcodeCall = { harness: "zcode", limit: "40", sessionId: "ses_laxprobe00000000", view: "digest" } as const;
const validationFailure = /Input validation error|inputSchema validation|Expected number|invalid_type/i;

async function advertisedLimits(client: Client, name: string) {
  const { tools } = await client.listTools();
  const tool = tools.find((candidate) => candidate.name === name);
  expect(tool, `${name} is advertised`).toBeDefined();
  const found: unknown[] = [];
  (function walk(node: unknown) {
    if (!node || typeof node !== "object") return;
    for (const [key, value] of Object.entries(node as Record<string, unknown>)) {
      if (key === "limit") found.push(value);
      else walk(value);
    }
  })(tool!.inputSchema);
  return found;
}

describe("integer tool inputs spelled as strings", () => {
  it("advertises session_info.limit as integer-or-string", async () => {
    const client = await connect();
    const limits = await advertisedLimits(client, "session_info");
    expect(limits.length).toBeGreaterThan(0);
    for (const limit of limits) {
      expect(JSON.stringify(limit)).toContain('"string"');
      expect(JSON.stringify(limit)).toContain('"integer"');
    }
  });

  it("passes the exact ZCode call through input validation", async () => {
    const client = await connect();
    const spelled = await client.callTool({ name: "session_info", arguments: { ...zcodeCall } });
    const numeric = await client.callTool({ name: "session_info", arguments: { ...zcodeCall, limit: 40 } });
    // Validation is behind us: the handler ran and answered for both spellings.
    expect((spelled as { isError?: boolean }).isError).not.toBe(true);
    expect(JSON.stringify(spelled)).not.toMatch(validationFailure);
    expect(JSON.stringify(spelled)).toEqual(JSON.stringify(numeric));
  });

  it("still rejects a non-numeric limit and keeps the bound", async () => {
    const client = await connect();
    for (const limit of ["abc", "1.5", "201", ""]) {
      const result = await client.callTool({ name: "session_info", arguments: { ...zcodeCall, limit } });
      expect(JSON.stringify(result), `limit=${limit}`).toMatch(validationFailure);
    }
  });
});
