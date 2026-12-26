import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { AutopilotChoiceStatusView, decodeChoiceStatus, readChoiceStatus } from "../src/web-ui/autopilot-choice-status.js";

const target = {hostId:"host",harness:"codex",sessionId:"session"};
const message = "Автопилот ждёт вашего выбора. Ответьте в этом чате, и он продолжит.";
const receipt = {target:{...target,instanceRef:"instance"},message};
describe("modern choice status", () => {
  it("shows only a current exact read-only choice, never offers a resume button", () => {
    const read = decodeChoiceStatus(receipt, target);
    expect(read).toMatchObject({target,message});
    const html = renderToStaticMarkup(<AutopilotChoiceStatusView target={target} state={read}/>);
    expect(html).toContain(message);
    expect(html).not.toContain("<button");
    expect(renderToStaticMarkup(<AutopilotChoiceStatusView target={{...target,hostId:"other"}} state={read}/>)).toBe("");
    for (const other of [{...receipt,message:"unknown"},{...receipt,target:{...receipt.target,sessionId:"foreign"}},{...receipt,target:{...target,instanceRef:""}}]) {
      expect(decodeChoiceStatus(other,target)).toBeUndefined();
    }
  });
  it("uses an exact host-scoped GET and respects abort, never sends a command", async () => {
    const controller = new AbortController();
    const calls: Array<[string,RequestInit|undefined]> = [];
    const fetcher: typeof fetch = async (url, init) => {calls.push([String(url),init]);return new Response(JSON.stringify(receipt),{status:200})};
    expect(await readChoiceStatus(target,controller.signal,fetcher)).toMatchObject({message});
    expect(calls).toHaveLength(1);
    expect(calls[0][0]).toBe("/api/autopilot/sessions/codex/session/choice-status?hostId=host");
    expect(calls[0][1]).toMatchObject({method:"GET",signal:controller.signal});
    controller.abort();
    expect(await readChoiceStatus(target,controller.signal,fetcher)).toBeUndefined();
    expect(calls).toHaveLength(1);
  });
});
