// The Plugins pages of the fake chatgpt.com, as recorded on the live site on 24.12: the list and the app page keep
// their data in the page's query cache, the menus open on pointerdown, and the "custom MCP server" form asks the site
// for the OAuth settings of the address when it is submitted, creates the app, then connects it (at once, or through the server's login page).
// Servers: https://open.fixture/… needs no login, https://login.fixture/… asks for the password "fixture-password",
// https://bad.fixture/… is refused by the site.
import { randomBytes } from "node:crypto";
const LOGIN = "https://login.fixture", BAD = "https://bad.fixture", PASSWORD = "fixture-password";
const apps = new Map(); // connector id -> {name, url, oauth, link}
const plugin = ([id, app]) => ({ id: "plugin_" + id, name: "dev-" + id.slice(9), scope: "USER", status: "ENABLED", canonical_app_id: id, connector_id: id, release: { display_name: app.name } });
const add = (name, url, oauth, link) => { const id = "asdk_app_" + randomBytes(16).toString("hex"); apps.set(id, { name, url, oauth, link }); return id; };
add("gptadmin", LOGIN + "/existing", true, "ACTIVE");
add("Документы команды", LOGIN + "/saved", true, "ACTIVE"); // a name as a person types it, for enable
export const appsNow = () => [...apps.values()];

