/**
 * What the owner switched off on the site: accounts and harness instances
 * that stay where they are. The lists are the `off` section of
 * /api/harness-runtime (crates/herder/src/application/switched_off.rs);
 * nothing here talks to the server.
 */

/** The section with nothing switched off. */
export const noSwitchedOff = Object.freeze({ accounts: Object.freeze([]), instances: Object.freeze([]) });

const list = (off, key) => (Array.isArray(off?.[key]) ? off[key].filter(item => typeof item === "string") : []);

/** The section with one account or instance switched off, or on again. The other list is left as it was. */
export function toggled(off, kind, id) {
  const key = kind === "instance" ? "instances" : "accounts";
  const before = list(off, key);
  return {
    accounts: list(off, "accounts"),
    instances: list(off, "instances"),
    [key]: before.includes(id) ? before.filter(item => item !== id) : [...before, id],
  };
}

/** The name the site shows a switched-off account by: `claude:.claude-web` is the Claude profile `claude-web`; any other id is shown as it is. */
export const switchedName = id => (id.startsWith("claude:") ? `Claude (${id.slice("claude:".length).replace(/^\./u, "")})` : id);

/** The instances that take work, from the places of the models: each once, in order. */
export const routedInstances = places => [...new Set(Object.values(places ?? {}).map(place => place?.instance).filter(instance => typeof instance === "string" && instance !== ""))].sort();
