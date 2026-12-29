// The hands of the focus-group workflow: one browser, a separate window per tester. A tester answers in
// text ("click e128"), this program does it and says what is on the screen now. Nothing reaches the site
// that could change data there, unless the run allows it. Started and stopped by focus-group.ts.
// Usage: node focus-group-browser.mjs '{"dir":"…","url":"https://…","allow":["POST ^/api/search$"]}'
import { existsSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";

const READS = ["GET", "HEAD", "OPTIONS"];
const LEAVES = /\/(log-?out|sign-?out)\b/i; // a read by its method that ends the shared sign-in
const LONGEST = 14000;

// Pure: may this request leave the browser? `allow` holds rules like "POST ^/api/search$" (method or *, path).
export function mayPass({ method, url }, allow = []) {
  const path = new URL(url).pathname;
  if (READS.includes(method) && !LEAVES.test(path)) return true;
  return allow.some(rule => {
    const at = rule.indexOf(" "), verb = rule.slice(0, at);
    return (verb === "*" || verb === method) && new RegExp(rule.slice(at + 1)).test(path);
  });
}

// Pure: testers stay on the product and on the pages that belong to it (the sign-in of the same domain).
export function atHome(url, home) {
  const { protocol, hostname } = new URL(url);
  if (!protocol.startsWith("http")) return protocol === "about:" || protocol === "blob:";
  const base = new URL(home).hostname, labels = base.split("."), suffix = labels.slice(-2).join(".");
  const own = /^[\d.]+$/.test(base) || ["co.uk", "org.uk", "ac.uk", "com.au", "net.au", "org.au", "co.nz", "com.br", "com.cn", "co.jp", "co.in"].includes(suffix)
    ? base : labels.slice(-2).join(".");
  return hostname === base || hostname === own || hostname.endsWith(`.${own}`);
}

// The first request of a new window comes before its frame exists, and request.frame() throws: it loads a whole page.
export function wholePage(request) {
  if (!request.isNavigationRequest()) return false;
  try { return !request.frame().parentFrame(); } catch { return true; }
}

// Pure: the page as text, short enough to read whole: a control is told once by its name, a long list by its
// first rows, and marks a tester has no use for are gone.
export function readable(snapshot, longest = LONGEST, rows = 12) {
  const out = [], seen = new Map(); // rows seen so far, by the depth of the list
  let named = Infinity, hidden = Infinity;
  const more = depth => { if (seen.get(depth) > rows) out.push(`${" ".repeat(depth)}… ${seen.get(depth) - rows} more rows like these`); seen.delete(depth); };
  for (const line of snapshot.replace(/ \[(cursor=pointer|active)\]/g, "").split("\n")) {
    const depth = line.search(/\S/), own = line.trim().replace(/^- '?/, "");
    if (depth < 0) continue;
    const row = own.startsWith("listitem") || own.startsWith("row");
    for (const list of [...seen.keys()].sort((a, b) => b - a)) if (depth < list || (depth === list && !row)) more(list);
    if (depth <= hidden) hidden = Infinity;
    if (depth <= named) named = Infinity;
    if (hidden < Infinity) continue;
    if (row) {
      seen.set(depth, (seen.get(depth) ?? 0) + 1);
      if (seen.get(depth) > rows) { hidden = depth; continue; }
    }
    const control = /^(button|link|menuitem|tab|option|checkbox|radio|switch|textbox|combobox|searchbox|slider)\b/.test(own);
    if (named < Infinity && !control) continue;
    if (control && /^\w+ "/.test(own)) named = depth;
    if (!/^(generic|img|listitem)( \[ref=\w+\])?:?$/.test(own)) out.push(line.length > 400 ? `${line.slice(0, 400)}…` : line);
  }
  for (const list of [...seen.keys()].sort((a, b) => b - a)) more(list);
  const text = out.join("\n");
  return text.length <= longest ? text : `${text.slice(0, longest)}\n… the page goes on, ${text.length - longest} more characters`;
}

const short = (text, size = 200) => String(text).replace(/\s+/g, " ").trim().slice(0, size);

// One action of a tester. A refusal is told, not thrown: the tester shall see it and try something else.
async function act(page, action, home) {
  const target = () => page.locator(`aria-ref=${action.ref}`);
  const limit = { timeout: 15000 }; // the machine is shared and often busy
  switch (action.do) {
    case "click": await target().click(limit); break;
    case "type": await target().fill(action.text ?? "", limit); break;
    case "select": await target().selectOption({ label: action.text ?? "" }, limit); break;
    case "press": await page.keyboard.press(action.text || "Enter"); break;
    case "back": await page.goBack({ timeout: 10000, waitUntil: "domcontentloaded" }); break;
    case "home": await page.goto(home, { timeout: 20000, waitUntil: "domcontentloaded" }); break;
    case "scroll": await page.mouse.wheel(0, action.text === "up" ? -700 : 700); break;
    case "wait": await page.waitForTimeout(4000); break;
    default: throw Error(`there is no action "${action.do}"`);
  }
  await page.waitForTimeout(400);
}

class Tester {
  constructor(id, setup) { Object.assign(this, { id, setup, shots: 0, news: [] }); }

  async open(browser, { phone }) {
    const { setup } = this, size = phone ? { width: 390, height: 844 } : { width: 1440, height: 900 };
    this.context = await browser.newContext({ viewport: size, isMobile: !!phone, hasTouch: !!phone, locale: "ru-RU", reducedMotion: "reduce",
      timezoneId: "Europe/Moscow", serviceWorkers: "block", acceptDownloads: false, storageState: setup.signIn });
    await this.context.route("**/*", route => {
      const request = route.request(), inMain = wholePage(request);
      if (inMain && !atHome(request.url(), setup.url)) {
        this.news.push(`test rule: the link to ${new URL(request.url()).hostname} leads outside and was not followed`);
        return route.fulfill({ status: 204 }); // the page stays where it is
      }
      if (mayPass({ method: request.method(), url: request.url() }, setup.allow)) return route.continue();
      this.news.push(`test rule: the program held back ${request.method()} ${new URL(request.url()).pathname}, because it could change real data. An error shown right after it is not the site's fault`);
      return route.fulfill({ status: 403, contentType: "application/json", body: '{"error":"Проверка: изменения отключены"}' });
    });
    await this.context.routeWebSocket(/.*/, socket => {
      if (mayPass({ method: "WS", url: socket.url().replace(/^ws/, "http") }, setup.allow)) socket.connectToServer();
      else { this.news.push("test rule: a live connection of the page was held back"); socket.close(); }
    });
    this.context.on("page", page => this.follow(page));
    const page = await this.context.newPage();
    await page.goto(setup.url, { timeout: 30000, waitUntil: "domcontentloaded" });
    return this.view();
  }

  follow(page) {
    this.page = page;
    page.on("close", () => { this.page = this.context.pages().filter(other => !other.isClosed()).at(-1); });
    page.on("dialog", async dialog => {
      this.news.push(`the site asked in a small window: "${short(dialog.message())}". The program pressed Cancel`);
      await dialog.dismiss().catch(() => {});
    });
    page.on("pageerror", error => this.news.push(`error inside the page: ${short(error)}`));
    page.on("response", response => {
      if (response.status() >= 400 && !(response.status() === 403 && !READS.includes(response.request().method())))
        this.news.push(`the server answered ${response.status()} to ${new URL(response.url()).pathname}`);
    });
  }

  async run(actions) {
    const did = [];
    for (const action of actions) {
      const name = short([action.do, action.ref, action.text && `"${action.text}"`].filter(Boolean).join(" "));
      try {
        await act(this.page, action, this.setup.url);
        did.push(`${name}: done`);
      } catch (error) {
        did.push(`${name}: did not work, ${short(String(error?.message ?? error).split("\n")[0])}`);
        console.log(`${this.id} ${did.at(-1)}`); // kept in the journal of the service
        break; // the rest was planned for a page that looks different now
      }
    }
    // A new window for a page outside stays empty: back to the page it was opened from.
    const empty = async () => !await this.page.evaluate(() => document.body?.childNodes.length).catch(() => 0);
    if (this.page.url() === "about:blank" && this.context.pages().length > 1 && await empty()) await this.page.close();
    return { did, ...await this.view() };
  }

  // The page as it is once it stopped changing, 8 seconds at most.
  async view() {
    let text = "";
    for (let i = 0; i < 8; i++) {
      await this.page.waitForTimeout(1000);
      const now = await this.page.ariaSnapshot({ mode: "ai", timeout: 10000 }).catch(error => `(the page cannot be read: ${short(error)})`);
      if (now === text) break;
      text = now;
    }
    const shot = join(this.setup.dir, `${this.id}-${++this.shots}.png`);
    await this.page.screenshot({ path: shot, timeout: 15000 }).catch(() => {});
    const news = [...new Set(this.news.splice(0))].slice(0, 12);
    return { url: this.page.url(), title: await this.page.title().catch(() => ""), text: readable(text), shot, news };
  }
}

// The newest browser already on this machine; without one Playwright looks for its own.
function installed(root = join(process.env.HOME ?? "/", ".cache/ms-playwright")) {
  if (!existsSync(root)) return undefined;
  const newest = readdirSync(root).filter(name => /^chromium_headless_shell-\d+$/.test(name))
    .sort((a, b) => Number(b.split("-")[1]) - Number(a.split("-")[1]));
  for (const name of newest) for (const folder of readdirSync(join(root, name)))
    for (const file of ["chrome-headless-shell", "headless_shell"])
      if (existsSync(join(root, name, folder, file))) return join(root, name, folder, file);
  return undefined;
}

async function serve(setup) {
  const { chromium } = await import("playwright-core");
  const kept = join(setup.dir, "state.json");
  if (existsSync(kept)) setup.signIn = JSON.parse(readFileSync(kept, "utf8"));
  for (const name of ["state.json", "cookies.txt"]) rmSync(join(setup.dir, name), { force: true });
  const browser = await chromium.launch({ executablePath: installed() });
  const testers = new Map(), socket = join(setup.dir, "hands.sock");
  let last = Date.now();
  const stop = async () => { server.close(); await browser.close().catch(() => {}); rmSync(socket, { force: true }); process.exit(0); };
  const answer = async (path, input) => {
    if (path === "/open") {
      const tester = new Tester(input.id, setup);
      testers.set(input.id, tester);
      return tester.open(browser, input);
    }
    if (path === "/act") return testers.get(input.id).run(input.actions);
    if (path === "/end") { setTimeout(stop, 50); return { ended: true }; }
    throw Error(`no such request: ${path}`);
  };
  const server = createServer(async (request, response) => {
    last = Date.now();
    let body = "";
    for await (const part of request) body += part;
    try {
      response.end(JSON.stringify(await answer(request.url, body ? JSON.parse(body) : {})));
    } catch (error) {
      response.statusCode = 500;
      response.end(JSON.stringify({ error: short(error?.message ?? error) }));
    }
  });
  server.listen(socket);
  setInterval(() => { // nobody asks any more: the run was cancelled
    if (Date.now() - last > 15 * 60000) stop();
  }, 30000);
  process.on("SIGTERM", stop);
}

if (process.argv[2]?.startsWith("{")) await serve({ allow: [], ...JSON.parse(process.argv[2]) });
