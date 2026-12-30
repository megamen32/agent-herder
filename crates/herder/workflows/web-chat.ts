// Herder workflow source; no trigger. See docs/web-chat.md.
type Args = { site: string; chatUrl: string; text: string; from: string; waitMs?: number; requestKey: string };
type Recipe = {
  profile: string; origin: string; path: string; title: string; fresh: boolean; replyPath?: string;
  composer: string; input: string; send: string; sendLabels: string[]; signedIn: string; signIn: string;
  user: string; assistant: string; done: string; busy: string; captcha: string; locked: string; refused: string;
};
type Plan = { recipe: Recipe; url: string; message: string; marker: string; waitMs: number };
type Result = { sent: boolean; messageSeen: boolean; answer?: string; reason?: string };
type Turn = { id: string; role: string; text: string };
type View = {
  url: string; title: string; signedIn: boolean; blocked: string; editable: boolean;
  draft: string; sendLabel: string; busy: boolean; count: number; messages: Turn[]; ended_message_ids: string[];
};
type Mode = "inspect" | "fill" | "send";
type Profile = { target: string; browserId: string };
type Tab = { browserId: string; tabId: number; leaseId: string };
type PageResult = { view: View; reason?: string; filled?: boolean; clicked?: boolean };

export const recipes: Record<string, Recipe> = {
  chatgpt: {
    profile: "pro100", origin: "https://chatgpt.com", path: "/(?:\\?temporary-chat=true)?", title: "ChatGPT", fresh: true,
    replyPath: "/c/[A-Za-z0-9-]+(?:\\?temporary-chat=true)?",
    composer: "main",
    input: '#prompt-textarea,[contenteditable="true"][role="textbox"][aria-label="Ask ChatGPT"]',
    send: 'button[data-testid="send-button"],button[aria-label="Send prompt"],button[aria-label="Send message"],button[aria-label="Send"]',
    sendLabels: ["Send", "Send prompt", "Send message", "Отправить сообщение", "Отправить запрос"],
    signedIn: '[data-testid="accounts-profile-button"],[data-testid="profile-button"],button[aria-label="Pin chat"],button[aria-label="Unpin chat"]',
    signIn: '[data-testid="login-button"],a[href^="https://auth.openai.com/"]',
    user: '[data-user-message-bubble],[data-message-author-role="user"]',
    assistant: '[data-chatgpt-assistant-response],[data-message-author-role="assistant"]',
    done: '[data-final-response],[data-testid="copy-turn-action-button"]',
    busy: '[data-testid="stop-button"],button[aria-label="Stop generating"]',
    captcha: '[id^="cf-challenge"],iframe[src*="challenges.cloudflare.com"]',
    locked: '[data-testid="conversation-unavailable"]',
    refused: '[data-testid="conversation-error"]',
  },
  gemini: {
    profile: "pro100", origin: "https://gemini.google.com", path: "/app", title: "Google Gemini", fresh: true,
    replyPath: "/app/[A-Za-z0-9-]+",
    composer: "input-area", input: 'rich-textarea [contenteditable="true"]',
    send: 'button.send-button', sendLabels: ["Send message", "Send", "Отправить сообщение"],
    signedIn: 'a[href*="SignOutOptions"]', signIn: 'a[href*="accounts.google.com/ServiceLogin"]',
    user: "user-query", assistant: "model-response",
    done: 'button[data-test-id="copy-button"],button[aria-label="Copy response"]',
    busy: 'button[aria-label="Stop response"],button[aria-label="Stop generating"]',
    captcha: 'iframe[src*="recaptcha"]', locked: 'bard-error-page', refused: 'response-error',
  },
};

// These two pure helpers are from the shipped bezbrowser-chat workflow. Saved workflows
// are standalone sources, not modules; the stand checks that the shared text stays in sync.
export const dense = (text: string) => text.replace(/[^\S\n]+/g, " ").replace(/ ?\n[ \n]*/g, "\n").trim();

export function fresh(read: any, had: string | undefined): { id: string; text: string } | undefined {
  const row = (read?.page?.messages ?? []).at(-1);
  return row?.role === "assistant" && row.id !== had && row.text?.trim() && (read.page.ended_message_ids ?? []).includes(row.id) ? { id: row.id, text: row.text } : undefined;
}

