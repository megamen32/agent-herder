import { Client, InMemoryTransport } from "@modelcontextprotocol/client";
import { McpServer } from "@modelcontextprotocol/server";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, expect, it } from "vitest";
import { HerderEventBus } from "../src/herder-events.js";
import { HerderJobRegistry } from "../src/herder-jobs.js";
import { registerControlPlaneTools } from "../src/mcp/control-plane-tools.js";
import { UserMessageDelivery } from "../src/user-message-delivery.js";

const roots: string[] = [];
afterEach(async () => { await Promise.all(roots.splice(0).map(path => rm(path, { recursive: true, force: true }))); });

it("looks up a persisted delivery receipt by inputId through MCP", async () => {
  const root = await mkdtemp(join(tmpdir(), "herder-delivery-status-"));
  roots.push(root);
  const events = new HerderEventBus();
  const jobs = new HerderJobRegistry(events, { persistencePath: join(root, "jobs.json") });
  jobs.start({
    kind: "Доставка сообщения", ownerSessionId: "session-1", durableOnce: true,
    idempotencyKey: "user-message\0codex\0session-1\0input-1", requestFingerprint: "fingerprint-1",
    run: async () => ({ ok: true, admitted: true, inputId: "input-1", nativeInputMessageId: "msg-1" }),
  });
  const delivery = new UserMessageDelivery(new Map(), { sendMessage: async () => ({ ok: true }) }, jobs);
  const server = new McpServer({ name: "delivery-status-test", version: "1" });
  registerControlPlaneTools(server, { jobs, events, coordination: {} as never, userMessageDelivery: delivery });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  const client = new Client({ name: "delivery-status-client", version: "1" }, { versionNegotiation: { mode: "auto" } });
  await server.connect(serverTransport);
  await client.connect(clientTransport);
  const response = await client.callTool({ name: "delivery_status", arguments: { inputId: "input-1" } });
  expect(JSON.parse(response.content[0]?.text ?? "{}")).toMatchObject({ receipt: { ok: true, inputId: "input-1", admitted: true } });
  const restored = new HerderJobRegistry(events, { persistencePath: join(root, "jobs.json") });
  expect(restored.findDurableDeliveryByInputId("input-1")?.result).toMatchObject({ inputId: "input-1" });
  await client.close();
  await server.close();
});

it("returns null for an unknown inputId", async () => {
  const root = await mkdtemp(join(tmpdir(), "herder-delivery-status-miss-"));
  roots.push(root);
  const events = new HerderEventBus();
  const jobs = new HerderJobRegistry(events, { persistencePath: join(root, "jobs.json") });
  const server = new McpServer({ name: "delivery-status-miss-test", version: "1" });
  registerControlPlaneTools(server, { jobs, events, coordination: {} as never, userMessageDelivery: new UserMessageDelivery(new Map(), { sendMessage: async () => ({ ok: true }) }, jobs) });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  const client = new Client({ name: "delivery-status-miss-client", version: "1" }, { versionNegotiation: { mode: "auto" } });
  await server.connect(serverTransport); await client.connect(clientTransport);
  const response = await client.callTool({ name: "delivery_status", arguments: { inputId: "missing" } });
  expect(JSON.parse(response.content[0]?.text ?? "{}")).toEqual({ receipt: null });
  await client.close(); await server.close();
});