function pageMain(account, plugins, app, oauth) {
  const main = document.querySelector("main"), wait = ms => new Promise(r => setTimeout(r, ms));
  const rows = [];
  const cache = (queryKey, data, after) => { const row = { queryKey, state: { status: "pending", fetchStatus: "fetching", data: undefined } }; rows.push(row); setTimeout(() => { row.state = { status: "success", fetchStatus: "idle", dataUpdatedAt: Date.now(), data }; }, after); };
  main["__reactFiber$fixture"] = { memoizedProps: { client: { getQueryCache: () => ({ getAll: () => rows }) } }, return: null };
  const el = (tag, attrs = {}, ...children) => { const e = document.createElement(tag); for (const [k, v] of Object.entries(attrs)) k.startsWith("on") ? e.addEventListener(k.slice(2), v) : e.setAttribute(k, v); e.append(...children); return e; };
  const menu = (button, items) => button.addEventListener("pointerdown", async () => { document.querySelector("[role=menu]")?.remove(); await wait(100); document.body.append(el("div", { role: "menu" }, ...items.map(([text, act]) => el("div", { role: "menuitem", onclick: () => { document.querySelector("[role=menu]").remove(); act?.(); } }, text)))); });
  const dialog = (...children) => { document.querySelector("[role=dialog]")?.remove(); const box = el("div", { role: "dialog" }, ...children); document.body.append(box); return box; };
  const api = async (path, method = "GET", body) => { const r = await window.fetch("/backend-api" + path, { method, headers: { "content-type": "application/json" }, body: body && JSON.stringify(body) }); return r.status === 204 ? {} : r.json(); };
  const ask = (id, name, needsLogin) => dialog(el("h2", {}, name), el("button", { type: "button", onclick: async () => {
    if (needsLogin) { const { redirect_url } = await api(`/aip/connectors/links/oauth?connector_id=${id}`, "POST", {}); location.assign(redirect_url); return; }
    await api("/aip/connectors/links/noauth", "POST", { connector_id: id, name, action_names: [] }); document.querySelector("[role=dialog]").remove();
  } }, "Connect " + name), el("button", { type: "button" }, "Cancel"));
  if (app) {
    main.append(el("h1", {}, app.name));
    const more = el("button", { type: "button", "aria-haspopup": "menu", "aria-label": "More actions" }, "…"); main.append(more);
    menu(more, [["Edit"], ["Disconnect"], ["Download ZIP"], ["Delete plugin", () => dialog(el("p", {}, `Permanently delete ${app.name} and its connections? This can't be undone.`), el("button", { type: "button" }, "Cancel"),
      el("button", { type: "button", onclick: async () => { await api(`/ps/plugins/plugin_${app.id}`, "DELETE"); location.assign("/plugins"); } }, "Delete plugin"))]]);
    main.append(app.link ? el("button", { type: "button" }, "Try in chat") : el("button", { type: "button", onclick: () => { ask(app.id, app.name, app.oauth); server(); } }, "Continue connecting app"));
    // As on the site: an app without a login shows its address only once the question to connect is open.
    const server = () => cache(["mcp-settings", "app-connect", app.id, false], { id: app.id, base_url: app.url }, 300); if (app.link) server();
    cache(["mcp-settings", "app-connect", "tos", app.id, "CONNECTOR_SETTING"], { generic_name: "app" }, 100);
    cache(["apps", "accessible-links", "user", account, "NONE"], app.link ? [{ id: "link_1", connector_id: app.id, auth_status: app.link }] : [], 500);
    return;
  }
  cache(["plugins", "installed", "local", "hosted", account], [{ displayName: "GitHub", servicePlugin: { id: "plugin_github", scope: "GLOBAL" } }, ...plugins.map(p => ({ servicePlugin: p }))], 400);
  // The list comes in parts of two (nine on the site); the page's own loader brings the next one.
  const parts = []; for (let i = 0; i === 0 || i < plugins.length; i += 2) parts.push({ cursor: { userPageToken: i + 2 < plugins.length ? "part-" + i : null }, plugins: plugins.slice(i, i + 2) });
  cache(["plugins", "directory", "local", "personal-category", "created", "user", account], { pages: parts.slice(0, 1), pageParams: [null] }, 700);
  const list = rows.at(-1); list.observers = [{ fetchNextPage: async () => { await wait(200); list.state = { ...list.state, data: { pages: parts.slice(0, list.state.data.pages.length + 1) } }; } }];
  const plus = el("button", { type: "button", "aria-haspopup": "menu", "aria-label": "Add" }, "+");
  menu(plus, [["Create plugin"], ["Upload plugin archive"], ["Add custom MCP server", form]]); setTimeout(() => main.append(plus), 500);
  function form() {
    let settings = null;
    const name = el("input", { required: "", type: "text" }), url = el("input", { required: "", type: "url", "aria-label": "Server URL" });
    const auth = el("select", { "aria-label": "Authentication" }, ...["OAUTH", "NONE", "MIXED"].map(value => el("option", { value }, value)));
    const risk = el("button", { type: "button", role: "checkbox", "aria-checked": "false", onclick: () => { risk.setAttribute("aria-checked", String(risk.getAttribute("aria-checked") !== "true")); check(); } }, "✓");
    const submit = el("button", { type: "submit" }, "Create as a plugin");
    const check = () => { submit.disabled = !(name.value && url.checkValidity() && risk.getAttribute("aria-checked") === "true"); };
    name.oninput = check; url.oninput = check;
    const box = el("form", { onsubmit: async event => { event.preventDefault(); submit.disabled = true;
      // The site asks the server about OAuth only now; without an answer nothing is created and the form stays.
      settings = null; if (auth.value === "OAUTH") { settings = (await api("/aip/connectors/mcp/oauth_config", "POST", { mcp_url: url.value })).oauth_config ?? null; if (!settings) { box.append(el("p", {}, "Couldn't discover OAuth settings.")); check(); return; } }
      const answer = await api("/aip/connectors/mcp", "POST", { name: name.value, description: "", mcp_url: url.value, auth_request: { supported_auth: [settings ?? { type: "NONE" }] } });
      if (!answer.connector) { box.append(el("p", {}, answer.detail)); return; }
      dialog(el("h2", {}, "Connect app"), el("p", {}, "Loading connection details…")); await wait(600); ask(answer.connector.id, answer.connector.name, !!settings); } },
    el("input", { type: "file", id: "app-icon", hidden: "" }), name, el("textarea"), el("div", { role: "group", "aria-label": "Connection" }, el("button", { type: "button", "aria-pressed": "true" }, "Server URL"), el("button", { type: "button", "aria-pressed": "false" }, "Tunnel")), url, auth, risk, submit, el("button", { type: "button" }, "Cancel"));
    dialog(box, el("button", { type: "button", "aria-label": "Close dialog" }, "×")); check();
  }
}

