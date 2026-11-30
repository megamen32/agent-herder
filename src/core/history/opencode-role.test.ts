import { expect, it } from "vitest";
import { openCodeRole } from "./opencode-role.js";

it.each([
  ["synthetic", "system", "system", true],
  ["idle", "system", "system", true],
  ["system", "system", "system", true],
  ["agent-switched", "system", "system", true],
  ["model-switched", "system", "system", true],
  ["tool", "tool", "tool", true],
  ["assistant", "assistant", "assistant", true],
  ["user", "unknown", "user", true],
  ["future-frame", "unknown", "system", false],
  [undefined, "unknown", "system", false],
  [42, "unknown", "system", false],
])("projects native role %s", (role, kind, displayRole, known) => {
  expect(openCodeRole(role)).toEqual({kind, displayRole, known});
});
