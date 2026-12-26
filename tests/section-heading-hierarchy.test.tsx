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
