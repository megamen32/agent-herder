import { readFileSync } from "node:fs";
import React from "react";
import { processTitle, runReason, scenarioRows, scheduleText, lifetime, stepTitle, descriptionOf } from '../src/web-ui/workflow-screen.js';
it('opens the archive on demand and restores permanently at the listed revision', async () => {
  const calls: string[] = [];
  const client = createWorkflowClient(async(path,init)=>{
    calls.push(`${init?.method ?? 'GET'} ${path}`);
    if (init?.method==='PATCH') expect(JSON.parse(String(init.body))).toEqual({keepDays:0,expectedRevision:7});
    return Response.json({workflows:[{name:'review',revision:7,kind:'temporary',expires_at_ms:1,used_at_ms:3,updated_at_ms:1}],archived:1,automations:[],runs:[]});
  });
  const list = await client.list();
  expect(list.archived).toBe(1);
  expect(calls).not.toContain('GET /api/workflows?archived=true');
  const archive = await client.archive!();
  expect(archive[0]).toMatchObject({kind:'temporary',expires:1,usedAt:3});
  const html = renderToStaticMarkup(<WorkflowWorkspace initialSection="definitions" overview={list} archive={archive}/>);
  expect(html).toContain('<details><summary>Архив · 1');
  expect(html).toContain('Оставить насовсем');
  expect(html).toContain('Вернуть');
  expect(html).not.toContain('1970');
  await client.keep!(archive[0]);
  expect(calls.slice(-2)).toEqual(['GET /api/workflows?archived=true','PATCH /api/workflows/review']);
});
it('shows a pending pause as work, questions separately and failures before successes', async () => {
  const runs = ['waiting','waiting','completed','failed'].map((state,i)=>({state,id:String(i),created_at_ms:1000,updated_at_ms:2000,metadata:{workflow:`item${i}`,pending:[{kind:i?'agent.ask':'sleep'}]}}));
  const client = createWorkflowClient(async()=>Response.json({workflows:[],automations:[],runs,graph:{nodes:[]},state:[]}));
  const html = renderToStaticMarkup(<WorkflowWorkspace overview={await client.list()}/>);
  expect(html.indexOf('Пауза')).toBeGreaterThan(0);
  expect(html.indexOf('Пауза')).toBeLessThan(html.indexOf('Ждут ответа'));
  expect(html.indexOf('Вопрос агенту')).toBeGreaterThan(html.indexOf('Ждут ответа'));
  expect(html.indexOf('item3')).toBeLessThan(html.indexOf('item2'));
});
it('explains runs and orders searchable scenarios by manual use', () => {
  expect(processTitle('acceptance-064860f9')).toBe('Проверка запуска');
  expect(runReason('Error: native execution arguments exceed or violate trusted policy')).toContain('параметры');
  expect(scheduleText('*/20 * * * *')).toBe('Каждые 20 мин');
  expect(stepTitle('agent.ask')).toBe('Вопрос агенту');
  expect(stepTitle('service_call_22', 'agent')).toBe('Работа агента');
  expect(stepTitle('Review changes', 'phase')).toBe('Review changes');
  expect(descriptionOf('// Первое. Второе.')).toBe('Первое.');
  expect(lifetime(1)).toBe('Временный');
  expect(scenarioRows([{name:'other'}, {name:'merge-green',usedAt:2},{name:'hand-out',usedAt:3}], '').map(x=>x.name)).toEqual(['hand-out','merge-green','other']);
  expect(scenarioRows([{name:'hand-out'}], 'задач')).toHaveLength(1);
});
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import {
  createWorkflowClient,
  workflowReadRetryDelay,
  type WorkflowDefinition,
  type WorkflowOverview,
} from "../src/web-ui/workflow-api.js";
import { inspectWorkflowSource } from "../src/web-ui/workflow-inspection.js";
import { sessionKeyFromHash } from "../src/web-ui/session-list.js";
import {
  WorkflowInspection,
  WorkflowWorkspace,
  cancellableWorkflowRun, mergeWorkflowOverview, projectWorkflowCancel, settleWorkflowCancels, workflowBlockMessage,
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

describe("workflow busy read retry", () => {
  it("decides the retry delay only for node_busy and stops after three tries", () => {
    const busy = Object.assign(new Error("Сервер занят"), { code: "node_busy" });
    expect([0, 1, 2, 3, -1].map((attempt) => workflowReadRetryDelay(busy, attempt))).toEqual([500, 1000, 2000, undefined, undefined]);
    expect(workflowReadRetryDelay(new Error("other"), 0)).toBeUndefined();
    expect(workflowReadRetryDelay(undefined, 0)).toBeUndefined();
  });
  it("never repeats a write refused as node_busy", async () => {
    let calls = 0;
    const fetchImpl: typeof fetch = async () => {
      calls++;
      return new Response(JSON.stringify({ error: "node_busy", admissionUnknown: false }), { status: 409 });
    };
    await expect(createWorkflowClient(fetchImpl).run("review", {}, "attempt-key")).rejects.toThrow("Сервер занят");
    expect(calls).toBe(1);
  });
  it("shows loading and final failure only for the missing block", () => {
    expect(workflowBlockMessage({ definitions: "loading" }, "definitions", false)).toBe("Список ещё загружается");
    expect(workflowBlockMessage({ definitions: "failed" }, "definitions", false)).toBe("Не удалось загрузить, повторим сами");
    expect(workflowBlockMessage({ definitions: "failed" }, "definitions", true)).toBe("");
    expect(workflowBlockMessage({ definitions: "ready" }, "definitions", false)).toBe("");
    expect(workflowBlockMessage(undefined, "runs", false)).toBe("");
    const partial = { definitions: [], automations: [], executions: [], activeRuns: [], listStatus: { definitions: "failed" as const } };
    const previous = { ...overview, listStatus: { definitions: "ready" as const } };
    expect(mergeWorkflowOverview(previous, partial).definitions).toEqual(overview.definitions);
    const markup = renderToStaticMarkup(<WorkflowWorkspace overview={{ ...overview, automations: [], listStatus: { definitions: "ready", automations: "failed", runs: "ready" } }} initialSection="automations" />);
    expect(markup).toContain("Не удалось загрузить, повторим сами");
    expect(markup).not.toContain("Автоматизаций нет");
  });
});

describe("workflow API contract", () => {
  it.each([".", ".."])("keeps overview and graph when the selected workflow %s has no REST state path", async (name) => {
    const calls: string[] = [];
    const fetchImpl: typeof fetch = async (input) => {
      const path = String(input); calls.push(path);
      const responses: Record<string, unknown> = {
        "/api/workflows": { workflows: [{ name, source: "source", revision: 3, updated_at_ms: 1000 }] },
        "/api/workflow-automations": { automations: [{ automation_ref: "auto", workflow: name, enabled: true, revision: 7, trigger: { webhook: "changed" }, updated_at_ms: 1000 }] },
        "/api/workflow-runs": { runs: [{ id: "selected", state: "running", created_at_ms: 1000, updated_at_ms: 1000, metadata: { workflow: name } }, { id: "history", state: "completed", created_at_ms: 1000, updated_at_ms: 900, metadata: { workflow: "normal" } }] },
        "/api/workflow-runs/selected/graph": { graph: { nodes: [{ id: "phase", kind: "phase", status: "completed" }] } },
      };
      if (!(path in responses)) throw new Error("unexpected request: " + path);
      return new Response(JSON.stringify(responses[path]), { status: 200 });
    };
    const result = await createWorkflowClient(fetchImpl).list("selected");
    expect(result.definitions.map(item => item.name)).toEqual([name]);
    expect(result.automations.map(item => item.id)).toEqual(["auto"]);
    expect(result.executions.map(item => item.id)).toEqual(["history"]);
    expect(result.activeRuns[0]).toMatchObject({
      id: "selected", steps: [{ id: "phase", status: "completed" }], state: [],
      inspectionErrors: { state: "workflow_name_not_addressable", graph: undefined },
    });
    expect(calls).toEqual(["/api/workflows", "/api/workflow-automations", "/api/workflow-runs", "/api/workflow-runs/selected/graph"]);
  });

  it("offers cron activation without disabling an already enabled mixed automation", async () => {
    const fetchImpl: typeof fetch = async (input) => new Response(JSON.stringify(
      String(input) === "/api/workflow-automations"
        ? { automations: [{ automation_ref: "mixed", workflow: "review", enabled: true, revision: 11, trigger: { cron: "0 9 * * *", webhook: "changed" }, updated_at_ms: 1000, next_fire_at_ms: null }] }
        : String(input) === "/api/workflow-runs" ? { runs: [] } : { workflows: [] }), { status: 200 });
    const result = await createWorkflowClient(fetchImpl).list();
    const html = renderToStaticMarkup(<WorkflowWorkspace overview={result} initialSection="automations" />);
    expect(html).toContain(">Включить расписание</button>");
    expect(html).toContain('role="switch" aria-checked="true" aria-label="Выключить review"');
    expect(html).toContain("ревизия 11");
  });

  it("exposes workflow sections as native navigation buttons, not incomplete tabs", () => {
    const markup = renderToStaticMarkup(<WorkflowWorkspace overview={overview} initialSection="definitions" />);
    expect(markup).toContain('<nav class="tabs" aria-label="Разделы процессов">');
    expect(markup).not.toContain('role="tab');
    expect(markup).toContain('aria-current="page"');
    expect(markup.split("</nav>")[0].match(/<button type="button"/g)).toHaveLength(3);
  });
  it.each(["executions", "active"] as const)("offers inspection retry on %s", (section) => {
    const execution = { ...overview.activeRuns[0], inspectionErrors: { graph: "graph unavailable" } };
    const markup = renderToStaticMarkup(<WorkflowWorkspace overview={overview} initialSection={section} selectedExecution={execution} onRetryInspection={() => {}} />);
    expect(markup).toContain("Повторить инспекцию");
  });
  it("shows run hydration progress and recoverable list errors instead of empty inspection", () => {
    const execution = overview.activeRuns[0];
    const loading = renderToStaticMarkup(<WorkflowInspection execution={{ ...execution, inspectionLoading: true }} />);
    expect(loading).toContain("Загружаю инспекцию");
    expect(loading).not.toContain("Сохранённых переменных нет");
    const failed = renderToStaticMarkup(<WorkflowInspection execution={{ ...execution, inspectionErrors: { list: "list unavailable" } }} onRetry={() => {}} />);
    expect(failed).toContain("list unavailable");
    expect(failed).toContain("Повторить инспекцию");
    expect(failed).not.toContain("Сохранённых переменных нет");
  });
  it("keeps the editable definition when its graph is unavailable", async () => {
    const fetchImpl: typeof fetch = async (input) => String(input).endsWith("/graph")
      ? new Response(JSON.stringify({ error: "graph unavailable" }), { status: 503 })
      : new Response(JSON.stringify({ workflow: { name: "review", source: "source", revision: 1, updated_at_ms: 1000 } }));
    expect(await createWorkflowClient(fetchImpl).getDefinition("review")).toMatchObject({ source: "source", graphError: "graph unavailable" });
  });
  it("does not combine definition source with a graph from another revision", async () => {
    const fetchImpl: typeof fetch = async (input) => new Response(JSON.stringify(String(input).endsWith("/graph")
      ? { graph: { revision: 2, nodes: [{ id: "new", kind: "phase" }] } }
      : { workflow: { name: "review", source: "old", revision: 1, updated_at_ms: 1000 } }));
    expect((await createWorkflowClient(fetchImpl).getDefinition("review")).graph).toBeUndefined();
  });

  it("recognizes a resource trigger from the backend without inventing subscription status", async () => {
    const fetchImpl: typeof fetch = async (input) => new Response(JSON.stringify(String(input) === "/api/workflow-automations"
      ? { automations: [{ automation_ref: "a", workflow: "review", enabled: true, revision: 1, updated_at_ms: 1000, trigger: { resource: { target: "server", uri: "herder://sessions", internalCursor: "opaque", linkedRun: { id: "run", status: "running", nativeId: "internal" } } } }] }
      : String(input) === "/api/workflows" ? { workflows: [] } : { runs: [] }));
    const result = await createWorkflowClient(fetchImpl).list();
    expect(result.automations[0].trigger).toMatchObject({ kind: "resource", label: "herder://sessions" });
    expect(JSON.stringify(result.automations[0].trigger)).not.toMatch(/internalCursor|nativeId/);
    expect(renderToStaticMarkup(<WorkflowWorkspace overview={result} />)).not.toContain("undefined");
  });
  it("disables saving an orphaned draft after deletion", () => {
    const markup = renderToStaticMarkup(<WorkflowWorkspace overview={overview} initialSection="definitions" draftName="deleted" draftSource="old" />);
    expect(markup).not.toContain(">Сохранить</button>");
  });
  it.each(["graph", "state"])("keeps overview and the other inspection data when %s fails", async (failed) => {
    const fetchImpl: typeof fetch = async (input) => {
      const path = String(input);
      if (path.endsWith(`/${failed}`)) return new Response(JSON.stringify({ error: "unavailable" }), { status: 503 });
      const payload = path === "/api/workflows" ? { workflows: [{ name: "review", revision: 1, updated_at_ms: 1000 }] }
        : path === "/api/workflow-automations" ? { automations: [] }
        : path === "/api/workflow-runs" ? { runs: [{ id: "run", state: "running", created_at_ms: 1000, updated_at_ms: 1000, metadata: { workflow: "review" } }] }
        : path.endsWith("/graph") ? { graph: { nodes: [{ id: "step", kind: "phase" }] } }
        : { state: [{ key: "count", value: 1, secret: false, redacted: false, revision: 1, last_writer_at_ms: 1000 }] };
      return new Response(JSON.stringify(payload));
    };
    const result = await createWorkflowClient(fetchImpl).list();
    expect(result.definitions).toHaveLength(1);
    const run = result.activeRuns[0];
    expect(run.steps).toHaveLength(failed === "graph" ? 0 : 1);
    expect(run.state).toHaveLength(failed === "state" ? 0 : 1);
    expect(renderToStaticMarkup(<WorkflowInspection execution={run} />)).toContain("unavailable");
  });
  it("adapts runtime overview, graphs and redacted state without inventing session links", async () => {
    const fetchImpl: typeof fetch = async (input) => {
      const path = String(input);
      const payload: Record<string, unknown> = {
        "/api/workflows": { workflows: [{ name: "review", revision: 3, updated_at_ms: 1000 }] },
        "/api/workflow-automations": { automations: [{ automation_ref: "auto", workflow: "review", revision: 2, enabled: true, trigger: { cron: "0 9 * * *", webhook: null }, updated_at_ms: 1000 }] },
        "/api/workflow-runs": { runs: [{ id: "run", state: "running", created_at_ms: 1000, updated_at_ms: 2000, metadata: { workflow: "review" } }] },
        "/api/workflow-runs/run/graph": { graph: { kind: "execution", nodes: [{ id: "call:1", kind: "agent", status: "completed", session_ref: "opaque", native_session_id: "native" }, { id: "call:2", kind: "agent.ask", status: "completed", session_ref: "ref", session: { label: "codex/thread:7", url: "/#/session/codex%3Athread%3A7" } }], edges: [], inspection_only: true } },
        "/api/workflows/review/state": { state: [{ key: "secret", value: "never-show", secret: true, redacted: true, revision: 4, last_writer_run: "run", last_writer_at_ms: 2000 }, { key: "count", value: { count: 3 }, secret: false, redacted: false, revision: 1, last_writer_at_ms: 2000 }] },
      };
      return new Response(JSON.stringify(payload[path] ?? {}), { status: 200 });
    };
    const result = await createWorkflowClient(fetchImpl).list();
    expect(result.definitions[0]).toMatchObject({ name: "review", revision: 3 });
    expect(result.automations[0]).toMatchObject({ id: "auto", workflowName: "review", trigger: { kind: "cron", label: "0 9 * * *" } });
    expect(result.executions).toHaveLength(0);
    expect(result.activeRuns[0]).toMatchObject({ id: "run", workflowName: "review", status: "running", steps: [{ id: "call:1" }, { id: "call:2", session: { url: "/#/session/codex%3Athread%3A7" } }], state: [{ key: "secret", redactedValue: "••••••••" }, { key: "count", redactedValue: '{"count":3}' }] });
    const html = renderToStaticMarkup(<WorkflowInspection execution={result.activeRuns[0]} />);
    expect(html).toContain('&quot;count&quot;:3');
    expect(html).not.toContain("never-show");
    expect(result.activeRuns[0].steps[0].session).toBeUndefined();
    expect(sessionKeyFromHash(new URL(result.activeRuns[0].steps[1].session!.url, "http://localhost").hash)).toBe("codex:thread:7");
  });
  it.each([
    ["sleep", "wait"], ["agent.ask", "agent"], ["agent", "agent"],
    ["trigger", "trigger"], ["phase", "phase"], ["branch", "branch"],
    ["wait", "wait"], ["retry", "retry"], ["receipt", "receipt"],
    ["code", "code"], ["http", "code"], ["other", "code"],
  ])("classifies runtime node %s as %s", async (kind, expected) => {
    const fetchImpl: typeof fetch = async (input) => {
      const path = String(input);
      const payload = path === "/api/workflow-runs"
        ? { runs: [{ id: "run", state: "waiting", created_at_ms: 1000, updated_at_ms: 1000 }] }
        : path.endsWith("/graph") ? { graph: { nodes: [{ id: "step", kind, status: "waiting" }] } }
        : path === "/api/workflow-automations" ? { automations: [] } : { workflows: [] };
      return new Response(JSON.stringify(payload));
    };
    const overview = await createWorkflowClient(fetchImpl).list("run");
    expect(overview.activeRuns[0].steps[0]).toMatchObject({ id: "step", kind: expected });
  });

  it.each([".", ".."])("refuses an unaddressable name %s before making a REST request", async (name) => {
    const calls: string[] = [];
    const fetchImpl: typeof fetch = async (input) => {
      calls.push(String(input));
      return new Response(JSON.stringify({ workflow: { name, source: "source", revision: 1, updated_at_ms: 1000 } }));
    };
    const client = createWorkflowClient(fetchImpl);
    await expect(client.createDefinition({ name, source: "source" })).rejects.toThrow("workflow_name_not_addressable");
    await expect(client.updateDefinition(name, { source: "source", expectedRevision: 1 })).rejects.toThrow("workflow_name_not_addressable");
    expect(calls).toEqual([]);
  });

  it("uses the backend definition graph rather than guessing calls in strings", async () => {
    const fetchImpl: typeof fetch = async (input) => new Response(JSON.stringify(String(input).endsWith("/graph")
      ? { graph: { revision: 1, nodes: [{ id: "code", kind: "code", label: "TypeScript code" }, ...["agent", "ask", "phase", "wait", "sleep", "retry", "fallback", "branch", "deliver", "callback", "mcp", "http", "browser", "git", "herder", "log", "now", "review", "other"].map((operation) => ({ id: operation, kind: "operation", operation }))] } }
      : { workflow: { name: "review", source: "const x = 'ask()'", revision: 1, updated_at_ms: 1000 } }), { status: 200 });
    const result = await createWorkflowClient(fetchImpl).getDefinition("review");
    expect(result.graph?.map((node) => node.kind)).toEqual(["code", "agent", "agent", "phase", "wait", "wait", "retry", "branch", "branch", "receipt", "receipt", "receipt", "code", "code", "code", "code", "code", "code", "code", "code"]);
  });
  it("hydrates only the selected run while refreshing summaries", async () => {
    const calls: string[] = [];
    const fetchImpl: typeof fetch = async (input) => {
      const path = String(input); calls.push(path);
      const payload = path === "/api/workflows" ? { workflows: [] } : path === "/api/workflow-automations" ? { automations: [] } : path === "/api/workflow-runs" ? { runs: ["one", "two"].map((id) => ({ id, state: "running", created_at_ms: 1000, updated_at_ms: 1000, metadata: { workflow: "review" } })) } : path.endsWith("/graph") ? { graph: { nodes: [] } } : { state: [] };
      return new Response(JSON.stringify(payload));
    };
    await createWorkflowClient(fetchImpl).list("two");
    expect(calls.filter((path) => path.endsWith("/graph"))).toEqual(["/api/workflow-runs/two/graph"]);
  });
  it("hydrates an active run before history on initial load", async () => {
    const calls: string[] = [];
    const fetchImpl: typeof fetch = async (input) => {
      const path = String(input); calls.push(path);
      const payload = path === "/api/workflows" ? { workflows: [] } : path === "/api/workflow-automations" ? { automations: [] } : path === "/api/workflow-runs" ? { runs: [{ id: "history", state: "completed", created_at_ms: 1000, updated_at_ms: 2000 }, { id: "active", state: "waiting", created_at_ms: 1000, updated_at_ms: 1000 }] } : { graph: { nodes: [] } };
      return new Response(JSON.stringify(payload));
    };
    await createWorkflowClient(fetchImpl).list();
    expect(calls.filter((path) => path.endsWith("/graph"))).toEqual(["/api/workflow-runs/active/graph"]);
  });
  it("finds an old waiting run behind a full page of completed runs", async () => {
    const active = { id: "old", state: "waiting", created_at_ms: 1000, updated_at_ms: 1000 };
    const history = Array.from({ length: 100 }, (_, i) => ({ id: `closed-${i}`, state: "completed", created_at_ms: 2000, updated_at_ms: 2000 + i }));
    const fetchImpl: typeof fetch = async (input) => {
      const path = String(input);
      const payload = path === "/api/workflows" ? { workflows: [] }
        : path === "/api/workflow-automations" ? { automations: [] }
        : path === "/api/workflow-runs" ? { runs: history }
        : path.includes("state=") ? { runs: path.includes("state=waiting") ? [active] : [] }
        : { graph: { nodes: [{ id: "waiting", kind: "sleep" }] } };
      return new Response(JSON.stringify(payload));
    };
    const result = await createWorkflowClient(fetchImpl).list();
    expect(result.executions).toHaveLength(100);
    expect(result.activeRuns).toMatchObject([{ id: "old", steps: [{ id: "waiting" }] }]);
  });
  it("reports the accepted POST receipt before a failed detail read and never issues a second POST", async () => {
    const calls:string[]=[], receipts:unknown[]=[];
    const fetchImpl:typeof fetch=async(input,init)=>{
      const path=String(input);calls.push(`${init?.method??"GET"} ${path}`);
      if(init?.method==="POST")return new Response(JSON.stringify({run_id:"accepted",status:"queued"}));
      expect(receipts).toEqual([{run_id:"accepted",status:"queued"}]);
      return new Response(JSON.stringify({error:"detail unavailable"}),{status:503});
    };
    await expect(createWorkflowClient(fetchImpl).run("review",{},"same-key",receipt=>receipts.push(receipt))).rejects.toThrow("detail unavailable");
    expect(receipts).toEqual([{run_id:"accepted",status:"queued"}]);
    expect(calls).toEqual(["POST /api/workflows/review/runs","GET /api/workflow-runs/accepted"]);
  });
  it.each([{run_id:"",status:"queued"},{run_id:"run",status:"garbage"}])("does not acknowledge a malformed start receipt %j",async(payload)=>{
    let calls=0;const receipts:unknown[]=[];
    const fetchImpl:typeof fetch=async()=>{calls++;return new Response(JSON.stringify(payload));};
    await expect(createWorkflowClient(fetchImpl).run("review",{},"same-key",receipt=>receipts.push(receipt))).rejects.toThrow();
    expect(receipts).toEqual([]);expect(calls).toBe(1);
  });
  it("uses exact REST request shapes for definition CRUD, automation toggles, and manual runs", async () => {
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    const fetchImpl: typeof fetch = async (input, init) => {
      calls.push({ url: String(input), init });
      const workflow = { name: definition.name, source: definition.source, revision: 4, updated_at_ms: 1000 };
      const automation = { automation_ref: "automation-review", workflow: "review-release", trigger: { cron: "daily" }, revision: 2, updated_at_ms: 1000, enabled: true, diagnostic: "invalid cron" };
      return new Response(JSON.stringify({ workflows: [], automations: [], runs: [], workflow, automation, graph: { nodes: [] }, run_id: "run", status: "queued", run: { id: "run", state: "queued", metadata: { workflow: "review-release" }, created_at_ms: 1000 } }), { status: 200, headers: { "content-type": "application/json" } });
    };
    const client = createWorkflowClient(fetchImpl);

    await client.list();
    await client.getDefinition("review/release");
    await client.createDefinition({ name: "review-release", source: "phase('Review')" });
    await client.updateDefinition("review-release", { source: "phase('Ship')", expectedRevision: 4 });
    expect(await client.deleteDefinition("review-release", 4)).toMatchObject({name:"review-release",revision:4});
    expect((await client.setAutomationEnabled("automation-review", { enabled: true, expectedRevision: 2 })).diagnostic).toBe("invalid cron");
    await client.run("review-release", { branch: "main" }, "attempt-1");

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
      { url: "/api/workflows/review-release/runs", method: "POST", body: JSON.stringify({ args: { branch: "main" }, requestKey: "attempt-1" }) },
      { url: "/api/workflow-runs/run", method: "GET", body: undefined },
    ]);
  });
});

