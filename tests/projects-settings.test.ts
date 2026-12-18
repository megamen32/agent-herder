import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { mergePolicyChanges, sameProjectRoute, type LaunchPolicy } from "../src/web-ui/launch-policy-settings.js";
import { mergeProjectRoutes } from "../src/web-ui/projects-settings.js";

const page = readFileSync(new URL("../src/web-ui/projects-settings.tsx", import.meta.url), "utf8");
const policyModule = readFileSync(new URL("../src/web-ui/launch-policy-settings.tsx", import.meta.url), "utf8");
const navigation = readFileSync(new URL("../src/web-ui/codex-navigation.tsx", import.meta.url), "utf8");
const main = readFileSync(new URL("../src/web-ui/main.tsx", import.meta.url), "utf8");
const settingsScreen = readFileSync(new URL("../src/web-ui/settings/settings-screen.tsx", import.meta.url), "utf8");

const policy = (overrides: Partial<LaunchPolicy> = {}): LaunchPolicy => ({
  version: 1,
  allowedHarnesses: ["codex", "opencode"],
  preferredHarness: "codex",
  models: { codex: "gpt-6.1-sol", opencode: "minimax-coding-plan/MiniMax-M3.1-Flash" },
  projectRoutes: {
    "/workspace/one": { harnesses: ["codex", "opencode"], aliases: ["one"] },
    "/workspace/two": { harnesses: ["opencode"] },
  },
  ...overrides,
});

describe("Projects navigation", () => {
  it("is a first-class tab next to the other sections", () => {
    expect(navigation).toContain('label: "Проекты"');
    expect(navigation).toContain("onProjects: () => void;");
    expect(navigation).toContain('active: "chat" | "jobs" | "statistics" | "machines" | "search" | "projects"');
    expect(main).toContain('showProjects ? (settingsTab === "projects" ? "projects" : "settings")');
    expect(main).toContain('setSettingsTab("projects"); setShowProjects(true)');
    expect(main).toContain("onProjects={() =>");
    // The projects are a tab of the screen of the settings of the herder:
    // the panel opens the screen, and the screen renders the component of
    // the projects.
    expect(main).toContain("<SettingsScreen ");
    expect(settingsScreen).toContain("<ProjectsSettings ");
  });

  it("is reachable from the mobile chat menu as well", () => {
    const menu = main.slice(main.indexOf('<span className="chat-menu-section">Разделы</span>'));
    expect(menu).toContain(">Проекты</button>");
    expect(menu).toContain("setShowProjects(true)");
  });
});

describe("Projects page form", () => {
  it("edits the harness order, the route model and the card identifiers", () => {
    expect(page).toContain("Порядок сред");
    expect(page).toContain("Модель маршрута");
    expect(page).toContain("Идентификаторы карточек");
    expect(page).toContain("moveProjectRouteHarness");
    expect(page).toContain("removeProjectRouteHarness");
    expect(page).toContain("updateProjectRouteModel");
  });

  it("explains the allowed harnesses and how to set the model of a route", () => {
    expect(page).toContain("РАЗРЕШЁННЫЕ СРЕДЫ");
    expect(page).toContain("В маршрут проекта попадают только эти среды");
    expect(page).toContain("omniroute/minimax-combo-m3.1");
    expect(page).toContain("Пустое поле берёт общую модель среды");
  });

  it("shows the Herder incident model and points to launch settings", () => {
    expect(page).toContain("incidentModelRoute(policy)");
    expect(page).toContain("Модель инцидентов задаётся в политике BezHarness");
    expect(page).not.toContain("Модель для анализа инцидентов выбирается в");
    expect(page).toContain("onOpenLaunchSettings");
  });

  it("names every control for a screen reader", () => {
    expect(page).toContain('aria-label="Абсолютный путь проекта для маршрута"');
    expect(page).toContain("aria-label={`Модель маршрута для ${project} и среды ${labelFor(harness, runtimes)}`}");
    expect(page).toContain("aria-label={`Идентификаторы карточек проекта ${project}`}");
    expect(page).toContain("aria-label={`Поднять ${labelFor(harness, runtimes)} выше в маршруте ${project}`}");
    expect(page).toContain("aria-label={`Опустить ${labelFor(harness, runtimes)} ниже в маршруте ${project}`}");
    expect(page).toContain("aria-label={`Убрать ${labelFor(harness, runtimes)} из маршрута ${project}`}");
    expect(page).toContain("aria-label={`Добавить среду в маршрут проекта ${project}`}");
    expect(page).toContain('aria-label="Сохранить маршруты проектов"');
    expect(page).toContain('aria-label="Добавить маршрут проекта"');
  });
});

