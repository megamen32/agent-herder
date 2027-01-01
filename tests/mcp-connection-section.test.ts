import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it, vi } from "vitest";
import { classifySavedConnectionRead, readSavedConnection, revokeEffectText } from "../src/web-ui/settings/connections-section.js";
import { connectionRead, readPublication } from "../src/web-ui/settings/mcp-connection-section.js";

// edge.json is what herder-http answers on /api/mcp-connection (pinned by the Rust
// test operator::connection_settings::tests::edge_fixture_matches_the_route).
const edge = JSON.parse(readFileSync(join(import.meta.dirname, "fixtures/herder-http-mcp-connection/edge.json"), "utf8"));

describe("the MCP connection section", () => {
  it("treats the server's OAuth-at-the-edge answer as information, not a failure", () => {
    expect(edge.status).toBe(503);
    expect(connectionRead(false, edge.body)).toEqual({ kind: "edge" });
  });
  const publication = { url: "https://tls-one.t.became.bezrabotnyi.com/mcp", provider: "shared", phase: "retrying" };
  it("shows a known address without claiming that it is registered", () => {
    expect(connectionRead(false, { ...edge.body, publication })).toEqual({ kind: "edge", publication });
    expect(readPublication({ ...publication, phase: "registered", extra: "not projected" }))
      .toEqual({ ...publication, phase: "registered" });
  });
  it.each([
    { phase: "unknown" }, { phase: "constructor" }, { provider: "ngrok" },
    { url: "http://one.example.net/mcp" }, { url: "https://one.example.net/mcp?token=private" },
    { url: "https://user:token@one.example.net/mcp" }, { url: "https://one.example.net/cabinet" },
  ])("does not display invalid publication data %j", (change) => {
    const body = { ...edge.body, publication: { ...publication, ...change } };
    expect(connectionRead(false, body)).toEqual({ kind: "edge" });
  });
  it("keeps a connection and names known and unknown errors", () => {
    const connection = { url: "https://x/mcp", tokens: [] };
    expect(connectionRead(true, connection)).toEqual({ kind: "connection", connection });
    expect(connectionRead(false, { error: "token_not_found" })).toEqual({ kind: "error", message: "Токен не найден. Обновите список." });
    expect(connectionRead(false, {})).toEqual({ kind: "error", message: "Не удалось выполнить запрос к BezHarness. Повторите чтение позже." });
  });
});


describe("Notice Place saved revocation is not launch authority", () => {
  const saved = { centerUrl: "https://fixture.test", purpose: "noticeplace.health-analysis", permissions: [], state: "revoked", connectedAt: "2026-12-01T00:00:00Z", revokedAt: "2026-12-02T00:00:00Z" };
  const envelope = { ok: true, connection: saved };
  it.each([401,403,404,503,302])("classifies exact non-200 saved-record status %i before body", status=>{
    expect(classifySavedConnectionRead(status,false,envelope)).toEqual({kind:"unknown",status});
  });
  it("uses only a well-typed saved record and explicit absence",()=>{
    expect(classifySavedConnectionRead(200,false,{...envelope,connection:{...saved,token:"not projected"}})).toEqual({kind:"record",connection:{...saved,tokenFingerprint:undefined}});
    expect(classifySavedConnectionRead(200,false,{ok:true,connection:null})).toEqual({kind:"record",connection:null});
    expect(classifySavedConnectionRead(200,true,envelope)).toEqual({kind:"unknown",status:200});
  });
  it.each([401, 403, 404, 503, 302])("does not claim launch authorization on saved-record HTTP %i", async (status) => {
    const fetcher = vi.fn(async () => new Response(JSON.stringify({ code: "connection_revoked", ...envelope }), { status }));
    const result = await readSavedConnection(fetcher as typeof fetch);
    expect(revokeEffectText(result)).toContain("Разрешение ключа для запуска не проверено");
    expect(revokeEffectText(result)).not.toContain("Отзыв действует");
    expect(revokeEffectText(result)).not.toContain("центр ещё получает разрешение");
    expect(fetcher).toHaveBeenCalledTimes(1);
    expect(fetcher).toHaveBeenCalledWith("/api/settings/connections", { method: "GET", cache: "no-store", redirect: "manual" });
  });
  it.each([{}, {ok:true}, {ok:true,connection:{state:"revoked"}}, {ok:false,connection:saved}])("keeps malformed saved-record 200 unknown: %j", async body => {
    const result=await readSavedConnection(async()=>new Response(JSON.stringify(body),{status:200}));
    expect(revokeEffectText(result)).toContain("Не удалось подтвердить сохранённую запись");
    expect(revokeEffectText(result)).toContain("Разрешение ключа для запуска не проверено");
  });
  it("distinguishes a confirmed local record from an authorization receipt", async () => {
    const result=await readSavedConnection(async()=>new Response(JSON.stringify(envelope),{status:200}));
    expect(revokeEffectText(result)).toContain("В herder сохранена запись об отзыве");
    expect(revokeEffectText(result)).toContain("Разрешение ключа для запуска не проверено");
    const connected=await readSavedConnection(async()=>new Response(JSON.stringify({ok:true,connection:{...saved,state:"connected",revokedAt:null}}),{status:200}));
    expect(revokeEffectText(connected)).toContain("В herder подключение записано как действующее");
    expect(revokeEffectText(connected)).toContain("Разрешение ключа для запуска не проверено");
  });
  it("does not accept network, non-JSON or redirected HTTP success as authority", async()=>{
    const network=await readSavedConnection(async()=>{throw Error("offline");});
    const badJson=await readSavedConnection(async()=>new Response("<html />",{status:200}));
    const redirect=new Response(JSON.stringify(envelope),{status:200});
    Object.defineProperty(redirect,"redirected",{value:true});
    for(const result of [network,badJson,await readSavedConnection(async()=>redirect)]) {
      expect(revokeEffectText(result)).toContain("Не удалось подтвердить сохранённую запись");
      expect(revokeEffectText(result)).toContain("Разрешение ключа для запуска не проверено");
    }
  });
});
