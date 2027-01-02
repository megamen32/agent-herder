import { describe, expect, it } from "vitest";
import * as React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createWorkflowClient, executionFromGraph, type WorkflowStep } from "../src/web-ui/workflow-api.js";
import { workflowChatCommand } from "../src/web-ui/workflow-chat.js";
import { clipLabel, FLOW, flowNodes, layoutFlow, WorkflowInspection } from "../src/web-ui/workflow-screen.js";

const step = (id: string, status: WorkflowStep["status"], kind: WorkflowStep["kind"] = "agent"): WorkflowStep => ({ id, kind, label: id, status });

describe("workflow flow graph", () => {
  it("clips long labels and keeps short ones", () => {
    expect(clipLabel("short")).toBe("short");
    expect(clipLabel("x".repeat(40), 10)).toBe(`${"x".repeat(9)}…`);
  });

  it.each([
    { name: "declared flow drops the opaque code node", steps: [step("code", "unknown", "code"), step("a", "unknown")], run: undefined, ids: ["flow:start", "a", "flow:end"], current: undefined, end: "unknown" },
    { name: "declared flow keeps a lone code node", steps: [step("code", "unknown", "code")], run: undefined, ids: ["flow:start", "code", "flow:end"], current: undefined, end: "unknown" },
    { name: "running run marks the first unfinished step", steps: [step("a", "completed"), step("b", "pending"), step("c", "pending")], run: "running" as const, ids: ["flow:start", "a", "b", "c", "flow:end"], current: "b", end: "pending" },
    { name: "active run with all calls done does not invent a current step", steps: [step("a", "completed")], run: "waiting" as const, ids: ["flow:start", "a", "flow:end"], current: undefined, end: "pending" },
    { name: "finished run has no current step", steps: [step("a", "completed")], run: "completed" as const, ids: ["flow:start", "a", "flow:end"], current: undefined, end: "completed" },
    { name: "run trace leaves events to the list view", steps: [step("call:0", "completed"), { ...step("event-0", "unknown", "code"), label: "log" }, { ...step("event-1", "unknown", "phase"), label: "phase" }], run: "completed" as const, ids: ["flow:start", "call:0", "flow:end"], current: undefined, end: "completed" },
    { name: "cancelled run ends as failed", steps: [], run: "cancelled" as const, ids: ["flow:start", "flow:end"], current: undefined, end: "failed" },
  ])("$name", ({ steps, run, ids, current, end }) => {
    const nodes = flowNodes(steps, run);
    expect(nodes.map((node) => node.id)).toEqual(ids);
    expect(nodes.find((node) => node.current)?.id).toBe(current);
    expect(nodes.at(-1)?.status).toBe(end);
  });

  it("lays nodes out top to bottom and marks finished edges", () => {
    const layout = layoutFlow(flowNodes([step("a", "completed"), step("b", "running")], "running"));
    expect(layout.nodes.map((node) => node.y)).toEqual([0, 1, 2, 3].map((index) => FLOW.pad + index * (FLOW.height + FLOW.gap)));
    expect(layout.edges.map((edge) => [edge.from, edge.to, edge.done])).toEqual([["flow:start", "a", true], ["a", "b", true], ["b", "flow:end", false]]);
    expect(layout.height).toBe(FLOW.pad * 2 + 4 * FLOW.height + 3 * FLOW.gap);
    expect(layoutFlow([]).edges).toEqual([]);
  });

  it("renders an SVG graph with the current step and session links", () => {
    const html = renderToStaticMarkup(<WorkflowInspection execution={{ id: "r", workflowName: "w", status: "running", trigger: "t", startedAt: "", state: [], steps: [{ ...step("call:1", "running"), session: { label: "s", url: "/#/session/x" } }] }} />);
    expect(html).toContain("<svg");
    expect(html).toContain("workflow-flow-current");
    expect(html).toContain('href="/#/session/x"');
  });
});

it("shows the running step and all child sessions from a single graph read", async () => {
  const calls: string[] = [];
  const client = createWorkflowClient(async (input) => {
    calls.push(String(input));
    return Response.json({ graph: {
      run_id: "run-1", workflow: "review", status: "waiting",
      nodes: [{ id: "call:0", kind: "phase", status: "completed" }, { id: "call:1", kind: "agent.ask", status: "pending" }],
      child_sessions: [
        { session_ref: "session:early", session: { label: "codex/thread-early", url: "/#/session/codex%3Athread-early" } },
        { session_ref: "session:remote", session: { label: "opencode/thread-remote", url: "/#/session/session%3Aremote" } },
      ],
    } });
  });
  const command = workflowChatCommand("/workflow run-1");
  expect(command).toEqual({ runId: "run-1" });
  const execution = await client.inspectRun(command!.runId!);
  const html = renderToStaticMarkup(<WorkflowInspection execution={execution} includeDeclared={false} />);
  expect(calls).toEqual(["/api/workflow-runs/run-1/graph"]);
  expect(html).toMatch(/workflow-flow-current[^>]*>.*?agent\.ask.*?сейчас/);
  expect(html).toContain("Текущий шаг: agent.ask");
  expect(html).toContain("Дочерние сессии (2)");
  expect(html).toContain('href="/#/session/codex%3Athread-early"');
  expect(html).toContain("opencode/thread-remote");
  expect(html).toContain("/#/session/session%3Aremote");
  expect(html).not.toContain(">session:remote<");
});

it.each([
  ["/workflow", {}],
  ["/workflow ..", {}],
  ["/workflow id extra", {}],
  ["/workflows", undefined],
  ["please explain /workflow id", undefined],
])("handles the local workflow command without consuming other messages: %s", (text, expected) => {
  expect(workflowChatCommand(text)).toEqual(expected);
});

it("decodes successive workflow graph events without a model response", () => {
  const snapshot = (status: string, operation: string, children: string[]) => ({ graph: {
    run_id: "r", workflow: "review", status,
    nodes: [{ id: "call:0", kind: operation, status: "pending" }],
    child_sessions: children.map(session_ref => ({ session_ref })),
  } });
  const first = executionFromGraph("r", snapshot("waiting", "sleep", []));
  const next = executionFromGraph("r", snapshot("running", "agent.ask", ["session:child"]));
  expect(flowNodes(first.steps, first.status).find(node => node.current)?.title).toBe("sleep");
  expect(flowNodes(next.steps, next.status).find(node => node.current)?.title).toBe("agent.ask");
  expect(next.childSessions?.map(child => child.reference)).toEqual(["session:child"]);
  expect(() => executionFromGraph("other", snapshot("waiting", "sleep", []))).toThrow();
});