describe("the model rules of the projects screen", () => {
  it("blames the environment and not the policy of the project", () => {
    expect(page).not.toContain("Запрос модели заблокирован политикой проекта");
    expect(page).not.toContain("Это предсказание политики проекта");
    expect(page).not.toContain("не отменяют");
    expect(page).toContain("Модель ");
    expect(page).toContain("среда не подтверждает — запуск на ней не пройдёт");
    expect(page).toContain("Панель сверяет модель маршрута со списком моделей среды и со списками проекта");
  });

  it("offers the fix in one click", () => {
    expect(page).toContain("Поставить рабочую модель");
    expect(page).toContain(">Поставить</button>");
    expect(page).toContain("Разрешить все модели");
    expect(page).toContain("Очистить список");
    // The panel does not judge money: it has no way to know, so it must not say.
    expect(page).not.toContain("Запретить платные маршруты");
    expect(page).not.toContain("Платный маршрут");
    expect(page).not.toContain("платный план");
    expect(page).toContain("setRouteModel(route, harness, working)");
    expect(page).toContain("setRouteModel(route, harness, model)");
  });

  it("tells what the two lists of the project are", () => {
    expect(page).toContain("«Разрешённые модели»");
    expect(page).toContain("«Запрещённые модели»");
    expect(page).toContain("фильтр проекта");
    expect(page).toContain("Запрет сильнее разрешения");
    expect(page).toContain("Откуда берётся модель");
    expect(page).toContain("Доступность модели — свойство среды");
    expect(page).toContain("Как убрать блок");
  });

  it("says that one model has two spellings and asks for the route", () => {
    expect(page).toContain("omniroute/minimax-combo-m3.1");
    // The help names no internal id of the catalog: only the way to write a route.
    expect(page).not.toContain("omniroute/minimax/MiniMax-M3.1-Flash");
    expect(page).toContain("одна и та же модель");
    expect(page).toContain("Пишите маршрут");
  });

  it("shows the common models of the environments and where they are changed", () => {
    expect(page).toContain("ОБЩИЕ МОДЕЛИ СРЕДЫ");
    expect(page).toContain("общие модели среды: по умолчанию едет");
    expect(page).toContain("Открыть настройки запуска");
  });

  it("says that a slow answer is coming instead of showing an empty cell", () => {
    expect(page).toContain("обновляю…");
    expect(page).toContain("Машина неизвестна");
    expect(page).toContain("время неизвестно");
  });

  it("asks for a bounded part of the list of the sessions", () => {
    expect(page).toContain("/api/sessions?quick=1&limit=100");
    expect(page).not.toContain("\"/api/sessions?quick=1\"");
  });

  it("explains the errors of the server about the lists in Russian", () => {
    expect(page).toContain("Не сохранено:");
    expect(page).toContain("explainModelListError");
  });
});

