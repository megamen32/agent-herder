// The real cabinet bundle, with a network-isolated owner speaking the discovery
// and queue protocols. Both cases use the same previously unknown adapter name.
import assert from "node:assert/strict";
import fs from "node:fs/promises";
import path from "node:path";

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright-core");
const root = path.resolve(process.env.BUILD_DIR || "dist/web-static");
const origin = "https://herder-controls-fixture.test";
const hostId = "fixture-host", harness = "fixture-adapter-v2", sessionId = "fixture-session";
const session = { id: sessionId, hostId, harness, title: "Declaration fixture", cwd: "/fixture", status: "idle", messageCount: 0 };
const api = `/api/sessions/${harness}/${sessionId}`;
const browser = await chromium.launch({ executablePath: process.env.HERDER_FIXTURE_CHROMIUM });
try {
  const screenshots = process.env.HERDER_FIXTURE_SCREENSHOTS;
  if (screenshots) await fs.mkdir(screenshots, {recursive: true});
  for (const [queueProcessing, serviceTier] of [[true, false], [false, true]]) {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    const unexpected = [], queueReads = [], tierReads = [];
    let discovery = false;
    try {
      await page.route("**/*", async (route) => {
        const url = new URL(route.request().url()), method = route.request().method();
        if (url.origin !== origin || method !== "GET") {
          unexpected.push(`${method} ${url}`);
          return route.abort();
        }
        if (url.pathname === "/") {
          return route.fulfill({ contentType: "text/html", body: await fs.readFile(path.join(root, "index.html")) });
        }
        if (url.pathname.startsWith("/assets/")) return route.fulfill({ path: path.join(root, url.pathname) });
        if (url.pathname === "/api/adapters") {
          discovery = true;
          return route.fulfill({ json: { adapters: [{ id: harness, active: true, ready: true,
            capabilities: { queueProcessing, serviceTier, composerGoal: false, modelSwitch: false } }] } });
        }
        if (url.pathname === `${api}/queue-processing`) {
          queueReads.push(url.searchParams.get("hostId"));
          return route.fulfill({ json: { target: { hostId, harness, sessionId }, canResume: true, humanStopHeld: false,
            state: { autoDrain: false, baseRevision: 7, pendingCount: 1, oldestQueueItemId: "head",
              loaded: true, capability: "setAutoDrain", nativeState: "idle" } } });
        }
        if (url.pathname === `${api}/service-tier`) {
          tierReads.push(url.searchParams.get("hostId"));
          return route.fulfill({ json: { sessionId, scope: "session", canSet: true,
            serviceTier: "normal", appliesTo: "subsequent-turns" } });
        }
        if (url.pathname.startsWith(api) && url.pathname.endsWith("/details")) {
          return route.fulfill({ json: { session, messages: [], history: { complete: true } } });
        }
        if (url.pathname === "/api/fleet/hosts") {
          return route.fulfill({ json: { hosts: [], defaultHostId: hostId, scopeKey: "fixture" } });
        }
        return route.fulfill({ json: { sessions: [session], total: 1, messages: [], hosts: [], items: [],
          adapters: [], jobs: [], projects: [], requests: [], choices: [] } });
      });
      await page.goto(`${origin}/#/session/${encodeURIComponent(`${harness}:${sessionId}`)}`);
      await page.locator("form.composer textarea").waitFor();
      const resume = page.getByRole("button", { name: "Возобновить обработку очереди" });
      if (queueProcessing) {
        await resume.waitFor();
        assert.equal(await resume.isEnabled(), true);
        assert.ok(queueReads.length && queueReads.every((host) => host === hostId));
      } else {
        const add = page.getByRole("button", { name: "Добавить", exact: true });
        await add.click();
        await page.getByRole("menuitem", { name: /Незавершённая работа/ }).waitFor();
        assert.equal(await page.getByRole("menuitem", { name: /^Цель/ }).count(), 0);
        assert.equal(await resume.count(), 0);
        assert.deepEqual(queueReads, []);
      }
      assert.equal(discovery, true);
      const tier = page.locator(".service-tier-control");
      if (serviceTier) {
        await tier.waitFor();
        await tier.getByLabel("Выбрать режим ответа").click();
        assert.equal(await tier.getByRole("button", { name: "Быстро", exact: true }).isEnabled(), true);
        assert.ok(tierReads.length && tierReads.every((host) => host === hostId));
      } else {
        assert.equal(await tier.count(), 0);
        assert.deepEqual(tierReads, []);
      }
      assert.deepEqual(unexpected, []);
      if (screenshots) await page.screenshot({path: path.join(screenshots, queueProcessing ? "queue.png" : "response-mode.png")});
      console.log(`${harness}: queue button=${await resume.count()}, response-mode control=${await tier.count()}`);
    } finally {
      await page.context().close();
    }
  }
} finally {
  await browser.close();
}
