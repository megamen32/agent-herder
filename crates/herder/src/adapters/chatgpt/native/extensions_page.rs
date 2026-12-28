//! The page side of the ChatGPT Plugins pages: a projection that runs inside `chatGptNative` (see
//! `native.js`). Every operation does one step and says what it saw; the order of the steps is in
//! `adapters/browser/extensions.rs`, and every decision over the answers in `chatgpt/extensions.rs`.
pub(super) const PAGE: &str = r#"(() => {
// The Plugins pages of ChatGPT: what the account has attached, and the steps of the "custom MCP server" form.
// Runs inside chatGptNative. Every operation does one step and says what it saw; decisions are made in extensions.rs.
// A control that is not found is named in `missing`, and nothing is pressed instead of it.
async function chatGptExtensions(request, {fail, visible}) {
  const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
  const until = async (read, ms) => {
    for (const end = performance.now() + ms; ; await pause(150)) {
      const value = read();
      if (value || performance.now() > end) return value || null;
    }
  };
  const words = element => (element?.innerText ?? '').replace(/\s+/g, ' ').trim();
  const shown = (root, selector) => Array.from(root?.querySelectorAll(selector) ?? []).filter(visible);
  const enabled = button => button && !button.disabled && button.getAttribute('aria-disabled') !== 'true';
  // The menus of the page open on pointerdown, not on a bare click.
  const press = element => {
    for (const type of ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click']) {
      const Kind = type.startsWith('pointer') ? PointerEvent : MouseEvent;
      element.dispatchEvent(new Kind(type, {bubbles: true, cancelable: true, button: 0, pointerType: 'mouse'}));
    }
  };
  const set = (element, value) => {
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(element), 'value').set.call(element, value);
    element.dispatchEvent(new Event('input', {bubbles: true}));
    element.dispatchEvent(new Event('change', {bubbles: true}));
  };
  const dialog = () => shown(document, '[role="dialog"]').at(-1);
  const missing = name => ({missing: name});

  // What the page's own requests of this form were answered with. The page is never asked to repeat one.
  const slot = Symbol.for('agent-herder.chatgpt.extensions');
  const seen = () => window[slot]?.seen ?? {};
  const observe = () => {
    if (window[slot]) return void (window[slot].seen = {});
    const original = window.fetch, state = window[slot] = {seen: {}};
    const step = (path, method) =>
      path === '/backend-api/aip/connectors/mcp' && method === 'POST' ? 'created'
        : path === '/backend-api/aip/connectors/mcp/oauth_config' ? 'discovered'
          : path === '/backend-api/aip/connectors/links/noauth' ? 'linked'
            : path.startsWith('/backend-api/ps/plugins/') && method === 'DELETE' ? 'deleted' : null;
    window.fetch = function (input, init) {
      const result = original.apply(this, arguments);
      try {
        const url = new URL(typeof input === 'string' || input instanceof URL ? input : input.url, location.href);
        const name = step(url.pathname, (init?.method ?? input.method ?? 'GET').toUpperCase());
        if (name) void result.then(async response => {
          const body = await response.clone().json().catch(() => null);
          const detail = body?.detail?.message ?? body?.detail ?? body?.error?.message;
          state.seen[name] = {ok: response.ok, status: response.status, id: body?.connector?.id ?? null,
            error: response.ok || typeof detail !== 'string' ? null : detail.slice(0, 300)};
        }).catch(() => { state.seen[name] = {ok: false, status: 0}; });
      } catch { /* Observation must not disturb the page. */ }
      return result;
    };
  };

  // The page's own query cache, found through any mounted element.
  const queries = () => {
    for (const element of document.querySelectorAll('main, main *')) {
      const key = Object.keys(element).find(key => key.startsWith('__reactFiber'));
      for (let fiber = element[key], i = 0; fiber && i < 400; i++, fiber = fiber.return) {
        for (const client of [fiber.memoizedProps?.client, fiber.memoizedProps?.value]) {
          if (typeof client?.getQueryCache === 'function') return client.getQueryCache().getAll();
        }
      }
      if (key) break;
    }
    return [];
  };
  const loaded = (...names) => queries().filter(query => query.state?.status === 'success' &&
    query.state.fetchStatus !== 'fetching' && names.every(name => query.queryKey?.includes?.(name)));

  if (request.op === 'extList') {
    if (location.pathname !== '/plugins') fail('identity');
    const pages = () => loaded('plugins', 'directory', 'created', 'user').at(-1);
    const more = () => pages()?.state.data?.pages?.at(-1)?.cursor?.userPageToken;
    const read = () => {
      const created = pages()?.state.data?.pages;
      const installed = loaded('plugins', 'installed').sort((a, b) => a.state.dataUpdatedAt - b.state.dataUpdatedAt).at(-1)?.state.data;
      return Array.isArray(created) && Array.isArray(installed) && {created, installed};
    };
    if (!await until(read, request.waitMs)) return missing('plugin_list');
    // The page loads the next part itself when it is scrolled to; the same loader is asked for the rest.
    for (let i = 0; i < 20 && more(); i++) {
      const token = more(), observer = pages().observers?.find(observer => typeof observer.fetchNextPage === 'function');
      if (!observer) break;
      await observer.fetchNextPage();
      if (!await until(() => pages() && more() !== token, 5000)) break;
    }
    const found = await until(read, 3000);
    if (!found) return missing('plugin_list');
    const installed = new Set(found.installed.map(row => row?.servicePlugin?.id));
    return {complete: !found.created.at(-1)?.cursor?.userPageToken,
      plugins: found.created.flatMap(page => page?.plugins ?? []).map(plugin => ({
        id: plugin?.id, name: plugin?.release?.display_name ?? plugin?.name, app: plugin?.canonical_app_id ?? null,
        enabled: plugin?.status === 'ENABLED', installed: installed.has(plugin?.id)}))};
  }

  const actions = () => shown(document, 'main button[aria-haspopup="menu"]').at(-1);
  // "Connect <name>" in the form's dialog, "Continue connecting app" on the page of an app without a login.
  const connecting = () => shown(dialog() ?? document.querySelector('main'), 'button')
    .find(button => /^(continue )?connect|^(продолжить )?подключ/i.test(words(button)) && enabled(button));
  if (request.op === 'extPlugin') {
    if (location.pathname !== '/plugins/' + request.plugin) fail('identity');
    if (!await until(() => actions() && words(document.querySelector('main')).includes(request.name), request.waitMs)) return missing('plugin_page');
    const links = () => loaded('apps', 'accessible-links').at(-1)?.state.data;
    const server = () => loaded('mcp-settings', 'app-connect').find(query => query.queryKey[2] === request.app)?.state.data;
    await until(() => Array.isArray(links()), 6000);
    const link = Array.isArray(links()) ? links().filter(link => link?.connector_id === request.app) : null;
    // The address of an app without a login comes only with the question that this button opens (it connects nothing yet).
    if (request.readServer && !await until(server, 3000) && !dialog() && connecting()) {
      connecting().click();
      await until(() => server() && dialog(), 8000);
    }
    return {url: typeof server()?.base_url === 'string' ? server().base_url : null,
      // null: the page did not say; [] means that the account has no login for this app.
      links: link && link.map(link => String(link.auth_status).slice(0, 40)), connect: !!connecting()};
  }
  if (request.op === 'extDelete') {
    if (location.pathname !== '/plugins/' + request.plugin) fail('identity');
    observe();
    const menu = actions();
    if (!menu) return missing('plugin_menu');
    press(menu);
    const item = await until(() => shown(document, '[role="menuitem"]').find(item => /^(delete|удалить)/i.test(words(item))), 3000);
    if (!item) return missing('delete_item');
    press(item);
    const box = await until(dialog, 5000);
    // The question must name this very plugin.
    if (!box || !words(box).includes(request.name)) return missing('delete_question');
    const yes = shown(box, 'button').find(button => /^(delete|удалить)/i.test(words(button)) && enabled(button));
    if (!yes) return missing('delete_button');
    yes.click();
    await until(() => seen().deleted || location.pathname === '/plugins', request.waitMs);
    return {pressed: true, answer: seen().deleted ?? null, left: location.pathname === '/plugins'};
  }

  const authentication = form => shown(form, 'select')
    .find(select => ['OAUTH', 'NONE'].every(value => Array.from(select.options).some(option => option.value === value)));
  if (request.op === 'extForm') {
    if (location.pathname !== '/plugins') fail('identity');
    observe();
    const add = await until(() => shown(document, 'main button').find(button => /^(add|добавить)$/i.test(button.getAttribute('aria-label') ?? words(button))), request.waitMs);
    if (!add) return missing('add_button');
    press(add);
    const item = await until(() => shown(document, '[role="menuitem"]').find(item => /\bMCP\b/.test(words(item))), 5000);
    if (!item) return missing('custom_mcp_item');
    press(item);
    const box = await until(() => dialog()?.querySelector('form input[type="url"]') && dialog(), 8000);
    if (!box) return missing('mcp_form');
    const form = box.querySelector('form'), url = form.querySelector('input[type="url"]');
    const name = shown(form, 'input[required]').find(input => input !== url && ['text', ''].includes(input.type));
    const auth = authentication(form);
    const submit = form.querySelector('button[type="submit"]'), risk = shown(form, 'button[role="checkbox"]');
    if (!name) return missing('name_field');
    if (!auth) return missing('authentication_field');
    if (!submit) return missing('submit_button');
    if (risk.length !== 1) return missing('risk_checkbox');
    set(name, request.name);
    set(url, request.url);
    if (risk[0].getAttribute('aria-checked') !== 'true') risk[0].click();
    set(auth, 'OAUTH');
    await until(() => enabled(submit), 5000);
    return {ready: !!enabled(submit), name: name.value, url: url.value};
  }
  // With OAuth the page asks the server for its settings first, and creates nothing when that fails.
  const created = async () => {
    await until(() => seen().created || (seen().discovered && !seen().discovered.ok), request.waitMs);
    const {created = null, discovered = null} = seen();
    return {created, discovered, connect: !!created?.ok && !!await until(() => dialog() && connecting(), 15000)};
  };
  if (request.op === 'extCreate') {
    const submit = () => dialog()?.querySelector('form button[type="submit"]');
    const auth = authentication(dialog()?.querySelector('form'));
    if (!auth) return missing('authentication_field');
    set(auth, request.auth);
    if (!await until(() => enabled(submit()), 5000)) return missing('submit_button');
    observe();
    submit().click();
    return created();
  }
  // Another look for the same answer; nothing is pressed.
  if (request.op === 'extCreated') return created();
  if (request.op === 'extConnect') {
    observe();
    const connect = await until(connecting, request.waitMs);
    if (!connect) return missing('connect_button');
    // In the question the button connects; on the page of the app it only opens that question.
    const submitted = !!dialog();
    // The page may leave for the server's login: the answer goes first.
    setTimeout(() => connect.click(), 50);
    return {submitted};
  }
  if (request.op === 'extLinked') return {answer: seen().linked ?? null, open: !!dialog(), connect: !!(dialog() && connecting())};
  fail('invalid');
}
return chatGptExtensions;
})()"#;
