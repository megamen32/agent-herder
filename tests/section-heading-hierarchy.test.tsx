import { readFileSync } from "node:fs";
import * as React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { ScheduledTasksPanel, JobsView } from "../src/web-ui/scheduled-tasks.js";
import { PageFrame } from "../src/web-ui/codex-navigation.js";
import { SettingsScreen } from "../src/web-ui/settings/settings-screen.js";

const noOp = () => {};
const source = (file: string) => readFileSync(new URL("../src/web-ui/" + file, import.meta.url), "utf8");

describe("heading hierarchy for BezHarness admin sections", () => {
  it("uses Projects once and gives the launch routes their own subheading", () => {
    const markup = renderToStaticMarkup(<SettingsScreen tab="projects" onTabChange={noOp} onOpenLaunchSettings={noOp} onOpenAutomationSettings={noOp} />);
    expect(markup.match(/<h1>Проекты<\/h1>/g)).toHaveLength(1);
    expect(markup).toMatch(/<h2[^>]*>Маршруты запуска<\/h2>/);
  });
  it("separates the schedule and background jobs underneath the single Tasks title", () => {
    const shell = source("scheduled-tasks.tsx");
    const jobs = shell.slice(shell.indexOf("function JobsView"));
    const schedule = renderToStaticMarkup(<ScheduledTasksPanel />);
    expect(jobs).not.toContain("<h2>");
    expect(jobs).toMatch(/<section[^>]*aria-labelledby="background-jobs-title"[\s\S]*<h3 id="background-jobs-title">Идёт сейчас<\/h3>/);
    expect(schedule).toMatch(/<section[^>]*aria-labelledby="[^"]+"[\s\S]*<h3[^>]*>По расписанию<\/h3>/);
  });
  it("keeps one localized Workflows title in the shell", () => {
    expect(renderToStaticMarkup(<PageFrame section="workflows">x</PageFrame>).match(/<h1>Процессы<\/h1>/g)).toHaveLength(1);
    expect(source("workflow-screen.tsx")).not.toContain("<h2>Workflows</h2>");
  });
});

describe("background jobs and statistics hook decisions", () => {
  it("uses the task description when a scheduled task has no human title", async () => {
    const {scheduledTaskTitle,backgroundJobTitle}=await import("../src/web-ui/scheduled-tasks.js");
    expect(scheduledTaskTitle({sessionTitle:null, message:"Продолжить работу над отчётом", sessionId:"opaque-id"})).toBe("Продолжить работу над отчётом");
    expect(scheduledTaskTitle({sessionTitle:"  ", message:"   ", sessionId:"opaque-id"})).toBe("Продолжить задачу");
    expect(backgroundJobTitle({kind:"workflow",statusMessage:"workflow completed"})).toBe("Процесс завершён");
    expect(backgroundJobTitle({kind:"export-job",statusMessage:undefined})).toBe("Выгрузка");
  });
  it("counts active and failed background operations exactly as the existing view", async () => {
    const {backgroundJobSummary}=await import("../src/web-ui/scheduled-tasks.js");
    const states=["queued","running","waiting","cancelling","completed","failed","cancelled","interrupted"] as const;
    expect(backgroundJobSummary(states.map(state=>({state})))).toEqual({active:4,failed:2});
    expect(backgroundJobSummary([])).toEqual({active:0,failed:0});
  });
  it("keeps the existing bounded retry policy for a non-forced statistics read", async () => {
    const {statisticsRetryDelay}=await import("../src/web-ui/quota-panel.js");
    for(const error of [new TypeError("fixture network"),new DOMException("fixture timeout","TimeoutError"),new DOMException("fixture network","NetworkError")]){
      expect(statisticsRetryDelay(error,false,false,0)).toBe(1000);
      expect(statisticsRetryDelay(error,false,false,1)).toBe(2000);
      expect(statisticsRetryDelay(error,false,false,2)).toBeUndefined();
      expect(statisticsRetryDelay(error,true,false,0)).toBeUndefined();
      expect(statisticsRetryDelay(error,false,true,0)).toBeUndefined();
    }
    expect(statisticsRetryDelay(new Error("503 fixture"),false,false,0)).toBeUndefined();
  });
});


