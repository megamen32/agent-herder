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