describe("confirmed workflow write projection", () => {
  it("verifies exact saved, removed and automation receipts without replacing unrelated state", async () => {
    const {matchesWorkflowSave, matchesWorkflowDelete, matchesWorkflowAutomation, projectWorkflowWrite}=await import("../src/web-ui/workflow-screen.js");
    const saved={...definition,source:"new source",revision:5};
    expect(matchesWorkflowSave(saved,definition.name,"new source",definition)).toBe(true);
    expect(matchesWorkflowSave(definition,definition.name,definition.source,definition)).toBe(true);
    expect(matchesWorkflowSave({...saved,name:"recreated",revision:8},"recreated","new source")).toBe(true);
    for(const wrong of [{...saved,name:"foreign"},{...saved,source:"foreign"},{...saved,revision:4},{...saved,revision:0}])expect(matchesWorkflowSave(wrong,definition.name,"new source",definition)).toBe(false);
    expect(matchesWorkflowDelete(definition,definition)).toBe(true);
    expect(matchesWorkflowDelete({...definition,revision:5},definition)).toBe(false);
    expect(matchesWorkflowDelete({...definition,name:"other"},definition)).toBe(false);
    const automation=overview.automations[0], updated={...automation,enabled:true,revision:automation.revision+1};
    expect(matchesWorkflowAutomation(updated,automation,true)).toBe(true);
    for(const wrong of [{...updated,id:"other"},{...updated,workflowName:"foreign"},{...updated,revision:automation.revision},{...updated,enabled:false}])expect(matchesWorkflowAutomation(wrong,automation,true)).toBe(false);
    const other={...definition,name:"other"}, base={...overview,definitions:[...overview.definitions,other]};
    const withSaved=projectWorkflowWrite(base,{kind:"saved",value:saved});expect(withSaved.definitions.map(row=>[row.name,row.revision])).toEqual([["other",4],[definition.name,5]]);
    const created=projectWorkflowWrite(withSaved,{kind:"saved",value:{...saved,name:"another",revision:8}});expect(created.definitions.map(row=>row.name)).toEqual(["another","other",definition.name]);
    const toggled=projectWorkflowWrite(base,{kind:"automation",value:updated});expect(toggled.automations).toEqual([updated,overview.automations[1]]);
    const removed=projectWorkflowWrite(base,{kind:"deleted",value:definition});expect(removed.definitions).toEqual([other]);expect(removed.automations).toEqual([]);expect(removed.activeRuns).toBe(base.activeRuns);
    expect(projectWorkflowWrite(withSaved,{kind:"deleted",value:definition})).toEqual(withSaved);
  });
});

