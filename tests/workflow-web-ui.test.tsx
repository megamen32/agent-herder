import { readFileSync } from "node:fs";
import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import {
  createWorkflowClient,
  type WorkflowDefinition,
  type WorkflowOverview,
} from "../src/web-ui/workflow-api.js";
import { inspectWorkflowSource } from "../src/web-ui/workflow-inspection.js";
import {
  WorkflowInspection,
  WorkflowWorkspace,
} from "../src/web-ui/workflow-screen.js";

const definition: WorkflowDefinition = {
  name: "review-release",
  source: `phase("Review");\nawait agent("codex").ask("Review it");\nconst decision = chooseRelease();`,
  revision: 4,
  updatedAt: "2026-12-09T10:00:00.000Z",
};

const overview: WorkflowOverview = {
  definitions: [{ name: definition.name, revision: definition.revision, updatedAt: definition.updatedAt }],
  automations: [{
    id: "automation-review",
    workflowName: definition.name,
    enabled: false,
    revision: 2,
    trigger: { kind: "cron", label: "Weekdays at 09:00" },
    updatedAt: "2026-12-09T09:00:00.000Z",
  }, {
    id: "automation-resource",
    workflowName: definition.name,
    enabled: true,
    revision: 1,
    trigger: {
      kind: "resource",
      label: "herder://sessions",
      resource: {
        mode: "push",
        status: "offline",
        armedWaits: 2,
        subscriptionState: "subscribed",
        linkedRun: { id: "run-active", status: "running" },
      },
    },
    updatedAt: "2026-12-09T09:30:00.000Z",
  }],
  executions: [{
    id: "run-complete",
    workflowName: definition.name,
    status: "completed",
    trigger: "Manual run",
    startedAt: "2026-12-09T10:01:00.000Z",
    finishedAt: "2026-12-09T10:02:00.000Z",
    steps: [{
      id: "agent-review",
      kind: "agent",
      label: "Review it",
      status: "completed",
      startedAt: "2026-12-09T10:01:00.000Z",
      finishedAt: "2026-12-09T10:02:00.000Z",
      retries: 1,
      receipt: "confirmed",
      session: { label: "Review session", url: "/?page=chat#/session/codex%3Ases_exact" },
    }],
    state: [{
      key: "releaseToken",
      redactedValue: "••••••••",
      revision: 7,
      lastWriter: "agent-review",
      lastWrittenAt: "2026-12-09T10:01:30.000Z",
    }],
  }],
  activeRuns: [{
    id: "run-active",
    workflowName: definition.name,
    status: "running",
    trigger: "Manual run",
    startedAt: "2026-12-09T10:03:00.000Z",
    steps: [{ id: "trigger", kind: "trigger", label: "Manual run", status: "completed" }],
    state: [],
  }],
};

describe("workflow API contract", () => {
  it("uses exact REST request shapes for definition CRUD, automation toggles, and manual runs", async () => {
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    const fetchImpl: typeof fetch = async (input, init) => {
      calls.push({ url: String(input), init });
      return new Response(JSON.stringify({
        definitions: [], automations: [], executions: [], activeRuns: [],
        definition, automation: overview.automations[0], execution: overview.executions[0], deleted: true,
      }), { status: 200, headers: { "content-type": "application/json" } });
    };
    const client = createWorkflowClient(fetchImpl);

    await client.list();
    await client.getDefinition("review/release");
    await client.createDefinition({ name: "review-release", source: "phase('Review')" });
    await client.updateDefinition("review-release", { source: "phase('Ship')", expectedRevision: 4 });
    await client.deleteDefinition("review-release", 4);
    await client.setAutomationEnabled("automation-review", { enabled: true, expectedRevision: 2 });
    await client.run("review-release", { branch: "main" });

    expect(calls.map(({ url, init }) => ({ url, method: init?.method ?? "GET", body: init?.body }))).toEqual([
      { url: "/api/workflows", method: "GET", body: undefined },
      { url: "/api/workflows/review%2Frelease", method: "GET", body: undefined },
      { url: "/api/workflows", method: "POST", body: JSON.stringify({ name: "review-release", source: "phase('Review')" }) },
      { url: "/api/workflows/review-release", method: "PUT", body: JSON.stringify({ source: "phase('Ship')", expectedRevision: 4 }) },
      { url: "/api/workflows/review-release", method: "DELETE", body: JSON.stringify({ expectedRevision: 4 }) },
      { url: "/api/workflow-automations/automation-review", method: "PATCH", body: JSON.stringify({ enabled: true, expectedRevision: 2 }) },
      { url: "/api/workflows/review-release/runs", method: "POST", body: JSON.stringify({ args: { branch: "main" } }) },
    ]);
  });
});

