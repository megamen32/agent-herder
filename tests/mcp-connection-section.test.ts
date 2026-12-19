import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { connectionRead } from "../src/web-ui/settings/mcp-connection-section.js";

// edge.json is what herder-http answers on /api/mcp-connection (pinned by the Rust
// test operator::connection_settings::tests::edge_fixture_matches_the_route).
const edge = JSON.parse(readFileSync(join(import.meta.dirname, "fixtures/herder-http-mcp-connection/edge.json"), "utf8"));

describe("the MCP connection section", () => {
  it("treats the server's OAuth-at-the-edge answer as information, not a failure", () => {
    expect(edge.status).toBe(503);
    expect(connectionRead(false, edge.body)).toEqual({ kind: "edge" });
  });
  it("keeps a connection and names known and unknown errors", () => {
    const connection = { url: "https://x/mcp", tokens: [] };
    expect(connectionRead(true, connection)).toEqual({ kind: "connection", connection });
    expect(connectionRead(false, { error: "token_not_found" })).toEqual({ kind: "error", message: "Токен не найден. Обновите список." });
    expect(connectionRead(false, {})).toEqual({ kind: "error", message: "Не удалось выполнить запрос к BezHarness. Повторите чтение позже." });
  });
});