describe("project route merge after a conflict", () => {
  it("carries over only the edited project and leaves the other one alone", () => {
    const base = policy();
    const draft = policy({
      projectRoutes: {
        "/workspace/one": { harnesses: ["opencode", "codex"], aliases: ["one"] },
        "/workspace/two": { harnesses: ["opencode"] },
      },
    });
    const fresh = policy({
      projectRoutes: {
        "/workspace/one": { harnesses: ["codex", "opencode"], aliases: ["one"] },
        "/workspace/two": { harnesses: ["opencode", "codex"] },
      },
    });

    const result = mergeProjectRoutes({ base, fresh, draft, kept: {} });
    expect(result.conflicts).toEqual([]);
    expect(result.merged.projectRoutes?.["/workspace/one"]).toEqual({ harnesses: ["opencode", "codex"], aliases: ["one"] });
    // The other project changed on the server and was never touched here.
    expect(result.merged.projectRoutes?.["/workspace/two"]).toEqual({ harnesses: ["opencode", "codex"] });
  });

  it("keeps the draft of a project that changed on the server instead of overwriting it", () => {
    const base = policy();
    const draft = policy({
      projectRoutes: {
        "/workspace/one": { harnesses: ["opencode", "codex"], aliases: ["one"] },
        "/workspace/two": { harnesses: ["opencode"] },
      },
    });
    const fresh = policy({
      projectRoutes: {
        "/workspace/one": { harnesses: ["codex"], aliases: ["one"] },
        "/workspace/two": { harnesses: ["opencode"] },
      },
    });

    const result = mergeProjectRoutes({ base, fresh, draft, kept: {} });
    expect(result.conflicts).toEqual(["/workspace/one"]);
    // The server value of the changed project survives the merge.
    expect(result.merged.projectRoutes?.["/workspace/one"]).toEqual({ harnesses: ["codex"], aliases: ["one"] });
    // The draft of the changed project stays in the form for the operator.
    expect(result.kept?.["/workspace/one"]).toEqual({ harnesses: ["opencode", "codex"], aliases: ["one"] });
  });

  it("does not re-apply a project that already lost a conflict until it is edited again", () => {
    const base = policy();
    const draft = policy({
      projectRoutes: {
        "/workspace/one": { harnesses: ["opencode", "codex"], aliases: ["one"] },
        "/workspace/two": { harnesses: ["opencode"] },
      },
    });
    const fresh = policy({
      projectRoutes: {
        "/workspace/one": { harnesses: ["codex"], aliases: ["one"] },
        "/workspace/two": { harnesses: ["opencode"] },
      },
    });

    const first = mergeProjectRoutes({ base, fresh, draft, kept: {} });
    const second = mergeProjectRoutes({ base, fresh, draft, kept: first.kept ?? {} });
    expect(second.conflicts).toEqual(["/workspace/one"]);
    expect(second.merged.projectRoutes?.["/workspace/one"]).toEqual({ harnesses: ["codex"], aliases: ["one"] });

    // An explicit re-edit of the same project is applied again.
    const redone = policy({
      projectRoutes: {
        "/workspace/one": { harnesses: ["opencode", "codex", "zcode"], aliases: ["one"] },
        "/workspace/two": { harnesses: ["opencode"] },
      },
    });
    const third = mergeProjectRoutes({ base, fresh, draft: redone, kept: first.kept ?? {} });
    expect(third.conflicts).toEqual(["/workspace/one"]);
    expect(third.merged.projectRoutes?.["/workspace/one"]).toEqual({ harnesses: ["codex"], aliases: ["one"] });
  });

  it("renders only the path-specific banner for a project conflict", () => {
    const specificBanner = page.slice(page.indexOf("{draft.conflicts.length > 0"), page.indexOf("{saveError &&"));
    expect(page).toContain("{draft.conflict && draft.conflicts.length === 0 &&");
    expect(specificBanner).toContain("draft.conflicts.join");
    expect(specificBanner).not.toContain("Политика запуска изменилась в другой вкладке");
  });

  it("keeps the global settings of the newer document in the settings merge", () => {
    const base = policy();
    const draft = policy({ preferredHarness: "opencode" });
    const fresh = policy({ preferredHarness: "codex", models: { ...base.models, codex: "gpt-6.1-sol-x" } });

    const merged = mergePolicyChanges(fresh, draft, ["preferredHarness"]);
    expect(merged.preferredHarness).toBe("opencode");
    // The concurrent model change of the same project survives.
    expect(merged.models.codex).toBe("gpt-6.1-sol-x");
    expect(merged.projectRoutes).toEqual(fresh.projectRoutes);
  });
});

