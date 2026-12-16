import * as React from "react";
import { createRoot } from "react-dom/client";
import "./app-crash.css";

/** Ключ, под которым панель помнит последнюю открытую сессию. */
export const ACTIVE_SESSION_STORAGE_KEY = "agent-herder.active-session";

/**
 * Модель с маршрутом подключения (`источник/модель`). Среда может прислать
 * `null` вместо строки (так делает ChatGPT), и `.includes` на нём роняет страницу.
 */
export const hasModelSource = (model: unknown): model is string => typeof model === "string" && model.includes("/");

/** Короткое описание сбоя для экрана восстановления: текст ошибки без стека. */
export function describeCrash(error: unknown): string {
  if (error instanceof Error) return error.message.trim() || error.name;
  if (typeof error === "string") return error.trim() || "Неизвестная ошибка";
  return "Неизвестная ошибка";
}

type CrashScreenProps = { message: string; onHome: () => void; onReload: () => void };

/** Экран вместо белой страницы: что сломалось и как выйти. */
export function CrashScreen({ message, onHome, onReload }: CrashScreenProps) {
  return <main className="app-crash" role="alert">
    <h1>Страница не смогла отрисоваться</h1>
    <p>Скорее всего, сломалась открытая сессия. Можно вернуться к списку сессий, панель забудет эту сессию.</p>
    <pre className="app-crash-message">{message}</pre>
    <div className="app-crash-actions">
      <button className="quiet-button" onClick={onHome}>К списку сессий</button>
      <button className="quiet-button" onClick={onReload}>Перезагрузить</button>
    </div>
  </main>;
}

/** Эффект на краю: забыть открытую сессию и уйти на главную. */
function leaveCrashedSession() {
  try { localStorage.removeItem(ACTIVE_SESSION_STORAGE_KEY); } catch { /* хранилище недоступно */ }
  window.location.hash = "";
  window.location.reload();
}

type BoundaryState = { error: unknown; failed: boolean };

/** Ловит ошибку отрисовки, чтобы одна сломанная сессия не давала белый экран. */
export class AppErrorBoundary extends React.Component<{ children: React.ReactNode }, BoundaryState> {
  state: BoundaryState = { error: undefined, failed: false };
  static getDerivedStateFromError(error: unknown): BoundaryState {
    return { error, failed: true };
  }
  componentDidCatch(error: unknown, info: React.ErrorInfo) {
    console.error("BezHarness UI crashed", error, info.componentStack);
  }
  render() {
    if (!this.state.failed) return this.props.children;
    return <CrashScreen message={describeCrash(this.state.error)} onHome={leaveCrashedSession} onReload={() => window.location.reload()} />;
  }
}

/** Точка монтирования панели, всегда под защитой от сбоев отрисовки. */
export function mountApp(app: React.ReactNode) {
  createRoot(document.getElementById("root")!).render(<AppErrorBoundary>{app}</AppErrorBoundary>);
}
