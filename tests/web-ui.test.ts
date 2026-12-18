import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const reactSource = readFileSync(new URL("../src/web-ui/main.tsx", import.meta.url), "utf8");
const quotaPanelSource = readFileSync(new URL("../src/web-ui/quota-panel.tsx", import.meta.url), "utf8");

describe("Codex session visualization", () => {
  it("exposes a new-tab visualization action for every selected harness", () => {
    expect(reactSource).toContain("/visualization`");
    expect(reactSource).toContain("const visualizationUrl = activeSession");
    expect(reactSource).toContain('target="_blank"');
    expect(reactSource).toContain(">Визуализация ↗</a>");
  });
});

describe("non-blocking session loading", () => {
  it("shows loading state while the newest turns arrive, then hydrates older history", () => {
    expect(reactSource).toContain("Загружаю свежие сообщения");
    expect(reactSource).toContain("подгружаю историю и метрики");
    expect(reactSource).toContain("detailQuery(12, true, runtimeHostId)");
    expect(reactSource).toContain("detailQuery(50, false, latest.session.hostId)");
  });

  it("restores the selected session across page reloads", () => {
    expect(reactSource).toContain("agent-herder.active-session");
    expect(reactSource).toContain("window.localStorage.setItem");
  });
});


describe("browser load timings", () => {
  it("shows sessions, latest, and hydrate timings in the chat header", () => {
    expect(reactSource).toContain("Тайминги загрузки в браузере");
    expect(reactSource).toContain("formatLoadTiming(sessionsTimingMs)");
    expect(reactSource).toContain("formatLoadTiming(latestTimingMs)");
    expect(reactSource).toContain("formatLoadTiming(hydrateTimingMs)");
  });
});

describe("activity statistics dashboard", () => {
  it("renders a dedicated statistics view with coverage, histogram, and refresh controls", () => {
    expect(reactSource).toContain('import { QuotaPanel, StatisticsView } from "./quota-panel.js";');
    expect(reactSource).toContain("/api/statistics/activity?days=");
    expect(quotaPanelSource).toContain("Что реально покрывают разные таймауты");
    expect(quotaPanelSource).toContain("Распределение возвратов к записи");
    expect(quotaPanelSource).toContain("Рекомендуемый таймаут неактивности");
    expect(quotaPanelSource).toContain("Выберите среду, чтобы увидеть её вклад и покрытие данных.");
    expect(quotaPanelSource).toContain("Среда статистики");
    expect(quotaPanelSource).toContain("Самые используемые модели");
    expect(quotaPanelSource).toContain("Токены за сессию");
    expect(quotaPanelSource).toContain("Сессии по дням");
  });
});