describe("project route comparison", () => {
  it("sees the model, the order and the card identifiers", () => {
    const route = { harnesses: ["opencode", "codex"], models: { opencode: "m" }, aliases: ["a"] };
    expect(sameProjectRoute(route, { harnesses: ["opencode", "codex"], models: { opencode: "m" }, aliases: ["a"] })).toBe(true);
    expect(sameProjectRoute(route, { harnesses: ["codex", "opencode"], models: { opencode: "m" }, aliases: ["a"] })).toBe(false);
    expect(sameProjectRoute(route, { harnesses: ["opencode", "codex"], models: { opencode: "other" }, aliases: ["a"] })).toBe(false);
    expect(sameProjectRoute(route, { harnesses: ["opencode", "codex"], models: { opencode: "m" }, aliases: ["b"] })).toBe(false);
    expect(sameProjectRoute(route, undefined)).toBe(false);
    expect(sameProjectRoute(undefined, undefined)).toBe(true);
  });

  it("sees the allowed and the denied model lists", () => {
    const route = { harnesses: ["opencode"], allowedModels: ["model-a"], deniedModels: ["model-b"] };
    expect(sameProjectRoute(route, { harnesses: ["opencode"], allowedModels: ["model-a"], deniedModels: ["model-b"] })).toBe(true);
    expect(sameProjectRoute(route, { harnesses: ["opencode"], allowedModels: ["model-c"], deniedModels: ["model-b"] })).toBe(false);
    expect(sameProjectRoute(route, { harnesses: ["opencode"], allowedModels: ["model-a"], deniedModels: ["model-c"] })).toBe(false);
    expect(sameProjectRoute(route, { harnesses: ["opencode"], allowedModels: ["model-a"] })).toBe(false);
  });
});

describe("the project model policy merge", () => {
  it("keeps an edit of the model lists next to a concurrent route edit", () => {
    const base = policy();
    const draft = policy({
      projectRoutes: {
        "/workspace/one": { harnesses: ["codex", "opencode"], aliases: ["one"], deniedModels: ["gpt-6.1-sol"] },
        "/workspace/two": { harnesses: ["opencode"] },
      },
    });
    const fresh = policy({
      projectRoutes: {
        "/workspace/one": { harnesses: ["opencode", "codex"], aliases: ["one"] },
        "/workspace/two": { harnesses: ["opencode"] },
      },
    });

    const result = mergeProjectRoutes({ base, fresh, draft, kept: {} });
    expect(result.conflicts).toEqual([]);
    // The model list edit survives and the concurrent route change survives too.
    expect(result.merged.projectRoutes?.["/workspace/one"]?.deniedModels).toEqual(["gpt-6.1-sol"]);
    expect(result.merged.projectRoutes?.["/workspace/one"]?.harnesses).toEqual(["opencode", "codex"]);
  });

  it("keeps a route edit next to a concurrent model list edit", () => {
    const base = policy();
    const draft = policy({
      projectRoutes: {
        "/workspace/one": { harnesses: ["opencode", "codex"], aliases: ["one"] },
        "/workspace/two": { harnesses: ["opencode"] },
      },
    });
    const fresh = policy({
      projectRoutes: {
        "/workspace/one": { harnesses: ["codex", "opencode"], aliases: ["one"], deniedModels: ["gpt-6.1-sol"] },
        "/workspace/two": { harnesses: ["opencode"] },
      },
    });

    const result = mergeProjectRoutes({ base, fresh, draft, kept: {} });
    expect(result.conflicts).toEqual([]);
    expect(result.merged.projectRoutes?.["/workspace/one"]?.harnesses).toEqual(["opencode", "codex"]);
    expect(result.merged.projectRoutes?.["/workspace/one"]?.deniedModels).toEqual(["gpt-6.1-sol"]);
  });

  it("reports a conflict when both sides changed the same model list", () => {
    const base = policy();
    const draft = policy({
      projectRoutes: {
        "/workspace/one": { harnesses: ["codex", "opencode"], aliases: ["one"], deniedModels: ["gpt-6.1-sol"] },
        "/workspace/two": { harnesses: ["opencode"] },
      },
    });
    const fresh = policy({
      projectRoutes: {
        "/workspace/one": { harnesses: ["codex", "opencode"], aliases: ["one"], deniedModels: ["other-model"] },
        "/workspace/two": { harnesses: ["opencode"] },
      },
    });

    const result = mergeProjectRoutes({ base, fresh, draft, kept: {} });
    expect(result.conflicts).toEqual(["/workspace/one"]);
    // The server value of the conflicting list survives the merge.
    expect(result.merged.projectRoutes?.["/workspace/one"]?.deniedModels).toEqual(["other-model"]);
    expect(result.kept?.["/workspace/one"]?.deniedModels).toEqual(["gpt-6.1-sol"]);
  });
});

