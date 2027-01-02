// Own Chromium with BezBrowser: writes in its side panel as a person would. node stand.mjs DIR URL MSG [MSG...]
import { chromium } from "/home/roomhacker/agents-projects/focus-group/node_modules/playwright-core/index.mjs";
import fs from "node:fs";
const [dir, url, ...msgs] = process.argv.slice(2), root = process.env.BEZBROWSER_STATE_ROOT || "/var/lib/bezbrowser/current";
const ext = `${dir}/ext`; for (const old of [ext, `${dir}/profile`]) fs.rmSync(old, { recursive: true, force: true });
fs.cpSync(fs.realpathSync(`${root}/current/extension`), ext, { recursive: true });
// Without its key the copy has an id of its own, so rules of this machine for the installed extension don't touch it.
const { key, update_url, ...manifest } = JSON.parse(fs.readFileSync(`${ext}/manifest.json`));
fs.writeFileSync(`${ext}/manifest.json`, JSON.stringify(manifest));
const cfg = JSON.parse(fs.readFileSync(`${root}/config/server.json`));
fs.writeFileSync(`${ext}/bootstrap.json`, JSON.stringify({ serverUrl: "ws://127.0.0.1:17865/bridge", deviceKey: cfg.deviceKey, browserLabel: "stand bezbrowser-chat", bootstrapRevision: "1" }), { mode: 0o600 });
const c = await chromium.launchPersistentContext(`${dir}/profile`, { executablePath: `/home/roomhacker/.cache/ms-playwright/chromium-1243/chrome-linux64/chrome`, headless: false,
  args: ["--headless=new", `--disable-extensions-except=${ext}`, `--load-extension=${ext}`], viewport: { width: 1280, height: 900 } });
const say = (...a) => console.log(new Date().toISOString().slice(11, 19), ...a);
try {
  const sw = c.serviceWorkers()[0] ?? await c.waitForEvent("serviceworker", { timeout: 30000 });
  const id = sw.url().split("/")[2], page = await c.newPage(); await page.goto(url, { waitUntil: "domcontentloaded" });
  const tabId = await sw.evaluate(async u => (await chrome.tabs.query({})).find(t => t.url === u)?.id, page.url());
  const panel = await c.newPage(); await panel.setViewportSize({ width: 420, height: 900 });
  await panel.goto(`chrome-extension://${id}/sidepanel.html?tabId=${tabId}`); await panel.waitForTimeout(4000);
  say("tab", tabId, "connection:", await panel.textContent("#connection"));
  const finished = () => sw.evaluate(async () => { const s = (await chrome.storage.local.get("bezbrowser.chat.v1"))["bezbrowser.chat.v1"]; return s?.queue.map(q => q.status) ?? []; });
  for (let i = 0; i < msgs.length; i++) {
    await panel.fill("#prompt", msgs[i]); await panel.click("#send"); const t0 = Date.now(); say("SENT", msgs[i]);
    for (;;) { await panel.waitForTimeout(1000); const s = await finished(); if (s.length > i && s.every(q => ["answered", "cancelled"].includes(q))) break; if (Date.now() - t0 > 420000) { say("TIMEOUT", s); break; } }
    const last = await sw.evaluate(async () => Object.values((await chrome.storage.local.get("bezbrowser.chat.v1"))["bezbrowser.chat.v1"].threads).flatMap(t => t.messages).filter(m => m.role === "assistant").at(-1)?.text);
    say(`ANSWER after ${Math.round((Date.now() - t0) / 1000)}s:`, last, "| page:", decodeURI(page.url()));
    await panel.waitForTimeout(1500); await panel.screenshot({ path: `${dir}/panel${i}.png` }); await page.screenshot({ path: `${dir}/page${i}.png` });
  }
} catch (e) { say("FAILED", String(e).slice(0, 600)); } finally { await c.close(); fs.rmSync(ext, { recursive: true, force: true }); say("END"); }
