import React from "react";
import page from "../../crates/herder/src/mcp/transport/progress.html?raw";
import viewPart from "../../crates/herder/src/mcp/transport/progress-view.html?raw";
import inspectorPart from "../../crates/herder/src/mcp/transport/item-inspector.html?raw";
import boardPart from "../../crates/herder/src/mcp/transport/progress-board.html?raw";
import waitsPart from "../../crates/herder/src/mcp/transport/waits.html?raw";
import "./progress-screen.css";

type Params = Record<string, unknown>;
export type BoardMessage = { jsonrpc?: unknown; id?: number; method?: unknown; params?: Params };
/** Что делать с сообщением доски. */
export type BoardStep =
  | { kind: "reply"; id: number; result: unknown }
  | { kind: "refuse"; id: number; message: string }
  | { kind: "call"; id: number; url: string; init: RequestInit }
  | { kind: "open"; id: number; url: string }
  | { kind: "height"; height: number }
  | { kind: "plan"; topic: string; view: string; waits: boolean }
  | { kind: "none" };

const PALETTE = { "--panel": "--surface-1", "--ink": "--text", "--dim": "--muted", "--line": "--border", "--hot": "--accent", "--bad": "--status-error", "--ok": "--status-done", "--wait": "--status-waiting" };

/** Адрес плана проекта: `/unfinished?plan=<проект>`; карта «кто кого ждёт»: `?view=waits`. */
export function planAddress(href: string, topic: string, waits = false): string {
  const url = new URL(href);
  if (topic) url.searchParams.set("plan", topic); else url.searchParams.delete("plan");
  if (waits) url.searchParams.set("view", "waits"); else url.searchParams.delete("view");
  return url.href;
}

/** Тема и цвета пастуха под именами доски. */
export function boardContext(theme: string | undefined, colour: (name: string) => string) {
  const variables = Object.fromEntries(Object.entries(PALETTE).map(([own, ours]) => [own, colour(ours).trim()]).filter(([, value]) => value));
  return { theme: theme === "light" ? "light" : "dark", styles: { variables } };
}

/** Чтение идёт GET, ответ владельца POST: смотреть доску можно и без права отвечать. */
export function boardRequest(name: unknown, args: Params): { url: string; init: RequestInit } {
  const shared: RequestInit = { credentials: "same-origin", cache: "no-store" };
  if (name === "goal_set") return { url: "/api/progress", init: { ...shared, method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(args) } };
  return { url: `/api/progress?${new URLSearchParams({ tool: String(name), arguments: JSON.stringify(args) })}`, init: shared };
}

export function boardStep(message: BoardMessage, context: ReturnType<typeof boardContext>): BoardStep {
  if (message?.jsonrpc !== "2.0") return { kind: "none" };
  const { id, method, params = {} } = message;
  if (method === "ui/notifications/size-changed") {
    const height = Number(params.height);
    return Number.isFinite(height) && height > 0 ? { kind: "height", height: Math.ceil(height) } : { kind: "none" };
  }
  if (method === "herder/plan") return { kind: "plan", topic: String(params.topic ?? ""), view: String(params.view ?? ""), waits: params.waits === true };
  if (id === undefined || typeof method !== "string") return { kind: "none" };
  if (method === "ui/initialize") return { kind: "reply", id, result: {
    protocolVersion: params.protocolVersion, hostInfo: { name: "agent-herder", version: "1.0.0" },
    hostCapabilities: { serverTools: {}, openLinks: {} }, hostContext: context,
  } };
  if (method === "tools/call") return { kind: "call", id, ...boardRequest(params.name, (params.arguments ?? {}) as Params) };
  if (method === "ui/open-link" && String(params.url).startsWith("https://")) return { kind: "open", id, url: String(params.url) };
  return { kind: "refuse", id, message: "Method not found" };
}

export const failureText = (status: number): string => status === 401 || status === 403
  ? "нужен вход владельца, обновите страницу и войдите" : `ошибка ${status}`;

const readContext = () => {
  const root = document.documentElement, styles = getComputedStyle(root);
  return boardContext(root.dataset.theme, (name) => styles.getPropertyValue(name));
};

export function ProgressBoard(): React.ReactElement {
  const frame = React.useRef<HTMLIFrameElement>(null);
  const [height, setHeight] = React.useState(420);
  const [theme, setTheme] = React.useState(() => document.documentElement.dataset.theme);
  React.useEffect(() => {
    const send = (message: object) => frame.current?.contentWindow?.postMessage({ jsonrpc: "2.0", ...message }, "*");
    const refuse = (id: number, message: string) => send({ id, error: { code: -32000, message } });
    const hear = async (event: MessageEvent) => {
      if (!frame.current || event.source !== frame.current.contentWindow) return;
      const step = boardStep(event.data as BoardMessage, readContext());
      if (step.kind === "height") setHeight(step.height);
      if (step.kind === "plan") {
        history.replaceState(history.state, "", planAddress(window.location.href, step.topic, step.waits));
        // Рамка доски без своего хранилища: вид плана помнит страница.
        try { localStorage.setItem("herder-plan-view", step.view); } catch { /* запомнится до перезагрузки */ }
      }
      if (step.kind === "reply") {
        send({ id: step.id, result: step.result });
        const asked = new URLSearchParams(window.location.search), topic = asked.get("plan");
        let view: string | null = asked.get("view");
        try { view ??= localStorage.getItem("herder-plan-view"); } catch { /* вид по ширине экрана */ }
        if (topic || view) send({ method: "ui/notifications/tool-input", params: { arguments: { topic, view } } });
      }
      if (step.kind === "refuse") refuse(step.id, step.message);
      if (step.kind === "open") { window.open(step.url, "_blank", "noopener"); send({ id: step.id, result: {} }); }
      if (step.kind !== "call") return;
      try {
        const response = await fetch(step.url, step.init);
        if (response.ok) send({ id: step.id, result: await response.json() });
        else refuse(step.id, failureText(response.status));
      } catch {
        refuse(step.id, "нет связи с пастухом");
      }
    };
    const repaint = new MutationObserver(() => {
      setTheme(document.documentElement.dataset.theme);
      send({ method: "ui/notifications/host-context-changed", params: readContext() });
    });
    repaint.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    window.addEventListener("message", hear);
    // Только теперь: доска здоровается сразу, и без слушателя её приветствие пропало бы.
    if (frame.current) frame.current.srcdoc = page + viewPart + inspectorPart + boardPart + waitsPart;
    return () => { window.removeEventListener("message", hear); repaint.disconnect(); };
  }, []);
  return <iframe ref={frame} title="Общий список дел" sandbox="allow-scripts" style={{ height, colorScheme: theme === "light" ? "light" : "dark" }} />;
}