describe("the project model policy form", () => {
  it("renders the allowed and the denied model blocks", () => {
    expect(page).toContain("Модели проекта");
    expect(page).toContain("Разрешённые модели");
    expect(page).toContain("Запрещённые модели");
    expect(page).toContain("Пустой список разрешённых");
  });

  it("offers the model catalog and a free model id", () => {
    expect(page).toContain("useHarnessModelCatalog");
    expect(policyModule).toContain("/api/models?harness=");
    expect(page).toContain("placeholder=\"model id\"");
  });

  it("shows the effective model of every harness of the route", () => {
    expect(page).toContain("Эффективная модель по средам маршрута");
    expect(page).toContain("routeModelViolation");
  });

  it("blocks the save when a model is allowed and denied at the same time", () => {
    expect(page).toContain("conflictingModelEntries");
    expect(page).toContain("указана и как разрешённая, и как запрещённая");
  });

  it("offers the known project paths next to the path field", () => {
    expect(page).toContain("useKnownProjectPaths");
    expect(page).toContain("Выберите папку проекта");
    expect(page).toContain("/api/sessions?quick=1");
  });

  it("keeps the reference to the AI profile when the route is merged", () => {
    const base = policy({
      projectRoutes: { "/workspace/one": { harnesses: ["opencode"], profileId: "profile-writing-2026" } },
    });
    const fresh = policy({
      projectRoutes: { "/workspace/one": { harnesses: ["opencode"], profileId: "profile-writing-2026" } },
    });
    const draft = policy({
      projectRoutes: { "/workspace/one": { harnesses: ["opencode", "codex"], profileId: "profile-writing-2026" } },
    });

    const result = mergeProjectRoutes({ base, fresh, draft, kept: {} });
    expect(result.conflicts).toEqual([]);
    // The reference travels with the route: a merge that rebuilt the route
    // from a known set of parts would drop it, and the project would lose
    // its profile without saying so.
    expect(result.merged.projectRoutes?.["/workspace/one"]?.profileId).toBe("profile-writing-2026");
    expect(result.merged.projectRoutes?.["/workspace/one"]?.harnesses).toEqual(["opencode", "codex"]);
  });

  it("carries a change of the profile reference made by the operator", () => {
    const base = policy({
      projectRoutes: { "/workspace/one": { harnesses: ["opencode"], profileId: "profile-writing-2026" } },
    });
    const fresh = policy({
      projectRoutes: { "/workspace/one": { harnesses: ["opencode"], profileId: "profile-writing-2026" } },
    });
    const draft = policy({
      projectRoutes: { "/workspace/one": { harnesses: ["opencode"], profileId: "profile-review-2026" } },
    });

    const result = mergeProjectRoutes({ base, fresh, draft, kept: {} });
    expect(result.conflicts).toEqual([]);
    expect(result.merged.projectRoutes?.["/workspace/one"]?.profileId).toBe("profile-review-2026");
  });
});
