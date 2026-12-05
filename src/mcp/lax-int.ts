import { z } from "zod";

// Legacy compatibility (TS runtime is frozen; Rust is the forward path).
// Consumer preserved: the installed TS runtime still serves session_info, and
// ZCode's MCP client rejects its integer inputs unless the schema accepts a
// decimal string. The Rust `session` tool has no digest view yet, so it does
// not replace this call. Remove together with the TS session tools.
//
// LLM clients send JSON numbers as strings ("limit": "40"). The advertised
// schema (the SDK renders io: "input", so the union shows) accepts both
// spellings; the parsed value is a real integer with the declared bounds.
export function laxInt(bounds: { min?: number; max?: number } = {}) {
  const integer = z
    .number()
    .int()
    .min(bounds.min ?? -Number.MAX_SAFE_INTEGER)
    .max(bounds.max ?? Number.MAX_SAFE_INTEGER);
  return z
    .union([integer, z.string().trim().regex(/^-?\d+$/)])
    .transform((value) => (typeof value === "string" ? Number(value) : value))
    .pipe(integer);
}
