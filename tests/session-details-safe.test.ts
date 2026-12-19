import { describe, expect, it } from "vitest";
import { detailsHostId } from "../src/web-ui/session-metadata.js";

describe("detailsHostId", () => {
  it("returns the host of the session", () => {
    expect(detailsHostId({ session: { hostId: "h1" } })).toBe("h1");
  });
  it("does not throw when the details have no session", () => {
    expect(detailsHostId({})).toBeUndefined();
    expect(detailsHostId({ session: null })).toBeUndefined();
    expect(detailsHostId(undefined)).toBeUndefined();
    expect(detailsHostId(null)).toBeUndefined();
  });
});

import { nextListSettings } from "../src/web-ui/session-metadata.js";

describe("nextListSettings (list answer from the /api/sessions fallback has no `applied`)", () => {
  const current = { hostId: "h1", cwd: "/a", project: "p", harness: "codex", sort: "activity" };
  it("keeps the settings when the answer carries no applied filters", () => {
    expect(nextListSettings(current, {})).toBe(current);
    expect(nextListSettings(current, { applied: undefined })).toBe(current);
  });
  it("keeps the settings while the list is warming", () => {
    expect(nextListSettings(current, { warming: true, applied: { hostId: "h2", cwd: "", project: "", harness: "" } })).toBe(current);
  });
  it("adopts the applied filters", () => {
    expect(nextListSettings(current, { applied: { hostId: "h2", cwd: "/b", project: "", harness: "zcode" } }))
      .toEqual({ ...current, hostId: "h2", cwd: "/b", project: "", harness: "zcode" });
  });
  it("returns the same object when nothing changed", () => {
    expect(nextListSettings(current, { applied: { hostId: "h1", cwd: "/a", project: "p", harness: "codex" } })).toBe(current);
  });
});
