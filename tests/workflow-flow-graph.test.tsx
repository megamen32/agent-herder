import { describe, expect, it } from "vitest";
import * as React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { WorkflowStep } from "../src/web-ui/workflow-api.js";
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
    { name: "active run with all calls done waits at the end", steps: [step("a", "completed")], run: "waiting" as const, ids: ["flow:start", "a", "flow:end"], current: "flow:end", end: "pending" },
    { name: "finished run has no current step", steps: [step("a", "completed")], run: "completed" as const, ids: ["flow:start", "a", "flow:end"], current: undefined, end: "completed" },
    { name: "run trace hides log events but keeps other events", steps: [step("call:0", "completed"), { ...step("event-0", "unknown", "code"), label: "log" }, { ...step("event-1", "unknown", "phase"), label: "phase" }], run: "completed" as const, ids: ["flow:start", "call:0", "event-1", "flow:end"], current: undefined, end: "completed" },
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
