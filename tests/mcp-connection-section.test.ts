import { readFileSync } from "node:fs";
import { join } from "node:path";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { classifySavedConnectionRead, readSavedConnection, revokeEffectText } from "../src/web-ui/settings/connections-section.js";
import { connectionRead, McpPublicationStatus } from "../src/web-ui/settings/mcp-connection-section.js";

// edge.json is what herder-http answers on /api/mcp-connection (pinned by the Rust
// test operator::connection_settings::tests::edge_fixture_matches_the_route).
const edge = JSON.parse(readFileSync(join(import.meta.dirname, "fixtures/herder-http-mcp-connection/edge.json"), "utf8"));

describe("the MCP connection section", () => {
  it("treats the server's OAuth-at-the-edge answer as information, not a failure", () => {
    expect(edge.status).toBe(503);
    expect(connectionRead(false, edge.body)).toEqual({ kind: "edge" });
  });
  it("uses the configured public endpoint instead of the local cabinet origin", () => {
    const address = { url: "https://herder.example/mcp", provider: "cloudflare" };
    expect(connectionRead(true, { mode: "public_oauth", ...address })).toEqual({ kind: "public", address });
    expect(connectionRead(true, { mode: "public_oauth", ...address, url: "http://127.0.0.1/mcp" })).toMatchObject({ kind: "error" });
  });
  it("offers a meshd address separately from the public OAuth endpoint", () => {
    const meshUrl = `mesh://${"a".repeat(64)}/herder`;
    const address = { url: "https://herder.example/mcp", provider: "frp" };
    expect(connectionRead(true, { mode: "public_oauth", ...address, meshUrl })).toEqual({ kind: "public", address, meshUrl });
    expect(connectionRead(true, { mode: "mesh", meshUrl })).toEqual({ kind: "mesh", meshUrl });
    expect(connectionRead(true, { mode: "mesh", meshUrl: address.url })).toMatchObject({ kind: "error" });
  });
  it("does not mistake the configured address for a confirmed publication", () => {
    const address = { url: "https://tls-home.t.became.bezrabotnyi.com/mcp", provider: "managed" };
    for (const publication of ["starting", "registered", "retrying", "config-error", "bezhook-not-found", "bezhook-command-rejected"]) {
      expect(connectionRead(true, { mode: "public_oauth", ...address, publication })).toEqual({
        kind: "public", address: { ...address, publication },
      });
    }
    expect(connectionRead(true, { mode: "public_oauth", ...address, publication: "unexpected" })).toEqual({
      kind: "public", address,
    });
  });
  it.each([
    ["bezhook-not-found", "не найден в PATH службы пастуха"],
    ["bezhook-command-rejected", "bezhook tls --help"],
  ] as const)("shows how to repair publication when the status is %s", (publication, hint) => {
    const markup = renderToStaticMarkup(createElement(McpPublicationStatus, {
      publication, stale: false, busy: false, onRefresh: vi.fn(),
    }));
    expect(markup).toContain(hint);
    expect(markup).toContain("повторит попытку с тем же адресом");
    expect(markup).not.toContain("BezHook подтвердил");
  });
  it("can refresh a TLS receipt without claiming that the address is live", () => {
    const render = (stale: boolean, busy = false) => renderToStaticMarkup(createElement(McpPublicationStatus, {
      publication: "registered", stale, busy, onRefresh: vi.fn(),
    }));
    expect(render(false)).toContain("Обновить статус публикации");
    expect(render(false)).toContain("Это не проверка доступности сейчас");
    expect(render(true)).toContain("Состояние публикации не обновилось");
    expect(render(true)).not.toContain("BezHook подтвердил");
    expect(render(true, true)).toContain('disabled=""');
  });
  it("keeps a connection and names known and unknown errors", () => {
    const connection = { url: "https://x/mcp", tokens: [] };
    expect(connectionRead(true, connection)).toEqual({ kind: "connection", connection });
    expect(connectionRead(true, {})).toMatchObject({ kind: "error" });
    expect(connectionRead(true, { url: connection.url })).toMatchObject({ kind: "error" });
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
