import type { WorkflowAutomation } from "./workflow-api.js";

export type WorkflowAutomationAction = "toggle" | "enableSchedule";

export function automationUpdate(
  automation: WorkflowAutomation,
  action: WorkflowAutomationAction,
): { enabled: boolean; expectedRevision: number } | undefined {
  if (action === "toggle") {
    return { enabled: !automation.enabled, expectedRevision: automation.revision };
  }
  if (automation.enabled && automation.trigger.kind === "cron" && automation.nextRunAt == null) {
    return { enabled: true, expectedRevision: automation.revision };
  }
  return undefined;
}

export function shouldRestoreSessionLink(page: string): boolean {
  return page === "chat";
}
export function scheduleFailure(automation: WorkflowAutomation, requestedEnabled: boolean): string | undefined {
  return requestedEnabled && automation.trigger.kind === "cron" && !automation.nextRunAt
    ? automation.diagnostic : undefined;
}
