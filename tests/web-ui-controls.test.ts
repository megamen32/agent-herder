import { parseCacheIdentity, storedCopyLabel } from "../src/web-ui/fleet/FleetCabinet.js";
import { readingMarker } from "../src/web-ui/message-activity.js";
import { cacheableChatPage, cacheableChatRow, cacheableMessages } from "../src/web-ui/session-sidebar.js";
import ts from "typescript";
import { cacheableBoard, cacheableLocalDetails, isBoardTaskRead } from "../src/web-ui/session-metadata.js";
import { existsSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { HarnessAutomationSettings } from "../src/web-ui/harness-automation-settings.js";
import { matchesSessionQuery } from "../src/web-ui/session-list.js";
import { DEFAULT_THEME, applyTheme, normalizeTheme, readTheme, writeTheme } from "../src/web-ui/theme.js";
import { currentModelOption, modelSwitchSupported, requestModelChange, shortModelLabel } from "../src/web-ui/model-chip.js";
import {
  acquireCurrentVoiceStream,
  QueueProcessingActionOwner,
  attemptQueueProcessingResume,
  queueProcessingVisible,
  queueProcessingCanResume,
  queueProcessingIntentCanClearOnReadback,
  queueProcessingIntentStorageKey,
  queueProcessingStatusLabel,
  type QueueProcessingState,
} from "../src/web-ui/composer-controls.js";
import { readSessionQueueProcessing, submitSessionQueueProcessing } from "../src/web-ui/fleet/RemoteSessionView.js";

const main = readFileSync(new URL("../src/web-ui/main.tsx", import.meta.url), "utf8");
const inspectorSource = readFileSync(new URL("../src/web-ui/session-activity-panel.tsx", import.meta.url), "utf8");
const automationSettings = readFileSync(new URL("../src/web-ui/harness-automation-settings.tsx", import.meta.url), "utf8");
const sidebar = readFileSync(new URL("../src/web-ui/session-sidebar.tsx", import.meta.url), "utf8");
const codexNavigation = readFileSync(new URL("../src/web-ui/codex-navigation.tsx", import.meta.url), "utf8");
const composerControls = readFileSync(new URL("../src/web-ui/composer-controls.tsx", import.meta.url), "utf8");
const composerStack = readFileSync(new URL("../src/web-ui/composer-queue.tsx", import.meta.url), "utf8");
const serviceTier = readFileSync(new URL("../src/web-ui/service-tier-control.tsx", import.meta.url), "utf8");
const remoteComposer = readFileSync(new URL("../src/web-ui/fleet/RemoteSessionView.tsx", import.meta.url), "utf8");
const polish = readFileSync(new URL("../src/web-ui/interface-polish.css", import.meta.url), "utf8");
const styles = readFileSync(new URL("../src/web-ui/styles.css", import.meta.url), "utf8");
const themeCss = readFileSync(new URL("../src/web-ui/codex-theme.css", import.meta.url), "utf8");
const themeHtml = readFileSync(new URL("../src/web-ui/index.html", import.meta.url), "utf8");

const memoryStorage = () => {
  const map = new Map<string, string>();
  return {
    getItem: (key: string) => map.get(key) ?? null,
    setItem: (key: string, value: string) => { map.set(key, value); },
    removeItem: (key: string) => { map.delete(key); },
  };
};

const queueTarget={hostId:"server-100",harness:"zcode",sessionId:"fixture-session"};
const queueState=(patch:Partial<QueueProcessingState>={}):QueueProcessingState=>({
  ...queueTarget,scope:"session",loaded:true,canResume:true,capability:"setAutoDrain",revision:7,
  autoDrain:false,pendingCount:2,oldestQueueItemId:"oldest",nativeStatus:"completed",...patch,
});

describe("mobile chat and session controls", () => {
  it("keeps only the client chat-page type, not a second server pagination implementation", async () => {
    expect(Object.keys(await import("../src/web/chat-query.js"))).toEqual([]);
    expect(existsSync(new URL("../src/web/session-list-window.ts", import.meta.url))).toBe(false);
    expect(main).toContain('import type {ChatPage} from "../web/chat-query.js"');
    expect(main).toContain('/api/fleet/chats?');
    expect(main).toContain('/api/sessions?panel=1&');
    expect(readFileSync(new URL("../crates/herder-http/src/panel.rs", import.meta.url), "utf8")).toContain('.route("/api/fleet/chats", get(chats::list))');
  });

  it("keeps recovery settings without mounting the retired Herder auto-compact panel", () => {
    expect(automationSettings).toContain('Восстановление сессий');
    expect(main + automationSettings).not.toContain('AutoCompactSettingsPanel');
    expect(main + automationSettings).not.toContain('compact-tab');
    expect(readFileSync(new URL("../crates/herder-http/src/panel/autostart.rs", import.meta.url), "utf8")).not.toContain('/api/session-autocompact');
  });

  it("searches sessions across title, harness, cwd, and preview", () => {
    const session = { id: "abc", harness: "codex", title: "Deploy API", cwd: "/srv/notify", status: "idle", lastActivity: "", lastMessage: "restart worker" };
    expect(matchesSessionQuery(session, "deploy")).toBe(true);
    expect(matchesSessionQuery(session, "NOTIFY")).toBe(true);
    expect(matchesSessionQuery(session, "telegram")).toBe(false);
  });

  it("exposes the required mobile controls", () => {
    expect(sidebar).toContain('aria-label="Найти чат"');
    expect(main).toContain('aria-label="Меню разделов"');
    expect(main).toContain('aria-label="Прокрутить к последним"');
    expect(main).toContain("scrollToBottom");
    expect(main).toContain("chatMenuOpen");
    expect(main).toContain("subagents-panel");
    expect(main).toContain("details.children.length");
    expect(main).toContain("setSessions(rows);");
    expect(main).toContain('aria-label="Прокрутить к последним"');
    expect(composerStack).toContain('label={queueEdit?"Сохранить сообщение очереди":isResumeMode?"Продолжить сессию":"Отправить сообщение"}');
    expect(composerControls).toContain('aria-label={stopping ? (stop?.busy ? "Останавливаю сессию" : "Остановить сессию") : busy ? "Отправляю сообщение" : label}');
    expect(composerStack).toContain('className="send-open-icon"');
    expect(composerStack).toContain('title={queueEdit?"Сохранить изменения в том же сообщении очереди":isResumeMode?"Возобновить работу в той же сессии"');
    expect(main).toContain("details?.children?.length");
    expect(sidebar).toContain("SESSION_LIST_SHOW_COMPLETED_ARIA");
    expect(sidebar).toContain("SESSION_LIST_SHOW_COMPLETED_LABEL");
    expect(main).not.toContain('/api/autopilot/choices?status=pending');
    expect(main).not.toContain('/api/autopilot/choices/select');
    expect(main).toContain('AutopilotChoiceStatus');
    expect(automationSettings).toContain('role="switch"');
    expect(main).toContain('useSessionAutomation(api, activeSession, nativeCapabilities?.autopilot === true)');
    expect(inspectorSource).toContain('"autopilot", Boolean(scope');
    expect(inspectorSource).toContain('aria-label="Автопилот для текущей сессии"');
    expect(inspectorSource).toContain('"session-autostart", Boolean(scope');
    expect(automationSettings).toContain('loadAutocontinueHarnesses(api)');
    expect(inspectorSource).toContain('aria-label="Автопродолжение для текущей сессии"');
    expect(automationSettings).toContain('Где разрешено восстановление');
    expect(automationSettings).toContain('Если автопилот выключен, восстановление после сбоя всё равно работает');
    expect(automationSettings).toContain('aria-label="Общее автопродолжение"');
    expect(automationSettings).toContain('Восстановление после сбоя');
    expect(automationSettings).toContain('После ошибки выполнения');
    expect(automationSettings).toContain('После разрыва соединения');
    expect(automationSettings).toContain('recoverOnFailure');
    expect(automationSettings).toContain('recoverOnDisconnect');
    expect(automationSettings).toContain('явно остановленные человеком');
    expect(inspectorSource).toContain('className="autopilot-control session-autostart-control"');
    expect(automationSettings).toContain('Восстанавливать зависшую работу по таймауту');
    expect(automationSettings).toContain('только после заданного времени без прогресса');
    expect(automationSettings).toContain('Модель автопилота');
    expect(main).toContain('/api/models?harness=');
    expect(automationSettings).toContain('/api/autopilot/policy');
    expect(main).toContain('new EventSource(`/api/events/stream?after=${cursor}`)');
    expect(main).toContain('agent-herder.event-cursor');
    expect(main).toContain('30_000');
    expect(automationSettings).toContain('Общий автопилот');
    expect(automationSettings).toContain('{timeoutMinutes} мин без ответа');
    expect(automationSettings).toContain('Последний запрос пользователя');
    expect(automationSettings).toContain('Последний ответ агента');
    expect(automationSettings).toContain('Почему нужен выбор');
    for (const harness of ["Codex", "Claude Code", "OpenCode", "Hermes"]) expect(automationSettings.slice(automationSettings.indexOf("export const AUTOPILOT_HARNESS_LABELS"))).toContain(harness);
  });

  for (const invalidation of ["session switch", "view unmount"]) {
    it(`stops a late microphone permission result after ${invalidation}`, async () => {
      let resolveRequest!: (stream: MediaStream) => void;
      let current = true;
      let stoppedTracks = 0;
      let recordersCreated = 0;
      let transcriptionRequests = 0;
      const stream = { getTracks: () => [{ stop: () => { stoppedTracks += 1; } }] } as unknown as MediaStream;
      const request = new Promise<MediaStream>((resolve) => { resolveRequest = resolve; });
      const acquiring = acquireCurrentVoiceStream(() => request, () => current);

      current = false;
      resolveRequest(stream);
      const acquired = await acquiring;
      if (acquired) {
        recordersCreated += 1;
        transcriptionRequests += 1;
      }

      expect(acquired).toBeUndefined();
      expect(stoppedTracks).toBe(1);
      expect(recordersCreated).toBe(0);
      expect(transcriptionRequests).toBe(0);
    });
  }

  it("keeps composer submission explicit and offers a deliberate send-mode hold menu", () => {
    expect(main + composerStack).not.toContain("composer-hint");
    expect(main + composerStack).not.toContain(">+ Фото</button>");
    expect(composerStack).toContain('aria-label="Прикрепить изображение"');
    expect(composerStack).toContain('aria-label="Прикрепить файл"');
    expect(composerStack).toContain('aria-label="Прикрепить изображение"');
    expect(composerStack).toContain('className="composer-attachment-menu"');
    expect(composerStack).toContain('<ServiceTierPanel embedded');
    expect(serviceTier).toContain('className="service-tier-spark"');
    expect(composerStack).toContain('void runAction("stop")');
    expect(composerStack).toContain('stop={(activeSession?.status === "running" || sending) ? { busy: stopSending, onStop: () => void runAction("stop") } : undefined}');
    expect(main).toContain('&& activeSession?.status !== "running"');
    expect(composerStack).toContain('effectiveDeliveryMode === "queue" ? "↳" : "↪"');
    expect(main + composerStack).not.toContain('className="stop-button composer-stop" aria-label={stopSending ?');
    expect(composerControls).toContain('className={`send-button ${stopping ? "stop-button composer-stop" : ""} ${className}`}');
    expect(composerControls).toContain('send-stop-icon');
    expect(composerControls).toContain('aria-label={stopping ? (stop?.busy ? "Останавливаю сессию" : "Остановить сессию")');
    expect(composerStack).toContain("isComposerSubmitShortcut(event)");
    expect(composerControls).toMatch(/\/mac\|iphone\|ipad\|ipod\/i\.test\(os\) \? event\.metaKey : event\.ctrlKey/);
    expect(composerControls).toContain("}, 550);");
    expect(composerControls).toContain('role="dialog"');
    expect(composerControls).toContain('aria-label="Выберите режим отправки"');
    expect(composerControls).toContain("onSend(mode)");
    expect(composerStack).toContain("<ComposerSendControl");
    expect(composerStack).toContain("<VoiceComposerControl");
    expect(remoteComposer).toContain("isComposerSubmitShortcut(e)");
    expect(remoteComposer).toContain("<ComposerSendControl");
    expect(remoteComposer).toContain("<VoiceComposerControl");
    expect(remoteComposer).not.toContain("composer-hint");
    expect(styles).toContain(".composer-send-mode-menu");
    expect(composerControls).toContain('form.append("audio", blob, `voice-input.${extension}`)');
    expect(composerControls).toContain('fetch("/api/composer/transcription"');
    expect(composerControls).toContain("onTranscript(body.text.trim(), key)");
    expect(composerControls).toContain("discard.current = true;");
    expect(composerControls).toContain('className="composer-voice-error" role="alert"');
    expect(main).not.toContain('sendMessage(transcript)');
    expect(remoteComposer).toContain('setText(current=>current?');
  });

  it("shows every automation control supported by the active harness", () => {
    const headerStart = sidebar.indexOf('<div className="header-actions">');
    const headerEnd = sidebar.indexOf("</header>", headerStart);
    const header = sidebar.slice(headerStart, headerEnd);
    // Один список настроек на весь экран: и меню чата, и шестерёнка в шапке.
    const menuStart = main.indexOf('const chatMenuContent = (');
    const menuEnd = main.indexOf("const clearSessionFilters", menuStart);
    const menu = main.slice(menuStart, menuEnd);

    expect(headerStart).toBeGreaterThan(-1);
    expect(menuStart).toBeGreaterThan(-1);
    expect(automationSettings).toContain('const AUTOCONTINUE_HARNESSES = new Set<string>(AUTOCONTINUE_HARNESS_IDS)');
    expect(header).toContain('aria-label="Панель чата"');
    expect(main).toContain('className="chat-menu nav-flyout"');
    for (const label of ['>Машины<', '>Задачи<', '>Статистика<', '>Автопилот<', '>Автопродолжение<']) expect(header).not.toContain(label);
    expect(menu).toContain('"Автопродолжение", activeAutocontinueEnabled ? "включено" : "выключено"');
    expect(menu).toContain('"Автопилот", activeAutopilotEnabled ? "включён" : "выключен"');
    expect(main).toContain('<div className="chat-menu nav-flyout" aria-label="Меню разделов"><button type="button" className="chat-menu-close"');
    expect(main).toContain('{chatMenuContent}</div>}');
    expect(sidebar).toContain('settingsMenu={chatMenuContent}');
  });

  it("puts live agent activity immediately above the composer and session automation in the inspector", () => {
    const activityStart = composerStack.indexOf('className={`activity-line activity-');
    const composerStart = composerStack.indexOf('<form className="composer"', activityStart);

    expect(activityStart).toBeGreaterThan(-1);
    expect(activityStart).toBeLessThan(composerStart);
    expect(composerStack.slice(activityStart, composerStart)).toContain('role="status"');
    expect(composerStack.slice(activityStart, composerStart)).toContain('aria-live="polite"');
    const appComposerStart = main.indexOf('<ComposerStack data=');
    const inspectorStart = main.indexOf('<SessionInspector data=');
    expect(appComposerStart).toBeGreaterThan(-1);
    expect(inspectorStart).toBeGreaterThan(appComposerStart);
    expect(inspectorSource.slice(inspectorSource.indexOf('<aside className="inspector-pane"'))).toContain('className="autopilot-control session-autostart-control"');
    expect(automationSettings.slice(automationSettings.indexOf('if (section === "autocontinue")'), automationSettings.indexOf("if (!draft)"))).not.toContain("session-autostart-control");
    expect(styles).toContain('.composer-stack { position: relative; width: min(860px, calc(100% - 40px)); margin: 0 auto 22px;');
  });

  it("keeps per-session switches available for every supported capability", () => {
    const inspectorStart = inspectorSource.indexOf('<aside className="inspector-pane"');
    const inspector = inspectorSource.slice(inspectorStart);

    expect(inspector).toContain("autopilotSession && <div");
    expect(inspector).toContain('aria-label="Автопилот для текущей сессии"');
    expect(inspector).toContain('aria-label="Автопродолжение для текущей сессии"');
    expect(inspector).not.toContain('aria-label={`Автопилот для сессии ${activeSession.id}`}');
    expect(inspector).not.toContain("autopilot-policy-disabled");
  });

  it("keeps automation modes discoverable on mobile with their current state", () => {
    expect(main).toContain('React.useState(() => initialPanelLayout(window.location.search,window.self!==window.top))');
    expect(main).toContain('writePanelLayout(layout)');
    expect(main).toContain('{chatMenuOpen && <div className="chat-menu nav-flyout"');
    expect(polish).toContain('.header-actions .desktop-chat-menu, .header-actions .session-inspector-button { display: grid; }');
    expect(styles).toContain('@media (max-width: 900px)');
    expect(main).not.toContain('inspector-scrim');
    expect(styles).not.toContain('.inspector-pane { display: flex; flex-direction: column; position: fixed;');
  });

  it("keeps the existing chat menu available throughout mobile and tablet widths", () => {
    const tablet = polish.slice(polish.indexOf("@media (max-width: 900px)"), polish.indexOf("@media (max-width: 600px)"));
    expect(tablet).toMatch(/\.header-actions \.desktop-chat-menu\s*\{\s*display:\s*grid;/);
    const listCss = readFileSync(new URL("../src/web-ui/session-sidebar.css", import.meta.url), "utf8");
    const listPhone = listCss.slice(listCss.indexOf("@media(max-width:900px)"));
    expect(listPhone).toMatch(/\.chat-filter-toggle\s*\{\s*min-height:44px;/);
    expect(listPhone).toMatch(/\.session-search input\s*\{\s*min-height:44px;/);
  });

  it("addresses focus-group ambiguity around scope, saving, and the active timeout", () => {
    expect(automationSettings).toContain("Настроить текущую сессию");
    expect(automationSettings).toContain("переопределяет общую только для этой сессии");
    expect(inspectorSource).toContain("Нажатие создаст исключение только для этой сессии и применится сразу");
    expect(automationSettings).toContain("Модель сохранится общей кнопкой");
    expect(automationSettings).toContain("Сохранить настройки автопилота");
    expect(automationSettings).toContain("Текущие настройки загружены");
    expect(automationSettings).toContain("Сначала действует настройка конкретной сессии");
    expect(automationSettings).toContain("Если автопилот выключен, восстановление после сбоя всё равно работает");
    expect(automationSettings).toContain("Карточка заранее покажет варианты и рекомендацию");
    expect(inspectorSource).toContain("выключен в общих настройках сред");
    expect(automationSettings).toContain("Закрытие оставит их в форме до сохранения или перезагрузки страницы");
    expect(main + automationSettings).not.toContain("Доступно моделей:");
    expect(main + automationSettings).not.toContain("Сохранить модель");
    expect(main + automationSettings).not.toContain("30 минут без ответа (сейчас");
  });

  it("keeps automation dialogs and long settings usable", () => {
    expect(automationSettings).toContain('role="dialog" aria-modal="true" aria-label={title}');
    expect(main).toContain('const trapFocus = (event: KeyboardEvent) => {');
    expect(main).toContain('summary, [href]');
    expect(main).toContain('element.getClientRects().length > 0');
    expect(automationSettings).toContain('openSessionInspector(automationSettings === "autocontinue" ? "autocontinue" : "autopilot")');
    expect(main).toContain('if (sessionSettingsReturn) setAutomationSettings(sessionSettingsReturn)');
    expect(automationSettings).toContain('className="settings-save-row settings-footer"');
    expect(automationSettings).toContain('className="settings-advanced"');
    expect(styles).toContain('.settings-footer { position: sticky;');
  });

  it("opens automation from every top-level view and explains harness capability limits", () => {
    expect(automationSettings).toContain('Для ${AUTOPILOT_HARNESS_LABELS[activeSession.harness as AutopilotHarness]} эта функция недоступна.');
    expect(main).toContain('<span className="chat-menu-section">Вид переписки</span>');
    expect(main).toContain('<span className="chat-menu-section">Автоматизация</span>');
    expect(main).toContain('<span className="chat-menu-section">Разделы</span>');
  });

  it("keeps mobile back title and actions in one compact row", () => {
    expect(styles).toContain('grid-template-areas: "back heading actions"');
    expect(styles).toContain('.chat-header .chat-heading { grid-area: heading;');
    expect(styles).toContain('.header-actions .automation-setting-button { display: none; }');
    expect(styles).toContain('.load-timings { display: none; }');
  });

  it("opens a session deep link directly in the mobile chat", () => {
    expect(main).toContain('readSessionFromHash() ? "chat" : "sessions"');
    expect(main).toContain('window.addEventListener("hashchange", followHash)');
    expect(main).toMatch(/setMobileView\(key.*\? "chat" : "sessions"\)/);
    expect(main).toContain('window.removeEventListener("hashchange", followHash)');
  });

  it("uses plain Russian for user-facing automation settings", () => {
    expect(automationSettings).toContain("Это общий переключатель");
    expect(automationSettings).toContain("BezHarness не снимает закрепление после завершения");
    expect(automationSettings).toContain("после подтверждённой ошибки");
    expect(automationSettings).toContain("ожидание ответа или разрешения человека");
    expect(automationSettings).toContain("Автопилот решает");
    expect(automationSettings).toContain("рекомендованный разрешённый шаг");
    for (const jargon of ["глобальный master", "этот pin", "Judge решает", "рекомендованный Judge вариант", "native process/turn", "Наследуется от harness policy", "Наследовать policy"]) {
      expect(main + automationSettings).not.toContain(jargon);
    }
  });

  it("keeps mobile settings descriptions readable", () => {
    expect(styles).toContain('.global-autopilot-head p, .autopilot-state-banner span, .harness-option small, .settings-help, .timeout-setting small, .runtime-settings-grid label small, .autopilot-control small, .settings-save-row > span');
    expect(styles).toContain('color: var(--text-2); font-size: var(--text-sm); line-height: 1.5;');
  });

  it("keeps autocontinue and autopilot mutations on separate endpoints and state", () => {
    const autopilotHandler = automationSettings.slice(automationSettings.indexOf("const saveAutopilotPolicy = async ("), automationSettings.indexOf("const toggleContinuationHarness = async"));
    const autocontinueHandler = automationSettings.slice(automationSettings.indexOf("const toggleContinuationHarness = async"), automationSettings.indexOf("const loadRuntimeModels = React.useCallback"));
    const globalAutocontinueHandler = automationSettings.slice(automationSettings.indexOf("const toggleGlobalContinuation = async"), automationSettings.indexOf("const saveRuntimeSettings = async"));

    expect(autopilotHandler).toContain("/api/autopilot/policy");
    expect(autopilotHandler).not.toContain("/api/session-autostart/harnesses/");
    expect(autocontinueHandler).toContain("saveAutocontinueHarness(api, harness, !current.enabled)");
    expect(autocontinueHandler).not.toContain("/api/autopilot/policy");
    expect(globalAutocontinueHandler).toContain('"/api/session-autostart"');
    expect(globalAutocontinueHandler).not.toContain("/api/autopilot/policy");
  });

  it("exposes active-session pinning as an autocontinue setting", () => {
    const autocontinue = automationSettings.slice(automationSettings.indexOf('if (section === "autocontinue")'), automationSettings.indexOf("if (!draft)"));

    expect(autocontinue).toContain("Сразу закреплять активные сессии");
    expect(autocontinue).toContain("pinActiveSessions");
    expect(autocontinue).toContain("BezHarness не снимает закрепление после завершения");
    expect(automationSettings.slice(automationSettings.indexOf("const saveRuntimeSettings = async"))).toContain("pinActiveSessions: runtimeSettingsDraft.pinActiveSessions ?? true");
  });

  it("limits autocontinue to same-session crash recovery and preserves hidden legacy values", () => {
    const autocontinue = automationSettings.slice(automationSettings.indexOf('if (section === "autocontinue")'), automationSettings.indexOf("if (!draft)"));
    const runtimeSave = automationSettings.slice(automationSettings.indexOf("const saveRuntimeSettings = async"), automationSettings.indexOf("const editAutopilotPolicy"));

    expect(autocontinue).toContain("recoverOnFailure: event.target.checked");
    expect(autocontinue).toContain("recoverOnDisconnect: event.target.checked");
    for (const text of ["runtimeDraft.watchdogEnabled ?? false", "runtimeDraft.recoverWithinMinutes ?? 60"]) expect(autocontinue).toContain(text);
    expect(autocontinue).toContain("Завершённые и работающие сессии");
    expect(autocontinue).not.toContain("Продолжить задачу в новой сессии");
    expect(autocontinue).not.toContain("MiniMax проверяет оборванные задачи");
    expect(autocontinue).not.toContain("Модель автопродолжения");
    expect(runtimeSave).toContain("recoverOnFailure: runtimeSettingsDraft.recoverOnFailure ?? true");
    expect(runtimeSave).toContain("recoverOnDisconnect: runtimeSettingsDraft.recoverOnDisconnect ?? true, recoverWithinMinutes: runtimeSettingsDraft.recoverWithinMinutes");
    expect(runtimeSave).toContain("rolloverExpiredCache: runtimeSettingsDraft.rolloverExpiredCache ?? false");
    expect(runtimeSave).toContain("movePinnedOnRollover: runtimeSettingsDraft.movePinnedOnRollover ?? false");
  });

  it("loads autocontinue independently when the autopilot policy endpoint fails", () => {
    expect(automationSettings).toContain("Promise.allSettled");
    expect(automationSettings).toContain("setContinuationHarnessError(continuationResult.reason");
    expect(automationSettings).toContain("setRuntimeSettingsError(runtimeResult.reason");
    expect(automationSettings.indexOf('if (section === "autocontinue")')).toBeLessThan(automationSettings.indexOf("if (!draft)"));
  });

  it("uses quick detail refreshes for SSE instead of continuously rehydrating full history", () => {
    const streamStart = main.indexOf("const stream = new EventSource");
    const streamEnd = main.indexOf("React.useLayoutEffect", streamStart);
    const streamEffect = main.slice(streamStart, streamEnd);

    expect(main).toContain("loadDetails(activeKey, false, false, true)");
    expect(streamEffect).not.toContain("?limit=50");
  });
});

describe("shared queue-processing control state machine",()=>{
 it("stays out of the way while there is nothing to tell or to press",()=>{
  expect(queueProcessingVisible({unresolved:false})).toBe(false);
  expect(queueProcessingVisible({pendingCount:0,unresolved:false})).toBe(false);
  expect(queueProcessingVisible({pendingCount:2,unresolved:false})).toBe(true);
  expect(queueProcessingVisible({message:"Готово",unresolved:false})).toBe(true);
  expect(queueProcessingVisible({unresolved:true})).toBe(true);
 });
 it("has a shared compact control style for both composer surfaces",()=>{
  expect(composerControls).toContain("export function QueueProcessingControl");
  expect(styles).toContain(".queue-processing-control");
  expect(composerControls).toContain('aria-label="Обработка очереди этой сессии"');
  expect(composerControls).toContain("queueProcessingStatusLabel(state.nativeStatus)");
  expect(composerControls).toContain("if (!isCurrent()) return;");
  expect(composerControls).not.toContain("Настройка очереди сохранена для этой сессии и следующих сообщений");
  expect(composerStack).toContain("<QueueProcessingControl target={{hostId:activeSession.hostId");
  expect(remoteComposer).toContain("<QueueProcessingControl target={{hostId:captured.hostId");
  expect(composerStack).toContain("readState={readSessionQueueProcessing} resume={submitSessionQueueProcessing}");
  expect(remoteComposer).toContain("readState={readSessionQueueProcessing} resume={submitSessionQueueProcessing}");
 });

 it("invalidates async UI completions when the selected session changes or the control unmounts",()=>{
  const owner=new QueueProcessingActionOwner("host-a\0zcode\0session-a");
  const first=owner.capture();
  expect(owner.isCurrent(first)).toBe(true);
  owner.setTarget("host-b\0zcode\0session-b");
  expect(owner.isCurrent(first)).toBe(false);
  const second=owner.capture();
  owner.dispose();
  expect(owner.isCurrent(second)).toBe(false);
 });

 it("shows translated concise native status labels",()=>{
  expect(queueProcessingStatusLabel("completedSuccess")).toBe("завершено");
  expect(queueProcessingStatusLabel("completedInterrupted")).toBe("прервано");
  expect(queueProcessingStatusLabel("unexpected-v4-state")).toBe("не сообщён");
 });

 it("enables only for a fresh exact loaded session with pending work and the V4 capability",()=>{
  const good=queueState();
  expect(queueProcessingCanResume(good,queueTarget,false)).toBe(true);
  expect(queueProcessingCanResume({...good,loaded:false},queueTarget,false)).toBe(false);
  expect(queueProcessingCanResume({...good,scope:"harness"},queueTarget,false)).toBe(false);
  expect(queueProcessingCanResume({...good,capability:undefined},queueTarget,false)).toBe(false);
  expect(queueProcessingCanResume({...good,autoDrain:true},queueTarget,false)).toBe(true);
  expect(queueProcessingCanResume({...good,pendingCount:0},queueTarget,false)).toBe(false);
  expect(queueProcessingCanResume(good,{...queueTarget,hostId:"server-44"},false)).toBe(false);
  expect(queueProcessingCanResume(good,queueTarget,true)).toBe(false);
 });

 it("refreshes a changed revision and never retries the stale CAS",async()=>{
  const storage=memoryStorage();let sends=0;let reads=0;
  const result=await attemptQueueProcessingResume({target:queueTarget,displayedState:queueState(),storage,makeInputId:()=>"intent-stale",
   readState:async()=>{reads++;return {available:true,state:queueState({revision:8})};},
   resume:async()=>{sends++;return {inputId:"intent-stale",status:"accepted"};}});
  expect(result).toMatchObject({kind:"stale",state:{revision:8}});
  expect(reads).toBe(1);expect(sends).toBe(0);
  expect(storage.getItem(queueProcessingIntentStorageKey(queueTarget))).toBeNull();
 });

 it("keeps one unknown inputId and blocks every automatic replay",async()=>{
  const storage=memoryStorage();let sends=0;
  const callbacks={readState:async()=>({available:true as const,state:queueState()}),resume:async(_target:typeof queueTarget,request:{inputId:string;expectedRevision:number})=>{sends++;expect(request).toEqual({inputId:"intent-unknown",expectedRevision:7});return {inputId:request.inputId,status:"unknown" as const};}};
  const first=await attemptQueueProcessingResume({target:queueTarget,displayedState:queueState(),storage,makeInputId:()=>"intent-unknown",...callbacks});
  const second=await attemptQueueProcessingResume({target:queueTarget,displayedState:queueState(),storage,makeInputId:()=>"new-must-not-exist",...callbacks});
  expect(first.kind).toBe("unknown");expect(second).toMatchObject({kind:"unknown",inputId:"intent-unknown"});
  expect(sends).toBe(1);
  expect(storage.getItem(queueProcessingIntentStorageKey(queueTarget))).toContain('"inputId":"intent-unknown"');
 });

 it("write-ahead stores the CAS revision before POST so a reload can reconcile it",async()=>{
  const storage=memoryStorage();let beforePost:any;
  const result=await attemptQueueProcessingResume({target:queueTarget,displayedState:queueState({revision:11}),storage,makeInputId:()=>"intent-reload",
   readState:async()=>({available:true,state:queueState({revision:11})}),
   resume:async(_target,request)=>{beforePost=JSON.parse(storage.getItem(queueProcessingIntentStorageKey(queueTarget))||"{}");expect(request.expectedRevision).toBe(11);return{inputId:request.inputId,status:"unknown" as const};}});
  expect(result.kind).toBe("unknown");
  expect(beforePost).toMatchObject({inputId:"intent-reload",status:"pending",expectedRevision:11});
  expect(queueProcessingIntentCanClearOnReadback(beforePost,queueState({revision:12}))).toBe(true);
 });

 it("does not POST after the selected target changes while fresh state is loading",async()=>{
  const storage=memoryStorage();let current=true,writes=0;
  const result=await attemptQueueProcessingResume({target:queueTarget,displayedState:queueState(),storage,makeInputId:()=>"intent-switch-read",
   isCurrent:()=>current,
   readState:async()=>{current=false;return{available:true as const,state:queueState()};},
   resume:async()=>{writes++;return{inputId:"intent-switch-read",status:"accepted" as const,state:queueState({autoDrain:true,revision:8})};}} as any);
  expect(result.kind).toBe("not-ready");expect(writes).toBe(0);
  expect(storage.getItem(queueProcessingIntentStorageKey(queueTarget))).toBeNull();
 });

 it("does not publish an old target result after the target changes during POST",async()=>{
  const storage=memoryStorage();let current=true,writes=0;
  const result=await attemptQueueProcessingResume({target:queueTarget,displayedState:queueState({revision:11}),storage,makeInputId:()=>"intent-switch-post",
   isCurrent:()=>current,
   readState:async()=>({available:true as const,state:queueState({revision:11})}),
   resume:async(_target,request)=>{writes++;current=false;return{inputId:request.inputId,status:"accepted" as const,state:queueState({autoDrain:true,revision:12})};}} as any);
  expect(result.kind).toBe("not-ready");expect(writes).toBe(1);
  expect(storage.getItem(queueProcessingIntentStorageKey(queueTarget))).toContain('"inputId":"intent-switch-post"');
 });

 it("does not call native action for unloaded or unsupported scope",async()=>{
  const storage=memoryStorage();let sends=0;
  const result=await attemptQueueProcessingResume({target:queueTarget,displayedState:queueState(),storage,
   readState:async()=>({available:true,state:queueState({loaded:false,canResume:false,reason:"Сессия не загружена."})}),
   resume:async()=>{sends++;return {inputId:"unused",status:"accepted"};}});
  expect(result.kind).toBe("not-ready");expect(result.message).toContain("Сессия не загружена");expect(sends).toBe(0);
  expect(storage.getItem(queueProcessingIntentStorageKey(queueTarget))).toBeNull();
 });

 it("labels preference readback separately from a confirmed native start",async()=>{
  const storage=memoryStorage();
  const attempt=await attemptQueueProcessingResume({target:queueTarget,displayedState:queueState(),storage,makeInputId:()=>"intent-accepted",
   readState:async()=>({available:true,state:queueState()}),
   resume:async(_target,request)=>({inputId:request.inputId,status:"accepted",state:queueState({autoDrain:true,revision:8})})});
  expect(attempt.kind).toBe("accepted");
  expect(attempt.message).toBe("Команда принята. Запуск сообщения пока не подтверждён.");
  expect(attempt.message).not.toMatch(/доставлено|сообщение отправлено/i);
  expect(storage.getItem(queueProcessingIntentStorageKey(queueTarget))).toContain('"inputId":"intent-accepted"');
  expect(storage.getItem(queueProcessingIntentStorageKey(queueTarget))).toContain('"status":"accepted"');
  expect(queueProcessingIntentCanClearOnReadback({inputId:"intent-accepted",status:"accepted",acceptedRevision:8},queueState({revision:8}))).toBe(false);
  expect(queueProcessingIntentCanClearOnReadback({inputId:"intent-accepted",status:"accepted",acceptedRevision:8},queueState({revision:7}))).toBe(false);
  expect(queueProcessingIntentCanClearOnReadback({inputId:"intent-accepted",status:"accepted",acceptedRevision:8},queueState({revision:9}))).toBe(true);
 });

 it("locks an accepted response whose native revision regresses behind the pre-write read",async()=>{
  const storage=memoryStorage();let writes=0;
  const result=await attemptQueueProcessingResume({target:queueTarget,displayedState:queueState({revision:9}),storage,makeInputId:()=>"intent-regressed",
   readState:async()=>({available:true,state:queueState({revision:9})}),
   resume:async(_target,request)=>{writes++;return{inputId:request.inputId,status:"accepted",state:queueState({autoDrain:true,revision:8})};}});
  expect(result.kind).toBe("unknown");expect(result.message).toContain("readback");
  const firstIntent=storage.getItem(queueProcessingIntentStorageKey(queueTarget));
  expect(firstIntent).toContain('"inputId":"intent-regressed"');expect(firstIntent).toContain('"status":"unknown"');
  const repeat=await attemptQueueProcessingResume({target:queueTarget,displayedState:queueState({revision:9}),storage,readState:async()=>({available:true,state:queueState({revision:9})}),resume:async()=>{writes++;return{inputId:"bad",status:"accepted"};}});
  expect(repeat).toMatchObject({kind:"unknown",inputId:"intent-regressed"});expect(writes).toBe(1);
 });

 it("reads exact-session ZCode queue state and reports HumanStop without offering an action",async()=>{
  const fetcher=async(input:RequestInfo|URL,init?:RequestInit)=>{
   expect(String(input)).toBe("/api/sessions/zcode/fixture-session/queue-processing?hostId=server-100");
   expect(init?.method).toBeUndefined();
   return new Response(JSON.stringify({target:queueTarget,state:{autoDrain:true,baseRevision:7,pendingCount:2,oldestQueueItemId:"oldest",nativeState:"completedSuccess",loaded:true,capability:"setAutoDrain"},canResume:true,humanStopHeld:false}),{status:200});
  };
  const read=await readSessionQueueProcessing(queueTarget,fetcher as typeof fetch);
  expect(read).toMatchObject({available:true,state:{hostId:"server-100",harness:"zcode",sessionId:"fixture-session",revision:7,autoDrain:true,canResume:true,scope:"session"}});
  const held=await readSessionQueueProcessing(queueTarget,async()=>new Response(JSON.stringify({target:queueTarget,state:null,canResume:false,humanStopHeld:true,error:"HumanStop удерживает очередь."}),{status:200}) as Response);
  expect(held).toMatchObject({available:false,reason:"HumanStop удерживает очередь."});
 });

 it("posts once with exact target/CAS and polls the existing durable job without claiming input start",async()=>{
  let posts=0,gets=0;
  const fetcher=async(input:RequestInfo|URL,init?:RequestInit)=>{
   if(init?.method==="POST"){
    posts++;
    expect(String(input)).toBe("/api/sessions/zcode/fixture-session/queue-processing?hostId=server-100");
    expect(JSON.parse(String(init.body))).toEqual({hostId:"server-100",inputId:"resume-once",expectedRevision:7});
    return new Response(JSON.stringify({target:queueTarget,inputId:"resume-once",state:"queued",nonRetryable:false,job:{id:"job-1",state:"queued",resultRef:"herder://jobs/job-1"}}),{status:202});
   }
   gets++;
   expect(String(input)).toBe("/api/jobs/job-1?hostId=server-100&harness=zcode&sessionId=fixture-session&inputId=resume-once");
   return new Response(JSON.stringify({job:{id:"job-1",state:"completed",result:{ok:true,status:"accepted",inputId:"resume-once",state:{autoDrain:true,baseRevision:8,pendingCount:2,oldestQueueItemId:"oldest",nativeState:"completedSuccess",loaded:true,capability:"setAutoDrain"}}}}),{status:200});
  };
  const result=await submitSessionQueueProcessing(queueTarget,{inputId:"resume-once",expectedRevision:7},{fetcher:fetcher as typeof fetch,pause:async()=>{},maxWaitMs:1000});
  expect(result).toMatchObject({inputId:"resume-once",status:"accepted",state:{revision:8,autoDrain:true}});
  expect(result.nativeInputActuallyStarted).toBeUndefined();
  expect(posts).toBe(1);expect(gets).toBe(1);
 });

 it("locks a terminal HTTP 200 UNKNOWN submission without polling or posting again",async()=>{
  let posts=0,gets=0;
  const fetcher=async(_input:RequestInfo|URL,init?:RequestInit)=>{
   if(init?.method!=='POST'){gets++;return new Response('{}',{status:404});}
   posts++;
   return new Response(JSON.stringify({target:queueTarget,inputId:"resume-unknown",state:"unknown",nonRetryable:true,error:"Ответ владельца не подтверждён."}),{status:200});
  };
  const storage=memoryStorage();
  const first=await attemptQueueProcessingResume({target:queueTarget,displayedState:queueState(),storage,makeInputId:()=>"resume-unknown",
   readState:async()=>({available:true,state:queueState()}),resume:(target,request)=>submitSessionQueueProcessing(target,request,{fetcher:fetcher as typeof fetch,pause:async()=>{},maxWaitMs:1000})});
  const second=await attemptQueueProcessingResume({target:queueTarget,displayedState:queueState(),storage,makeInputId:()=>"must-not-regenerate",
   readState:async()=>({available:true,state:queueState()}),resume:(target,request)=>submitSessionQueueProcessing(target,request,{fetcher:fetcher as typeof fetch,pause:async()=>{},maxWaitMs:1000})});
  expect(first.kind).toBe("unknown");expect(second).toMatchObject({kind:"unknown",inputId:"resume-unknown"});
  expect(posts).toBe(1);expect(gets).toBe(0);
 });
});

describe("две темы оформления", () => {
  it("применяет тему до первой отрисовки, чтобы не было вспышки", () => {
    expect(themeHtml).toContain("agent-herder.theme");
    expect(themeHtml).toContain("document.documentElement.dataset.theme");
    expect(themeHtml.indexOf("dataset.theme")).toBeLessThan(themeHtml.indexOf("/main.tsx"));
  });

  it("по умолчанию тёмная, светлая сохраняется в agent-herder.theme", () => {
    expect(DEFAULT_THEME).toBe("dark");
    expect(normalizeTheme("light")).toBe("light");
    expect(normalizeTheme("dark")).toBe("dark");
    expect(normalizeTheme(null)).toBe("dark");
    expect(normalizeTheme("мусор")).toBe("dark");
    const storage = memoryStorage();
    expect(readTheme(storage)).toBe("dark");
    writeTheme(storage, "light");
    expect(storage.getItem("agent-herder.theme")).toBe("light");
    expect(readTheme(storage)).toBe("light");
    // возврат к значению по умолчанию не оставляет мусорный ключ
    writeTheme(storage, "dark");
    expect(storage.getItem("agent-herder.theme")).toBeNull();
  });

  it("переключение меняет только атрибут документа — без перезагрузки и без запроса данных", () => {
    const root = { dataset: {} as DOMStringMap };
    applyTheme(root, "light");
    expect(root.dataset.theme).toBe("light");
    expect(main).toContain("applyTheme(document.documentElement, next)");
    expect(main).toContain("writeTheme(window.localStorage, next)");
  });

  it("не оставляет цветов, зашитых мимо переменных, — иначе часть интерфейса не переключится", () => {
    // цветом темы считается только hex/rgba в правиле, вне комментария и вне строки с переменной
    const offenders = themeCss.replace(/\/\*[\s\S]*?\*\//g, "").split("\n")
      .map((line, index) => ({ number: index + 1, line }))
      .filter(({ line }) => /#[0-9a-fA-F]{3,8}\b|rgba?\(/.test(line))
      .filter(({ line }) => !line.trimStart().startsWith("--"));
    expect(offenders.map(({ number, line }) => `${number}: ${line.trim()}`)).toEqual([]);
    // статусы очереди отправки тоже переведены на переменные темы
    expect(styles).not.toContain("#ff8f8f");
    expect(styles).toContain(".composer-outbox-entry.status-delivered .composer-outbox-status { color: var(--status-done); }");
    expect(main).toContain("className=\"theme-choice\"");
  });
});

describe("чип модели в композере", () => {
  it("подписан коротким именем и помечает отсутствие явного выбора", () => {
    expect(shortModelLabel("anthropic.MiniMax-M3.1-Flash")).toBe("MiniMax-M3.1-Flash");
    // точка внутри имени модели значима: версия не отбрасывается
    expect(shortModelLabel("gpt-6.1-sol")).toBe("gpt-6.1-sol");
    expect(shortModelLabel(undefined)).toBe("Модель по умолчанию");
    expect(composerStack).toContain("по умолчанию");
    expect(composerStack).toContain('aria-label="Выбрать модель"');
  });

  it("прячет чип у харнесса, который не умеет менять модель", () => {
    const adapters = [
      { id: "codex", active: true, capabilities: { modelSwitch: true } },
      { id: "fast-agent", active: true, capabilities: { modelSwitch: false } },
      { id: "qoder", active: false, capabilities: { modelSwitch: true } },
    ];
    expect(modelSwitchSupported(adapters, "codex")).toBe(true);
    expect(modelSwitchSupported(adapters, "fast-agent")).toBe(false);
    expect(modelSwitchSupported(adapters, "qoder")).toBe(false);
    expect(modelSwitchSupported(adapters, undefined)).toBe(false);
    expect(main).toContain("modelSwitchSupported(harnessAdapters, activeSession.harness)");
    expect(composerStack).toContain("{modelSwitchHarness && <button type=\"button\" className={`composer-model");
  });

  it("берёт список моделей харнесса и отмечает текущий выбор", () => {
    expect(currentModelOption("gpt-6.1-sol", ["gpt-6.1-sol", "o3"])).toBe("gpt-6.1-sol");
    expect(currentModelOption("нет-в-списке", ["gpt-6.1-sol"])).toBeUndefined();
    expect(currentModelOption(undefined, ["gpt-6.1-sol"])).toBeUndefined();
    expect(main).toContain("`/api/models?harness=${encodeURIComponent(harness)}`");
  });

  it("различает успех, отказ адаптера и сетевой сбой", async () => {
    const ok = await requestModelChange(async () => new Response(JSON.stringify({ ok: true }), { status: 200 }), "codex", "s1", "o3");
    expect(ok).toEqual({ ok: true });

    const rejected = await requestModelChange(async () => new Response(JSON.stringify({ ok: false, error: "модель не поддерживается" }), { status: 502 }), "codex", "s1", "o3");
    expect(rejected.ok).toBe(false);
    expect(rejected.ok === false && rejected.message).toContain("модель не поддерживается");

    const broken = await requestModelChange(async () => { throw new Error("network down"); }, "codex", "s1", "o3");
    expect(broken.ok).toBe(false);
    expect(main).toContain("Не удалось сменить модель:");
    expect(main).toContain("Не удалось загрузить список моделей:");
  });
});


it("keeps wide chat work-target controls clickable inside the transparent header overlay", () => {
  const wide = styles.slice(styles.indexOf("@container chat-pane (min-width: 1200px)"));
  expect(wide).toMatch(/\.chat-header-chat:not\(\.chat-header-noactive\)\s*\{[^}]*pointer-events:\s*none/);
  expect(wide).toMatch(/\.chat-header-chat:not\(\.chat-header-noactive\) \.work-target\s*\{[^}]*pointer-events:\s*auto/);
  expect(wide).toMatch(/\.header-actions\s*\{[^}]*pointer-events:\s*auto/);
});

// UI wire contracts must be declarations at the consuming boundary, not
// imports from the former server-side implementation. Runtime consumers are
// exercised above and in the existing fleet/composer/transcript fixtures.
it("imports shared UI contracts only as types from the UI boundary", () => {
  const root = new URL("../src/", import.meta.url);
  const ast = (file: string) => ts.createSourceFile(file, readFileSync(new URL(file, root), "utf8"), ts.ScriptTarget.Latest, true);
  const importedType = (file: string, symbol: string, from: string) => ast(file).statements.some(node => {
    if (!ts.isImportDeclaration(node) || !ts.isStringLiteral(node.moduleSpecifier) || node.moduleSpecifier.text !== from) return false;
    const clause = node.importClause, bindings = clause?.namedBindings;
    return !!bindings && ts.isNamedImports(bindings) && bindings.elements.some(part => (part.propertyName ?? part.name).text === symbol && (clause?.isTypeOnly || part.isTypeOnly));
  });
  expect(importedType("web-ui/main.tsx", "AutopilotHarness", "./harness-automation-settings.js")).toBe(true);
  for (const [file, symbol, from] of [
    ["web-ui/fleet/client.ts", "SessionInventoryPage", "./FleetCabinet.js"],
    ["web-ui/fleet/session-directory.ts", "InventorySession", "./FleetCabinet.js"],
    ["web-ui/fleet/use-directory.ts", "InventorySession", "./FleetCabinet.js"],
    ["web-ui/composer-delivery.ts", "UploadedImage", "./composer-queue.js"],
    ["web-ui/main.tsx", "UploadedImage", "./composer-queue.js"],
    ["web-ui/main.tsx", "HerderJob", "./scheduled-tasks.js"],
  ]) expect(importedType(file!, symbol!, from!), `${file}: ${symbol}`).toBe(true);
  expect(main).not.toContain("AgentActivityStatistics");
  expect(main).toContain("useStatistics(api, showStatistics)");
  for (const [file, names] of [
    ["web-ui/harness-automation-settings.tsx", ["AutopilotHarness"]],
    ["web-ui/fleet/FleetCabinet.tsx", ["InventorySession", "SessionInventoryPage"]],
    ["web-ui/composer-queue.tsx", ["UploadedImage"]],
    ["web-ui/quota-panel.tsx", ["AgentActivityStatistics", "DistributionSummary", "ActivitySource", "ActivityProgress"]],
    ["web-ui/fleet/RemoteSessionView.tsx", ["NativeTranscriptEvent", "NativeTranscriptAuthor"]],
  ] as const) for (const name of names) expect(ast(file).statements.some(node => (ts.isTypeAliasDeclaration(node) || ts.isInterfaceDeclaration(node)) && node.name.text === name && node.modifiers?.some(m => m.kind === ts.SyntaxKind.ExportKeyword)), `${file}: ${name}`).toBe(true);
});


it("exposes the autopilot switch for an unregistered capability-bearing adapter", () => {
  const fixture = "fixture-unregistered";
  const render = (available: string[]) => renderToStaticMarkup(createElement(HarnessAutomationSettings, {
    mode: "autopilot", available: new Set(available), enabled: new Set([fixture]), onToggle: () => {},
  }));
  expect(render([fixture])).toContain('role="switch" aria-label="Автопилот · fixture-unregistered" aria-checked="true"');
  expect(render([])).not.toContain(fixture);
});

it("only caches the work board's full task list, including the activity and waits reads", () => {
  for (const args of [
    { brief: false },
    { recentGoals: true, brief: false },
    { brief: false, waitQuestions: true, waitResources: true },
    { brief: false, recentGoals: true, waitQuestions: true, waitResources: true },
  ]) expect(isBoardTaskRead({ params: { name: "goal_list", arguments: args } })).toBe(true);
  for (const args of [{ brief: true }, { brief: false, topic: "demo" }, { brief: false, all: true }]) {
    expect(isBoardTaskRead({ params: { name: "goal_list", arguments: args } })).toBe(false);
  }
  expect(isBoardTaskRead({ params: { name: "goal_set", arguments: { brief: false } } })).toBe(false);
});

it("accepts only a verified browser cache address and labels its original save time", () => {
  const identity = { scope: "a".repeat(64), localHostId: "host" };
  expect(parseCacheIdentity({ ...identity, extra: "not kept" })).toEqual(identity);
  for (const bad of [null, [], "account", {}, { ...identity, scope: "fallback" }, { ...identity, localHostId: "" }])
    expect(parseCacheIdentity(bad)).toBeUndefined();
  const saved = new Date(2026, 11, 30, 12, 34).getTime();
  expect(storedCopyLabel(saved)).toMatch(/^Сохранённая копия · 30\.12\.(?:20)?26,? 12:34$/);
});

it("keeps only board fields used by the saved view and rejects failed replies", () => {
  const raw = { topics: ["inbox", null], tasks: [
    { id: "one", text: "\nFirst line\nHidden remainder", secret: "drop", question: { text: "Choose", options: ["yes", 1], secret: "drop" } },
    { id: "closed", standing: "closed" },
  ] };
  for (const result of [{ structuredContent: raw }, { content: [{ type: "text", text: JSON.stringify(raw) }] }]) {
    const copy = cacheableBoard({ isError: false, ...result });
    expect(copy?.topics).toEqual(["inbox"]);
    expect(copy?.tasks).toHaveLength(1);
    expect(copy?.tasks[0]).toMatchObject({ id: "one", text: "First line", question: { text: "Choose", options: ["yes"] } });
    expect(JSON.stringify(copy)).not.toMatch(/secret|Hidden remainder/);
  }
  expect(cacheableBoard({ isError: true, structuredContent: raw })).toBeUndefined();
  expect(cacheableBoard({ isError: false, content: [{ type: "text", text: "not JSON" }] })).toBeUndefined();
});

it("projects chat rows, pages and details without transport metadata or signed attachment URLs", () => {
  const session = { id: "one", harness: "claude", hostId: "fixture", title: "title", cwd: "/fixture",
    status: "idle", meta: { nativeSessionId: "native", secret: "drop" } } as const;
  const message = { id: "local", role: "user", parts: [
    { type: "image", imageUrl: "https://example.test?signature=drop" },
    { type: "image", imageUrl: "data:image/png;base64,AA" },
  ] } as const;
  const row = cacheableChatRow(session);
  expect(row).toMatchObject({ id: "one", title: "title", meta: { nativeSessionId: "native" } });
  expect(row.meta).not.toHaveProperty("secret");
  const counts = { total: 1, working: 0, waiting: 0, byHarness: [] };
  const page = { sessions: [session], total: 1, nextCursor: "live-only", warming: true, counts,
    options: { hosts: [], cwds: [], projects: [], harnesses: [] }, applied: {} } as unknown as Parameters<typeof cacheableChatPage>[0];
  expect(cacheableChatPage(page)).toMatchObject({ sessions: [row], nextCursor: null, warming: false, counts });
  const messages = [{ ...message, parts: [...message.parts] }];
  const stripped = cacheableMessages(messages);
  expect(stripped[0].parts.map(part => part.imageUrl)).toEqual([undefined, "data:image/png;base64,AA"]);
  const details = cacheableLocalDetails({ session, messages, attachmentDelivery: { secret: "drop" } });
  expect(details).toMatchObject({ session: row, messages: stripped });
  expect(details).not.toHaveProperty("attachmentDelivery");
});

it("prefers native reading IDs and falls back to local identity and timestamp/role", () => {
  expect(readingMarker({ id: "local", nativeMessageId: "native", timestamp: "stamp", role: "user" }))
    .toEqual({ "data-reading-id": "native", "data-reading-time": '["stamp","user"]' });
  expect(readingMarker({ id: "local", role: "assistant" }))
    .toEqual({ "data-reading-id": "local", "data-reading-time": undefined });
});
