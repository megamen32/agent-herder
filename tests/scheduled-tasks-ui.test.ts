import { describe, expect, it } from "vitest";
import { scheduledTaskName, visibleScheduledHistory } from "../src/web-ui/scheduled-tasks.js";

describe("scheduled task labels", () => {
  it("shows a named chat, then falls back to the task description", () => {
    const task = { sessionTitle: " Отчёт за неделю ", message: " Продолжить сверку ", state: "waiting" };
    expect(scheduledTaskName(task)).toBe("Отчёт за неделю");
    expect(scheduledTaskName({ ...task, sessionTitle: "  " })).toBe("Продолжить сверку");
  });

  it("uses the task's action when its message is empty", () => {
    expect(scheduledTaskName({ sessionTitle: null, message: "  " })).toBe("Продолжить задачу");
  });

  it("keeps the ten most recently completed scheduled tasks", () => {
    const tasks = Array.from({ length: 12 }, (_, index) => ({
      id: String(index), state: "resumed", createdAt: new Date(index * 1000).toISOString(), lastWakeAt: null,
    }));
    expect(visibleScheduledHistory(tasks).map((task) => task.id)).toEqual(["11", "10", "9", "8", "7", "6", "5", "4", "3", "2"]);
    expect(visibleScheduledHistory(tasks, true)).toHaveLength(12);
  });
});