const body = async q => { const chunks = []; for await (const c of q) chunks.push(c); return Buffer.concat(chunks).toString(); };
const html = (s, text) => s.writeHead(200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" }).end(text);

/// Answers a request of the Plugins pages or of the servers they connect; false for any other request.
export async function servePlugins(q, s, { account, user, log }) {
  const at = new URL(q.url, "https://" + q.headers.host), p = at.pathname;
  const json = (b, c = 200) => s.writeHead(c, { "content-type": "application/json" }).end(JSON.stringify(b));
  if (at.host === "login.fixture") {
    if (p !== "/oauth/authorize") return json({}, 404), true;
    if (q.method === "POST") {
      const form = new URLSearchParams(await body(q)), right = form.get("password") === PASSWORD; log("login", { right });
      if (right) return s.writeHead(303, { location: `https://chatgpt.com/connector/oauth/fixture?code=one-time&state=${form.get("state")}` }).end(), true;
    }
    return html(s, `<!doctype html><title>Login</title><form method="post"><input type="hidden" name="state" value="${at.searchParams.get("state")}"><input type="password" name="password"><button>Next</button></form>`), true;
  }
  if (q.method === "GET" && (p === "/plugins" || p.startsWith("/plugins/"))) {
    const id = p.slice("/plugins/plugin_".length), app = p === "/plugins" ? null : apps.get(id);
    if (app === undefined) return json({}, 404), true;
    log("document", { p });
    const args = JSON.stringify([account, [...apps].map(plugin), app && { id, ...app }]).replaceAll("<", "\\u003c");
    return html(s, `<!doctype html><html data-theme-account-id="${account}" data-theme-user-id="${user}"><meta charset="utf-8"><title>Plugins</title><main></main><script>(${pageMain})(...${args})</script></html>`), true;
  }
  if (p === "/connector/oauth/fixture") {
    const id = at.searchParams.get("state"); apps.get(id).link = "ACTIVE"; log("linked", { name: apps.get(id).name });
    return s.writeHead(302, { location: "/plugins/plugin_" + id }).end(), true;
  }
  if (p === "/backend-api/aip/connectors/mcp/oauth_config") {
    if (!(await body(q)).includes(LOGIN)) return json({ detail: "The MCP server does not implement OAuth" }, 404), true;
    return json({ oauth_config: { type: "OAUTH", authorization_url: LOGIN + "/oauth/authorize" } }), true;
  }
  if (p === "/backend-api/aip/connectors/mcp") {
    const asked = JSON.parse(await body(q)); log("create", { name: asked.name, url: asked.mcp_url });
    if (asked.mcp_url.startsWith(BAD)) return json({ detail: "The server is not safe" }, 400), true;
    // As on the site on 25.12: a server with a login can take it longer than one look of herder at the page.
    if (asked.mcp_url.startsWith(LOGIN)) await new Promise(r => setTimeout(r, 17000));
    return json({ connector: { id: add(asked.name, asked.mcp_url, asked.auth_request.supported_auth[0].type === "OAUTH", null), name: asked.name } }), true;
  }
  // Slower than herder's look at the page, and the button of the question stays enabled meanwhile.
  if (p.startsWith("/backend-api/aip/connectors/links/")) { log("connect", { p }); await new Promise(r => setTimeout(r, 1800)); }
  if (p === "/backend-api/aip/connectors/links/noauth") { apps.get(JSON.parse(await body(q)).connector_id).link = "ACTIVE"; return json({ id: "link_1", actions: [] }), true; }
  if (p === "/backend-api/aip/connectors/links/oauth") { const id = at.searchParams.get("connector_id"); return json({ redirect_url: `${LOGIN}/oauth/authorize?client_id=c&state=${id}` }), true; }
  if (q.method === "DELETE" && p.startsWith("/backend-api/ps/plugins/plugin_")) { const id = p.slice(31); log("delete", { name: apps.get(id)?.name }); apps.delete(id); return s.writeHead(204).end(), true; }
  return false;
}
