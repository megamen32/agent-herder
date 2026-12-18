import type { WorkflowDefinition, WorkflowStep, WorkflowStepKind } from "./workflow-api.js";

const KNOWN_OPERATIONS: Array<[WorkflowStepKind, RegExp]> = [
  ["phase", /\bphase\s*\(/],
  ["agent", /\bagent\s*\(/],
  ["wait", /\b(?:wait|sleep)\s*\(/],
  ["retry", /\bretry\s*\(/],
  ["branch", /\b(?:if|switch|fallback)\b/],
  ["receipt", /\b(?:deliver|callback|mcp)\s*\(/],
];

const labelFor = (line: string, kind: WorkflowStepKind): string => {
  const literal = line.match(/(?:phase|agent|wait|sleep|retry|deliver|callback|mcp)\s*\(\s*["'`]([^"'`]+)["'`]/)?.[1];
  if (literal) return literal;
  if (kind === "code") return "TypeScript code";
  return line.trim().replace(/\s+/g, " ").slice(0, 100);
};

/** A deliberately shallow declaration view: runtime trace remains authoritative. */
export function inspectWorkflowSource(source: string): WorkflowStep[] {
  return source.split("\n")
    .map((line) => line.trim())
    .filter((line) => line && !line.startsWith("//") && line !== "{" && line !== "}")
    .map((line, index) => {
      const kind = KNOWN_OPERATIONS.find(([, pattern]) => pattern.test(line))?.[0] ?? "code";
      return {
        id: `declared-${index}`,
        kind,
        label: labelFor(line, kind),
        status: "unknown",
      } satisfies WorkflowStep;
    });
}

export function declaredSteps(definition?: WorkflowDefinition): WorkflowStep[] {
  return definition?.graph ?? (definition ? [{ id: "code", kind: "code", label: "TypeScript code", status: "unknown" }] : []);
}
