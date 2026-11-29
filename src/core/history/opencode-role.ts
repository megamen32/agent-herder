/** OpenCode v2 uses the message type for both conversation roles and control frames. */
export function openCodeRole(role: unknown) {
  switch (role) {
    case "user": return {kind: "unknown", displayRole: "user", known: true} as const;
    case "assistant": return {kind: "assistant", displayRole: "assistant", known: true} as const;
    case "tool": return {kind: "tool", displayRole: "tool", known: true} as const;
    case "synthetic":
    case "system":
    case "idle":
    case "model-switched":
    case "agent-switched":
      return {kind: "system", displayRole: "system", known: true} as const;
    default: return {kind: "unknown", displayRole: "system", known: false} as const;
  }
}
