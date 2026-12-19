import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { fetchIntegratorTranscriptPage } from "../src/web-ui/fleet/RemoteSessionView.js";

// Pages produced by the Rust route (crates/herder-http/src/panel/transcript.rs,
// test contract_fixtures_match_what_the_route_returns) fed to the real UI reader.
const dir = join(import.meta.dirname, "fixtures/herder-http-transcript");
const pages = readdirSync(dir).filter(name => name.endsWith(".json")).sort();

describe("herder-http transcript route against the web UI history reader", () => {
  it("has fixtures", () => expect(pages.length).toBeGreaterThan(0));
  for (const name of pages) {
    it(`accepts ${name} as the latest page`, async () => {
      const body = JSON.parse(readFileSync(join(dir, name), "utf8"));
      const { hostId, harness, nativeSessionId } = body.transcript.scope;
      const fetcher = (async () => new Response(JSON.stringify(body), { status: 200 })) as typeof fetch;
      const page = await fetchIntegratorTranscriptPage({
        address: { hostId, harness, nativeSessionId }, expectedHostId: hostId, latest: true,
        fetcher,
      });
      expect(page.transcript.events).toHaveLength(body.transcript.events.length);
    });
  }
});