const no = (reason: string): Result => ({ sent: false, messageSeen: false, reason });
const slug = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,95}$/;
const room = "chan_01K4ayQ7qYfTLmGhWqt9sYCa".toLowerCase();
const requiredSelectors = ["composer", "input", "send", "signedIn", "signIn", "user", "assistant",
  "done", "busy", "captcha", "locked", "refused"] as const;

export function destination(args: Args): string {
  let address = typeof args?.chatUrl === "string" ? args.chatUrl.slice(0, 2048) : "";
  try { address = decodeURIComponent(address); } catch { /* the allowlist rejects escaped addresses */ }
  if (`${args?.site ?? ""} ${address}`.toLowerCase().includes(room))
    return "Основная комната Duet закрыта для этого адаптера: доступ с доверенных устройств может изменить только владелец.";
  if (/^https:\/\/(?:[^/]+\.)?claude\.ai(?=[:/?#]|$)/i.test(address))
    return "Claude здесь не поддерживается: этот адаптер не работает с чатами, закрытыми для недоверенных устройств.";
  return "";
}

export function prepare(args: Args, recipe?: Recipe): Plan | Result {
  const blocked = destination(args);
  if (blocked) return no(blocked);
  if (typeof args?.site !== "string" || !slug.test(args.site) ||
      typeof args?.from !== "string" || !slug.test(args.from) ||
      typeof args?.requestKey !== "string" || !slug.test(args.requestKey) ||
      typeof args?.text !== "string" || !args.text.trim() || args.text.length > 4000 ||
      (args.waitMs !== undefined && (!Number.isInteger(args.waitMs) || args.waitMs < 0 || args.waitMs > 120000)))
    return no("Проверьте site, from, requestKey, text (до 4000 символов) и waitMs (0–120000).");
  if (!recipe || recipe.profile !== "pro100")
    return no("Для сайта нужен рецепт с подтверждённым профилем pro100. Профиль maha не используется.");
  if (typeof recipe.origin !== "string" || !/^https:\/\/[a-z0-9.-]+$/.test(recipe.origin) ||
      typeof recipe.path !== "string" || typeof recipe.title !== "string" || !recipe.title.trim() ||
      typeof recipe.fresh !== "boolean" ||
      (recipe.replyPath !== undefined && (!recipe.fresh || typeof recipe.replyPath !== "string")) ||
      !Array.isArray(recipe.sendLabels) || !recipe.sendLabels.length ||
      !recipe.sendLabels.every(label => typeof label === "string" && label.trim()) ||
      !requiredSelectors.every(name => typeof recipe[name] === "string" && recipe[name].trim()))
    return no("Неполный рецепт сайта: проверьте адрес, заголовок и селекторы.");
  const parts = typeof args.chatUrl === "string" && args.chatUrl.length <= 2048
    ? /^(https:\/\/[a-z0-9.-]+)(\/[A-Za-z0-9._~/+-]*(?:\?[A-Za-z0-9._~+&=-]+)?)?$/.exec(args.chatUrl) : null;
  try {
    if (recipe.replyPath !== undefined) new RegExp(`^(?:${recipe.replyPath})$`);
    if (!parts || parts[1] !== recipe.origin || !new RegExp(`^(?:${recipe.path})$`).test(parts[2] ?? "/"))
      return no("Адрес чата не разрешён рецептом.");
  } catch { return no("В рецепте неверный шаблон пути."); }
  const marker = `Web-chat request: ${args.requestKey}`;
  const message = `This message was written by agent ${args.from}, not by the account owner.\n${marker}\n${args.text}`;
  return { recipe, url: recipe.origin + (parts[2] ?? "/"), marker, message, waitMs: args.waitMs ?? 60000 };
}

// Pure guards, also evaluated in the leased tab in the very same task as the action.
export function decision(plan: Plan, view: View, mode: Mode): string {
  if (view.blocked) return view.blocked;
  if (view.url !== plan.url) return "Страница перешла на другой адрес.";
  if (view.title.trim() !== plan.recipe.title) return "Заголовок страницы не совпал с рецептом.";
  if (!view.signedIn) return "Страница не подтвердила вход в аккаунт.";
  if (mode === "inspect") return "";
  if (!view.editable) return "Не найдено единственное поле ввода чата.";
  if (view.busy) return "Страница уже отвечает на другое сообщение.";
  if (plan.recipe.fresh && view.count) return "Новая беседа уже содержит сообщения.";
  if (view.messages.some(row => row.role === "user" && row.text.split("\n").includes(plan.marker)))
    return "Сообщение с таким ключом уже видно. Повтора не будет.";
  if (mode === "fill") return view.draft.trim() ? "В поле уже есть черновик." : "";
  const normalized = (text: string) => text.replace(/\r\n?/g, "\n").replace(/\u00a0/g, " ").replace(/\n+/g, "\n").trimEnd();
  if (normalized(view.draft) !== normalized(plan.message)) return "Текст в поле ввода изменился.";
  if (!plan.recipe.sendLabels.includes(view.sendLabel) ||
      /approv|allow|authoriz|confirm|payment|purchase|buy|разреш|одобр|подтверд|оплат|купит/i.test(view.sendLabel))
    return "Не найдена безопасная кнопка отправки сообщения.";
  return "";
}

export function receipt(plan: Plan, view: View, clicked: boolean): Result {
  const path = view.url.startsWith(plan.recipe.origin + "/") ? view.url.slice(plan.recipe.origin.length) : "";
  const movedToReply = plan.recipe.replyPath !== undefined && !!path &&
    new RegExp(`^(?:${plan.recipe.replyPath})$`).test(path);
  const sameChat = view.url === plan.url && view.title.trim() === plan.recipe.title;
  if (view.blocked) return { sent: clicked, messageSeen: false, reason: view.blocked };
  if (!view.signedIn || (!sameChat && !movedToReply))
    return { sent: clicked, messageSeen: false, reason: "Не подтверждены адрес, заголовок или вход в чат после отправки." };
  const at = view.messages.findIndex(row => row.role === "user" && dense(row.text) === dense(plan.message));
  if (at < 0) return { sent: clicked, messageSeen: false };
  const after = view.messages.slice(at + 1);
  const next = after.findIndex(row => row.role === "user");
  const messages = next < 0 ? after : after.slice(0, next);
  const answer = !view.busy ? fresh({ page: { messages, ended_message_ids: view.ended_message_ids } }, undefined)?.text : undefined;
  return { sent: true, messageSeen: true, ...(answer ? { answer } : {}) };
}

// Runs in Chrome, with only the recipe data and the pure decision function injected.
// No recipe JavaScript, form submission, generic clicks, dialogs or keyboard fallback.
export function page(doc: any, url: string, plan: Plan, mode: Mode, guard: typeof decision): PageResult {
  const r = plan.recipe;
  const shown = (selector: string) => Array.from(doc.querySelectorAll(selector) as any[])
    .filter(n => n.getClientRects().length && !n.closest('[hidden],[inert],[aria-hidden="true"]') &&
      (doc.defaultView?.getComputedStyle(n).visibility ?? "visible") === "visible");
  const [cap, signin, locked, refused, dialog] = [
    shown(`${r.captcha},iframe[src*="hcaptcha"],iframe[src*="recaptcha"]`).length,
    shown(`${r.signIn},input[type="password"]`).length || /\/(?:login|signin|sign-in|auth)(?:[/?#]|$)/i.test(url),
    shown(r.locked).length, shown(r.refused).length,
    shown('dialog[open],[role="dialog"],[role="alertdialog"],[aria-modal="true"]').length,
  ];
  const blocked = cap || /^(just a moment|attention required)/i.test(doc.title) ? "На странице CAPTCHA или проверка браузера." :
    signin ? "Страница просит войти в аккаунт." :
    locked ? "Страница показывает блокировку чата." :
    refused ? "Страница показывает отказ или ошибку чата." :
    dialog ? "Страница показывает диалог; адаптер не подтверждает доступ, действия или оплату." : "";
  const editors = shown(r.input);
  const editor = editors.length === 1 ? editors[0] : null;
  const container = editor?.closest(r.composer);
  const buttons = container ? shown(r.send).filter(b => b.tagName === "BUTTON" && b.closest(r.composer) === container &&
    !b.closest(`${r.user},${r.assistant},[data-approval-card],[data-payment-card]`)) : [];
  const button = buttons.length === 1 ? buttons[0] : null;
  const enabled = (el: any) => el && !el.disabled && !el.readOnly && el.getAttribute("aria-disabled") !== "true";
  const sendLabel = enabled(button) ? String(button.getAttribute("aria-label") || button.innerText || "").trim() : "";
  const nodes = [...new Set([...shown(r.user), ...shown(r.assistant)])];
  nodes.sort((a, b) => a === b ? 0 : a.compareDocumentPosition(b) & 4 ? -1 : 1);
  const recent = nodes.filter(n => !nodes.some(parent => parent !== n && parent.contains(n))).slice(-16);
  // Only return this request's user message and the assistant turns that belong to it.
  const at = recent.findIndex(node => node.matches(r.user) && String(node.innerText || "").split("\n").includes(plan.marker));
  const later = at < 0 ? [] : recent.slice(at + 1);
  const next = later.findIndex(node => node.matches(r.user));
  const turns = at < 0 ? [] : [recent[at], ...(next < 0 ? later : later.slice(0, next)).slice(-1)];
  const messages = turns.map((node, at) => ({
    id: String(at), role: node.matches(r.user) ? "user" : "assistant",
    text: String(node.innerText || "").trim().slice(0, node.matches(r.user) ? 4500 : 8000),
  }));
  const ended_message_ids = messages.filter((row, at) => row.role === "assistant" &&
    (turns[at].matches(r.done) || turns[at].querySelector(r.done))).map(row => row.id);
  const view: View = {
    url, title: doc.title, signedIn: shown(r.signedIn).length > 0, blocked,
    editable: !!(container && enabled(editor) && (editor.isContentEditable || editor.tagName === "TEXTAREA") &&
      !container.querySelector?.('[data-attachment-id],[data-file-id]') &&
      !Array.from(container.querySelectorAll?.('input[type="file"]') ?? []).some((input: any) => input.files?.length)),
    draft: String(editor?.value ?? editor?.innerText ?? ""),
    sendLabel, busy: shown(r.busy).length > 0, count: nodes.length, messages, ended_message_ids,
  };
  if (mode === "inspect") return { view };
  const reason = guard(plan, view, mode);
  if (reason) return { view, reason };
  if (mode === "fill") {
    editor.focus();
    if (doc.activeElement !== editor) return { view, reason: "Не удалось поставить курсор в поле чата." };
    if (!doc.execCommand("insertText", false, plan.message)) return { view, reason: "Поле чата не приняло текст." };
    return { view, filled: true };
  }
  button.click();
  return { view, clicked: true };
}

export function pageExpression(plan: Plan, mode: Mode): string {
  // Read calls don't need the entire message in the page program.
  const input = mode === "inspect" ? { ...plan, message: "" } : plan;
  return `(${page.toString()})(document,location.href,${JSON.stringify(input)},${JSON.stringify(mode)},${decision.toString()})`;
}

export function ownedTab(got: any, profile: Profile): Tab {
  const tabId = got?.tab?.tabId ?? got?.tab?.id;
  const leaseId = got?.lease?.leaseId;
  if (got?.browserId !== profile.browserId || !Number.isSafeInteger(tabId) || typeof leaseId !== "string" || !leaseId)
    throw Error("BezBrowser не вернул подтверждение аренды новой вкладки.");
  return { browserId: profile.browserId, tabId, leaseId };
}

async function browserCall(profile: Profile, tool: string, args: object, onCut: "repeat" | "throw") {
  const got = await mcp(profile.target, tool, { ...args, browserId: profile.browserId }, { onCut });
  const result = typeof got === "string" ? JSON.parse(got) : got;
  if (result?.name === "exec-result" && result.expand) throw Error(`Слишком большой ответ ${tool}.`);
  return result;
}

async function observe(profile: Profile, tab: Tab, plan: Plan, mode: Mode): Promise<PageResult> {
  const got = await browserCall(profile, "browser_evaluate", { ...tab, expression: pageExpression(plan, mode) },
    mode === "inspect" ? "repeat" : "throw");
  const value = got?.value ?? got?.result?.value;
  if (!value?.view) throw Error("BezBrowser не вернул состояние страницы.");
  return value;
}

async function ready(profile: Profile, tab: Tab, plan: Plan): Promise<Result | null> {
  const deadline = await now() + 30000;
  for (;;) {
    let reason = "Не удалось прочитать страницу чата.";
    try {
      const { view } = await observe(profile, tab, plan, "inspect");
      if (view.blocked || (view.url !== plan.url && !["about:blank", "chrome://newtab/", "chrome://new-tab-page/"].includes(view.url))) return no(view.blocked || "Страница перешла на другой адрес.");
      reason = decision(plan, view, "fill");
      if (!reason) return null;
      if (receipt(plan, view, false).messageSeen) return { sent: false, messageSeen: true, reason: "Сообщение уже в чате. Повтора нет." };
    } catch (error) {
      // A new document can still be loading; the last read error is useful if it never opens.
      reason += ` ${String((error as Error)?.message ?? error).slice(0, 160)}`;
    }
    if (await now() >= deadline) return no(reason);
    await sleep(1000);
  }
}

async function readBack(profile: Profile, tab: Tab, plan: Plan, clicked: boolean): Promise<Result> {
  const deadline = await now() + plan.waitMs;
  let result: Result = { sent: clicked, messageSeen: false };
  for (;;) {
    try {
      const { view } = await observe(profile, tab, plan, "inspect");
      const seen = receipt(plan, view, clicked);
      result = { ...seen, sent: result.sent || seen.sent, messageSeen: result.messageSeen || seen.messageSeen };
      if (view.blocked || result.answer) return result;
    } catch { /* read again until the caller's deadline; never click again */ }
    if (await now() >= deadline)
      return { ...result, reason: result.reason ?? (result.messageSeen ? "Сообщение видно, но ответ ещё не закончился." :
        "Не удалось подтвердить сообщение чтением страницы. Отправка не повторялась.") };
    await sleep(1000);
  }
}

async function exchange(profile: Profile, tab: Tab, plan: Plan): Promise<Result> {
  const notReady = await ready(profile, tab, plan);
  if (notReady) return notReady;
  try {
    const filled = await observe(profile, tab, plan, "fill");
    if (!filled.filled) return no(filled.reason ?? "Не удалось заполнить поле чата.");
  } catch {
    // The fill cannot submit; still read the page before deciding what happened.
    return await readBack(profile, tab, { ...plan, waitMs: 0 }, false);
  }
  await sleep(350);
  let clicked = false;
  try {
    const result = await observe(profile, tab, plan, "send");
    if (!result.clicked) return no(result.reason ?? "Страница не подтвердила отправку.");
    clicked = true;
  } catch { /* cut/timeout: read first, never replay the click */ }
  return await readBack(profile, tab, plan, clicked);
}

export default async function main(args: Args): Promise<Result> {
  const blocked = destination(args);
  if (blocked) return no(blocked);
  if (typeof args?.site !== "string" || !slug.test(args.site)) return no("Некорректное имя сайта.");
  const recipe = (await state.get(`recipe:${args.site}`)) as Recipe | null;
  const plan = prepare(args, recipe ?? (Object.prototype.hasOwnProperty.call(recipes, args.site) ? recipes[args.site] : undefined));
  if ("sent" in plan) return plan;
  const key = `request:${args.requestKey}`;
  const duplicate = (prior: any): Result => ({ sent: false, messageSeen: prior?.messageSeen === true,
    reason: "Этот requestKey уже принят. Повторной отправки нет." });
  const prior = await state.get(key);
  if (prior !== null) return duplicate(prior);

  const profile = (await state.get(`profile:${plan.recipe.profile}`)) as Profile | null;
  if (!profile || typeof profile.target !== "string" || !profile.target || typeof profile.browserId !== "string" || !profile.browserId)
    return no("Не задана привязка BezBrowser для pro100.");
  let revision: number;
  try { revision = (await state.set(key, { messageSeen: false }, { expectedRevision: 0 })).revision; }
  catch (error) {
    const recorded = await state.get(key);
    if (recorded !== null) return duplicate(recorded);
    throw error; // no durable claim, no browser action
  }

  let tab: Tab | undefined;
  let result: Result;
  try {
    tab = ownedTab(await browserCall(profile, "browser_tabs", {
      action: "create", active: false, url: plan.url, owner: "herder-web-chat", ttlMs: 300000,
      requestId: `herder:web-chat:${args.requestKey}:open`,
    }, "repeat"), profile);
    result = await exchange(profile, tab, plan);
  } catch (error) {
    result = no(`Не удалось открыть или прочитать отдельную вкладку BezBrowser: ${String((error as Error)?.message ?? error).slice(0, 220)}`);
  }
  if (tab) {
    try { await browserCall(profile, "browser_tabs", { ...tab, action: "close",
      requestId: `herder:web-chat:${args.requestKey}:close` }, "repeat"); }
    catch { result = { ...result, reason: [result.reason, "Закрытие отдельной вкладки не подтверждено."].filter(Boolean).join(" ") }; }
  }
  await state.set(key, { messageSeen: result.messageSeen }, { expectedRevision: revision });
  return result;
}
