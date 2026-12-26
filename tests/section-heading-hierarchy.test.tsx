import { readFileSync } from "node:fs";
import * as React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { ScheduledTasksPanel } from "../src/web-ui/scheduled-tasks.js";
import { SettingsScreen } from "../src/web-ui/settings/settings-screen.js";

const noOp = () => {};
const source = (file: string) => readFileSync(new URL("../src/web-ui/" + file, import.meta.url), "utf8");
const chatHeading = () => source("session-sidebar.tsx").split('<div className="chat-heading">')[1].split('</h2>').slice(0, 4).join('</h2>');

describe("heading hierarchy for BezHarness admin sections", () => {
  it("uses Projects once and gives the launch routes their own subheading", () => {
    const markup = renderToStaticMarkup(<SettingsScreen tab="projects" onTabChange={noOp} onOpenLaunchSettings={noOp} onOpenAutomationSettings={noOp} />);
    expect(markup.match(/<h1>Проекты<\/h1>/g)).toHaveLength(1);
    expect(markup).toMatch(/<h2[^>]*>Маршруты запуска<\/h2>/);
  });
  it("separates the schedule and background jobs underneath the single Tasks title", () => {
    const shell = source("main.tsx");
    const jobs = shell.slice(shell.indexOf("function JobsView"), shell.indexOf("function Markdown"));
    const schedule = renderToStaticMarkup(<ScheduledTasksPanel />);
    expect(chatHeading()).toContain("<h2>Задачи</h2>");
    expect(jobs).not.toContain("<h2>");
    expect(jobs).toMatch(/<section[^>]*aria-labelledby="background-jobs-title"[\s\S]*<h3 id="background-jobs-title">В фоне<\/h3>/);
    expect(schedule).toMatch(/<section[^>]*aria-labelledby="[^"]+"[\s\S]*<h3[^>]*>По расписанию<\/h3>/);
  });
  it("keeps one localized Workflows title in the shell", () => {
    expect(chatHeading()).toContain("<h2>Рабочие процессы</h2>");
    expect(source("workflow-screen.tsx")).not.toContain("<h2>Workflows</h2>");
  });
});

describe("background jobs and statistics hook decisions", () => {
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
