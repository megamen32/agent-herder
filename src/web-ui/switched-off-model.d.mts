/** The `off` section of /api/harness-runtime: accounts and instances switched off on the site, as crates/herder/src/application/switched_off.rs keeps them. */
export type SwitchedOff = { accounts: string[]; instances: string[] };
export type SwitchedKind = "account" | "instance";

export const noSwitchedOff: SwitchedOff;
export function toggled(off: SwitchedOff | null | undefined, kind: SwitchedKind, id: string): SwitchedOff;
export function switchedName(id: string): string;
export function routedInstances(places: Record<string, { instance?: string }> | null | undefined): string[];
