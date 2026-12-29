import { describe, expect, it } from "vitest";
import { scheduledTaskName, visibleScheduledHistory } from "../src/web-ui/scheduled-tasks.js";

describe("scheduled task labels", () => {
  it("uses the task's action when its message is empty", () => {
    expect(scheduledTaskName({ message: "  ", state: "waiting" })).toBe("Продолжить задачу");
  });

  it("keeps only the ten most recently updated completed tasks", () => {
    const tasks = Array.from({ length: 12 }, (_, index) => ({
      id: String(index), state: "resumed", updatedAt: new Date(index * 1000).toISOString(),
    }));
    expect(visibleScheduledHistory(tasks).map((task) => task.id)).toEqual(["11", "10", "9", "8", "7", "6", "5", "4", "3", "2"]);
  });
});