it("displays completed days inclusively through thirty days, then months", () => {
  const now = Date.parse("2026-12-26T12:00:00Z"), day = 24 * 60 * 60 * 1000;
  const clock = vi.spyOn(Date, "now").mockReturnValue(now);
  try {
    const cases = [
      [0, "только что"], [60_000, "1 мин"], [60*60_000, "1 ч"],
      [day, "вчера"], [2*day, "2 дн"], [5*day, "5 дн"],
      [30*day, "30 дн"], [31*day, "1 мес"], [60*day, "2 мес"],
    ] as const;
    const markup = [...cases.map(([age]) => new Date(now-age).toISOString()), "invalid"].map(updatedAt => {
      const markup = renderToStaticMarkup(<JobsView jobs={[{id:"fixture",kind:"fixture",state:"running",createdAt:updatedAt,updatedAt,resultRef:"fixture"}]} loading={false} cancellingJobIds={new Set()} onRefresh={noOp} onCancel={noOp} />);
      return markup;
    });
    expect(markup.slice(0,-1).map((html,index)=>html.includes(cases[index][1]))).toEqual(cases.map(()=>true));
    expect(markup.at(-1)).toContain("обновлено </div>");
  } finally { clock.mockRestore(); }
});


it("projects cancellation warnings only away from exact terminal jobs", async () => {
  const {visibleCancelWarnings}=await import("../src/web-ui/scheduled-tasks.js");
  const warnings = new Map([["a","warning a"],["b","warning b"],["missing","warning missing"]]);
  for (const state of ["completed","failed","cancelled","interrupted"] as const) {
    expect(visibleCancelWarnings([{id:"a",state},{id:"b",state:"running"}],warnings)).toEqual(["warning b","warning missing"]);
  }
  for (const state of ["queued","running","waiting","cancelling"] as const) {
    expect(visibleCancelWarnings([{id:"a",state},{id:"b",state:"running"}],warnings)).toEqual(["warning a","warning b","warning missing"]);
  }
  expect(visibleCancelWarnings([],warnings)).toEqual(["warning a","warning b","warning missing"]);
  expect(warnings.size).toBe(3);
});


it("accepts only the exact cancelled schedule receipt and preserves independent unknown warnings", async () => {
  const {scheduleKey, isScheduledCancelReceipt, visibleScheduledCancelWarnings, scheduledCancellationMessage}=await import("../src/web-ui/scheduled-tasks.js");
  const a={kind:"resume-after",id:"wait-rule:a"}, b={kind:"resume-after",id:"wait-rule:b"}, foreign={kind:"another-kind",id:a.id};
  const cancelled={...a,state:"cancelled",actions:[]};
  expect(isScheduledCancelReceipt(a,{task:cancelled})).toBe(true);
  for(const body of [{},{task:{...cancelled,id:b.id}},{task:{...cancelled,kind:foreign.kind}},{task:{...cancelled,state:"scheduled"}},{task:{...cancelled,actions:["cancel"]}},{task:{...a,state:"cancelled"}}])expect(isScheduledCancelReceipt(a,body)).toBe(false);
  const warnings=new Map([[scheduleKey(a),"A"],[scheduleKey(b),"B"]]);
  for(const state of ["scheduled","armed","paused","blocked","delivery_unknown","unknown"])expect(visibleScheduledCancelWarnings([{...a,state}],warnings)).toEqual(["A","B"]);
  expect(visibleScheduledCancelWarnings([],warnings)).toEqual(["A","B"]);
  expect(visibleScheduledCancelWarnings([{...foreign,state:"cancelled"}],warnings)).toEqual(["A","B"]);
  for(const state of ["cancelled","confirmed","rejected","failed"])expect(visibleScheduledCancelWarnings([{...a,state}],warnings)).toEqual(["B"]);
  expect(scheduledCancellationMessage(a,409,"schedule_changed")).not.toContain("Исход неизвестен");
  expect(scheduledCancellationMessage(a,409,"schedule_not_cancellable")).not.toContain("Исход неизвестен");
  expect(scheduledCancellationMessage(a,409,"fixture unknown")).toContain("Исход неизвестен");
  expect(scheduledCancellationMessage(a,503,"fixture unavailable")).toContain(a.id);
});

it("requires explicit scheduled task and source-error arrays before replacing the last list", async () => {
  const {isScheduledTasksResponse}=await import("../src/web-ui/scheduled-tasks.js");
  expect(isScheduledTasksResponse({tasks:[],errors:[]})).toBe(true);
  expect(isScheduledTasksResponse({tasks:[],errors:[{source:"fixture",error:"unread"}]})).toBe(true);
  for(const value of [undefined,null,{}, {errors:[]},{tasks:[]},{tasks:"malformed",errors:[]},{tasks:[],errors:null}])expect(isScheduledTasksResponse(value)).toBe(false);
});
