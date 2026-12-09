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
  it("adapts runtime overview, graphs and redacted state without inventing session links", async () => {
    const fetchImpl: typeof fetch = async (input) => {
      const path = String(input);
      const payload: Record<string, unknown> = {
        "/api/workflows": { workflows: [{ name: "review", revision: 3, updated_at_ms: 1000 }] },
        "/api/workflow-automations": { automations: [{ automation_ref: "auto", workflow: "review", revision: 2, enabled: true, trigger: { cron: "0 9 * * *", webhook: null }, updated_at_ms: 1000 }] },
        "/api/workflow-runs": { runs: [{ id: "run", state: "running", created_at_ms: 1000, updated_at_ms: 2000, metadata: { workflow: "review" } }] },
        "/api/workflow-runs/run/graph": { graph: { kind: "execution", nodes: [{ id: "call:1", kind: "agent", status: "completed", session_ref: "opaque", native_session_id: "native" }, { id: "call:2", kind: "agent.ask", status: "completed", session_ref: "ref", native_session_id: "thread:7", harness: "codex", remote: false }], edges: [], inspection_only: true } },
        "/api/workflows/review/state": { state: [{ key: "secret", value: null, redacted: true, revision: 4, last_writer_run: "run", last_writer_at_ms: 2000 }] },
      };
      return new Response(JSON.stringify(payload[path] ?? {}), { status: 200 });
    };
    const result = await createWorkflowClient(fetchImpl).list();
    expect(result.definitions[0]).toMatchObject({ name: "review", revision: 3 });
    expect(result.automations[0]).toMatchObject({ id: "auto", workflowName: "review", trigger: { kind: "cron", label: "0 9 * * *" } });
    expect(result.executions).toHaveLength(0);
    expect(result.activeRuns[0]).toMatchObject({ id: "run", workflowName: "review", status: "running", steps: [{ id: "call:1" }, { id: "call:2", session: { url: "/?page=chat#/session/codex%3Athread%3A7" } }], state: [{ key: "secret", redactedValue: "••••••••" }] });
    expect(result.activeRuns[0].steps[0].session).toBeUndefined();
  });
  it("uses the backend definition graph rather than guessing calls in strings", async () => {
    const fetchImpl: typeof fetch = async (input) => new Response(JSON.stringify(String(input).endsWith("/graph")
      ? { graph: { nodes: [{ id: "code", kind: "code", label: "TypeScript code" }, { id: "op", kind: "operation", operation: "http" }] } }
      : { workflow: { name: "review", source: "const x = 'ask()'", revision: 1, updated_at_ms: 1000 } }), { status: 200 });
    const result = await createWorkflowClient(fetchImpl).getDefinition("review");
    expect(result.graph?.map((node) => node.label)).toEqual(["TypeScript code", "http"]);
  });
  it("uses exact REST request shapes for definition CRUD, automation toggles, and manual runs", async () => {
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    const fetchImpl: typeof fetch = async (input, init) => {
      calls.push({ url: String(input), init });
      const workflow = { name: definition.name, source: definition.source, revision: 4, updated_at_ms: 1000 };
      const automation = { automation_ref: "automation-review", workflow: "review-release", trigger: { cron: "daily" }, revision: 2, updated_at_ms: 1000, enabled: true };
      return new Response(JSON.stringify({ workflows: [], automations: [], runs: [], workflow, automation, graph: { nodes: [] }, run_id: "run", status: "queued", run: { id: "run", state: "queued", metadata: { workflow: "review-release" }, created_at_ms: 1000 } }), { status: 200, headers: { "content-type": "application/json" } });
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
      { url: "/api/workflow-automations", method: "GET", body: undefined },
      { url: "/api/workflow-runs", method: "GET", body: undefined },
      { url: "/api/workflows/review%2Frelease", method: "GET", body: undefined },
      { url: "/api/workflows/review%2Frelease/graph", method: "GET", body: undefined },
      { url: "/api/workflows", method: "POST", body: JSON.stringify({ name: "review-release", source: "phase('Review')" }) },
      { url: "/api/workflows/review-release", method: "PUT", body: JSON.stringify({ source: "phase('Ship')", expectedRevision: 4 }) },
      { url: "/api/workflows/review-release?revision=4", method: "DELETE", body: undefined },
      { url: "/api/workflow-automations/automation-review", method: "PATCH", body: JSON.stringify({ enabled: true, revision: 2 }) },
      { url: "/api/workflows/review-release/runs", method: "POST", body: JSON.stringify({ args: { branch: "main" } }) },
      { url: "/api/workflow-runs/run", method: "GET", body: undefined },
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
