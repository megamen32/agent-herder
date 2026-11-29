import { expect, it, vi } from "vitest";
import { ClaudeCodeAdapter } from "../src/adapters/claude.js";
import { listModelsResult } from "../src/mcp-tools/handlers.js";

vi.mock("@anthropic-ai/claude-agent-sdk", () => ({
  query: () => ({
    supportedModels: async () => [{ value: "sonnet", resolvedModel: "claude-current-fixture" }],
    close() {},
  }),
}));

it("returns Claude's current supported models from a cold adapter", async () => {
  const result = await listModelsResult(new Map([["claude", new ClaudeCodeAdapter()]]), { harness: "claude" });
  expect(result[0]?.models).toContain("claude-current-fixture");
  expect(result[0]).toMatchObject({ source: "live" });
});

it("reports a missing adapter instead of omitting the requested harness", async () => {
  expect(await listModelsResult(new Map(), {harness:"qoder"})).toMatchObject([
    {harness:"qoder", models:[], source:"unavailable", error:"Harness adapter is unavailable"},
  ]);
});