describe("workflow code and inspection", () => {
  it("recognizes declared runtime operations and keeps arbitrary TypeScript as a generic code step", () => {
    expect(inspectWorkflowSource(definition.source).map((step) => step.kind)).toEqual(["phase", "agent", "code"]);
  });

  it("keeps TypeScript as the only editor and separates definitions, automations, executions, and active runs", () => {
    const html = renderToStaticMarkup(<WorkflowWorkspace overview={overview} definition={definition} />);
    expect(html).not.toContain("TypeScript — единственный редактор");
    expect(html).not.toContain('aria-label="Код workflow на TypeScript"');
    expect(html).toContain("Сценарии");
    expect(html).toContain("Запускаются сами");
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
    expect(source).toContain('role="status"');
    expect(source).toContain('role="alert"');
    expect(source).toContain('readOverview(selectedExecution?.id)');
    expect(source).toContain('next=await client.list(id)');
    expect(source).toContain('clearInterval(timer)');
    expect(source).toContain('await client.getDefinition(saved.name)');
    expect(source).toContain('selectionVersion.current += 1');
    expect(source).toContain('setDraftName(""); setDraftSource("")');
    const refresh = source.slice(source.indexOf('const timer = window.setInterval'), source.indexOf('const operate ='));
    expect(refresh).not.toContain('setDraftSource');
    expect(refresh).not.toContain('setDefinition');
    expect(renderToStaticMarkup(<WorkflowWorkspace overview={{ ...overview, definitions: [] }} initialSection="definitions" />)).toContain("Сценариев не найдено");
    expect(css).toContain("@media (max-width: 720px)");
    expect(css).toContain("grid-template-columns: 1fr");
    expect(css).toContain(":focus-visible");
    expect(css).toContain("prefers-reduced-motion: reduce");
  });
});