describe("workflow code and inspection", () => {
  it("recognizes declared runtime operations and keeps arbitrary TypeScript as a generic code step", () => {
    expect(inspectWorkflowSource(definition.source).map((step) => step.kind)).toEqual(["phase", "agent", "code"]);
  });

  it("keeps TypeScript as the only editor and separates definitions, automations, executions, and active runs", () => {
    const html = renderToStaticMarkup(<WorkflowWorkspace overview={overview} definition={definition} />);
    expect(html).toContain("TypeScript — единственный редактор");
    expect(html).toContain('aria-label="Код workflow на TypeScript"');
    expect(html).toContain("Определения");
    expect(html).toContain("Автоматизации");
    expect(html).toContain("История запусков");
    expect(html).toContain("Активные запуски");
    expect(html).not.toContain("contenteditable");
    expect(html).not.toContain("drag");
  });

  it("presents resource trigger delivery, armed waits, subscription, and linked-run state without implementing transport", () => {
    const html = renderToStaticMarkup(<WorkflowWorkspace overview={overview} definition={definition} initialSection="automations" />);
    expect(html).toContain("Ресурс · herder://sessions");
    expect(html).toContain("Режим: push");
    expect(html).toContain("Статус: offline");
    expect(html).toContain("Ожиданий вооружено: 2");
    expect(html).toContain("Подписка: subscribed");
    expect(html).toContain("Связанный запуск: run-active · running");
  });

  it.each(["push", "polling", "offline", "unsupported", "unauthorized"] as const)("presents resource trigger status %s", (status) => {
    const resource = overview.automations[1];
    const next: WorkflowOverview = {
      ...overview,
      automations: [{
        ...resource,
        trigger: { ...resource.trigger, kind: "resource", resource: { ...resource.trigger.resource, status } },
      }],
    };
    const html = renderToStaticMarkup(<WorkflowWorkspace overview={next} definition={definition} initialSection="automations" />);
    expect(html).toContain(`Статус: ${status}`);
  });

  it("renders the graph read-only, preserves the canonical session URL, and exposes only redacted durable state", () => {
    const execution = overview.executions[0];
    const html = renderToStaticMarkup(<WorkflowInspection definition={definition} execution={execution} />);
    expect(html).toContain("Граф только для чтения");
    expect(html).toContain('href="/?page=chat#/session/codex%3Ases_exact"');
    expect(html).toContain("Повторы: 1");
    expect(html).toContain("Квитанция: confirmed");
    expect(html).toContain("••••••••");
    expect(html).toContain("Ревизия 7");
    expect(html).not.toContain("<button");
  });

  it("has explicit loading, error, empty, mobile-outline, focus, and reduced-motion states", () => {
    const source = readFileSync(new URL("../src/web-ui/workflow-screen.tsx", import.meta.url), "utf8");
    const css = readFileSync(new URL("../src/web-ui/workflow-screen.css", import.meta.url), "utf8");
    const main = readFileSync(new URL("../src/web-ui/main.tsx", import.meta.url), "utf8");
    const navigation = readFileSync(new URL("../src/web-ui/codex-navigation.tsx", import.meta.url), "utf8");
    expect(source).toContain('role="status"');
    expect(source).toContain('role="alert"');
    expect(source).toContain("Workflow definitions have not been saved yet");
    expect(css).toContain("@media (max-width: 720px)");
    expect(css).toContain("grid-template-columns: 1fr");
    expect(css).toContain(":focus-visible");
    expect(css).toContain("prefers-reduced-motion: reduce");
    expect(main).toContain("{showWorkflows && <WorkflowScreen />}");
    expect(navigation).toContain('label: "Workflows"');
  });
});
