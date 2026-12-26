import { describe, it, expect } from "vitest";
import { creationModels } from "../src/web-ui/creation-models.js";
describe("native new-session model choices", () => {
  it("offers the required ZCode reasoning selection instead of its rejected alias", () => {
    const base = "account:zai-individual-coding-plan/GLM-5.3";
    expect(creationModels("zcode", [base, "minimax/MiniMax-M3", `${base}$max`])).toEqual([`${base}$max`, "minimax/MiniMax-M3"]);
  });
  it("preserves explicit variants and models without variants for every other harness", () => {
    const models = ["provider/model", "provider/model$high", "provider/other"];
    expect(creationModels("codex", models)).toEqual(models);
    expect(creationModels("zcode", models)).toEqual(["provider/model$high", "provider/other"]);
  });
});

describe("local session creation request", () => {
  const now="2026-01-02T03:04:05.000Z", uuid="abcd1234-1111-2222-3333-444455556666";
  it("preserves the native model, trimmed cwd, Codex tier and generated name", async () => {
    const {creationPayload}=await import("../src/web-ui/composer-queue.js");
    expect(creationPayload({harness:"codex",cwd:" /fixture ",model:" fixture/model ",serviceTier:"fast"},now,uuid)).toEqual({
      harness:"codex",name:"codex-20260102030405-abcd1234",cwd:"/fixture",model:"fixture/model",serviceTier:"fast",
    });
    expect(creationPayload({harness:"fast-agent",cwd:"/a",model:"",serviceTier:"fast"},now,uuid)).toEqual({
      harness:"fast-agent",name:"fast-agent-20260102030405-abcd1234",cwd:"/a",model:undefined,
    });
  });
  it("keeps the browser draft contract and refuses a blank native cwd", async () => {
    const {creationPayload}=await import("../src/web-ui/composer-queue.js");
    for(const harness of ["chatgpt","zai"]){
      expect(creationPayload({harness,cwd:"",model:"not-sent",serviceTier:"normal"},now,uuid)).toEqual({
        harness,name:harness+"-20260102030405-abcd1234",cwd:"/",model:undefined,
      });
    }
    expect(creationPayload({harness:"codex",cwd:" ",model:"m",serviceTier:"normal"},now,uuid)).toBeUndefined();
  });
});