describe("workflow first-screen layout", () => {
  it("uses a compact picker and puts the declared diagram ahead of code and run details", () => {
    const html = renderToStaticMarkup(<WorkflowWorkspace overview={overview} definition={definition} initialSection="definitions" selectedExecution={overview.executions[0]} />);
    expect(html).toContain('<select');
    expect(html.indexOf('<summary>Подробности')).toBeGreaterThan(html.indexOf('Шаги'));
    expect(html.indexOf('<select')).toBeGreaterThan(html.indexOf('<summary>Подробности'));
    expect(html.indexOf('aria-label="Схема workflow"')).toBeGreaterThan(0);
    expect(html.indexOf('aria-label="Схема workflow"')).toBeLessThan(html.indexOf('aria-label="Код workflow на TypeScript"'));
    expect(html.indexOf('Трасса и состояние запуска')).toBeGreaterThan(html.indexOf('aria-label="Код workflow на TypeScript"'));
    expect(html).not.toContain('placeholder="review-release"');
  });
});


describe("workflow cancellation receipts", () => {
  const current = {...overview.activeRuns[0], updatedAtMs:1000};
  it("offers cancellation only for actual active cancellable states and addressable exact runs", () => {
    for (const status of ["queued","running","waiting","cancelling","completed","failed","cancelled","interrupted"] as const)
      expect(cancellableWorkflowRun({...current,status})).toBe(["queued","running","waiting"].includes(status));
    expect(cancellableWorkflowRun({...current,id:".."})).toBe(false);
    expect(cancellableWorkflowRun({...current,workflowName:""})).toBe(false);
  });
  it("keeps exact accepted receipt over stale reads, without replacing another run or a newer terminal observation", () => {
    const receipt = {...current,status:"cancelling" as const,updatedAtMs:2000};
    const facts=new Map([[current.id,{kind:"accepted" as const,receipt}]]);
    expect(projectWorkflowCancel(current,facts)).toMatchObject({status:"cancelling",updatedAtMs:2000});
    const other={...current,id:"other"},foreign={...current,workflowName:"other"};
    expect(projectWorkflowCancel(other,facts)).toBe(other);
    expect(projectWorkflowCancel(foreign,facts)).toBe(foreign);
    const terminal={...current,status:"cancelled" as const,updatedAtMs:2000};
    const read={...overview,activeRuns:[],executions:[terminal]};
    expect(projectWorkflowCancel(terminal,facts).status).toBe("cancelling");
    expect(settleWorkflowCancels(facts,new Map(),read)).toBe(facts);
    const settled=settleWorkflowCancels(facts,facts,read);
    expect(projectWorkflowCancel(current,settled).status).toBe("cancelled");
    const unknown=new Map([[current.id,{kind:"unknown" as const,original:current,message:"unknown"}]]);
    expect(settleWorkflowCancels(unknown,unknown,{...read,executions:[{...terminal,updatedAtMs:999}]})).toBe(unknown);
    expect(settleWorkflowCancels(unknown,unknown,read).get(current.id)).toMatchObject({kind:"accepted",receipt:terminal});
  });
});

it("shows the newest runs before the slow lists of unfinished ones, and a refresh drops nothing", async () => {
  const run = (id: string, state: string) => ({ id, state, created_at_ms: 1, updated_at_ms: 1, metadata: {} });
  const newest = Array.from({ length: 100 }, (_, n) => run(`new-${n}`, "completed"));
  let release = () => {}; const slow = new Promise<void>(done => { release = done; });
  const client = createWorkflowClient((async (path: string) => {
    if (path.includes("state=")) await slow;
    return Response.json({ workflows: [], automations: [], state: [], graph: { nodes: [] },
      runs: path.includes("state=waiting") ? [run("old", "waiting")] : path.includes("state=") ? [] : newest });
  }) as typeof fetch);
  const counts = () => { const seen: string[] = []; return { seen, note: (o: { listStatus?: { runs: string }; executions: unknown[]; activeRuns: unknown[] }) => { if (o.listStatus?.runs === "ready") seen.push(`${o.executions.length}+${o.activeRuns.length}`); } }; };
  const first = counts(), second = counts();
  const loading = client.list(undefined, first.note);
  await vi.waitFor(() => expect(first.seen).toContain("100+0"));
  release(); await loading;
  expect(first.seen.at(-1)).toBe("100+1");
  await client.list(undefined, second.note);
  expect(new Set(second.seen)).toEqual(new Set(["100+1"]));
});
