/** Разделы сайта: название, пояснение и место в меню. Чистые данные, общие для меню и заголовков. */
export type SectionId = "chat" | "unfinished" | "workflows" | "jobs" | "search" | "machines" | "statistics" | "quota" | "logs" | "projects" | "settings";

export const SECTIONS: Record<SectionId, { label: string; lead: string }> = {
  chat: { label: "Чаты", lead: "Разговоры с агентами на всех машинах." },
  unfinished: { label: "Дела", lead: "Что делают агенты, что застряло и что ждёт вашего решения." },
  workflows: { label: "Процессы", lead: "Сценарии, которые пастух запускает и доводит до конца сам." },
  jobs: { label: "Расписание", lead: "Что запустится само и что уже выполнено в фоне." },
  search: { label: "Поиск", lead: "По словам и смыслу во всех разговорах с агентами." },
  machines: { label: "Машины", lead: "Где работают агенты и есть ли с ними связь." },
  statistics: { label: "Статистика", lead: "Сколько работали агенты, на каких моделях и как долго." },
  quota: { label: "Лимиты", lead: "Сколько осталось у подписок и на что ушло." },
  logs: { label: "Журнал", lead: "Что происходит внутри пастуха прямо сейчас." },
  projects: { label: "Проекты", lead: "Какие модели и среды можно запускать в каждом проекте." },
  settings: { label: "Настройки", lead: "Как пастух раздаёт дела и что ему разрешено." },
};

export type NavigationId = SectionId | "new" | "menu";
/** Порядок меню. Между группами отступ. */
export const NAVIGATION_GROUPS: readonly (readonly NavigationId[])[] = [
  ["new", "chat", "unfinished", "workflows", "jobs"],
  ["search", "machines", "statistics", "quota", "logs"],
  ["projects", "settings", "menu"],
];
/** На телефоне внизу помещаются пять кнопок, остальное открывает «Ещё». */
export const PHONE_NAVIGATION: readonly NavigationId[] = ["chat", "unfinished", "new", "workflows", "menu"];
export const phoneMenuSections = (): SectionId[] =>
  NAVIGATION_GROUPS.flat().filter((id): id is SectionId => id in SECTIONS && !PHONE_NAVIGATION.includes(id));

/** Какой пункт меню подсветить для адреса страницы. */
export function sectionOfPage(page: string): SectionId {
  if (page in SECTIONS) return page as SectionId;
  return ["harnesses", "hooks"].includes(page) ? "settings" : "chat";
}
export const sectionHref = (id: SectionId, path = "/"): string => id === "chat" ? path : `${path}?page=${id}`;

export const SETTINGS_TABS = ["projects", "settings", "harnesses", "hooks"] as const;
export const AUTOMATION_PAGES = ["autocontinue", "autopilot", "launch-policy"] as const;
export type HerderPage = SectionId | (typeof SETTINGS_TABS)[number] | (typeof AUTOMATION_PAGES)[number];

/** Что открыто на адресе страницы. Всегда открыт ровно один экран. */
export const screensOf = (page: HerderPage) => ({
  work: (["workflows", "unfinished", "logs"] as const).find(item => item === page),
  settingsTab: SETTINGS_TABS.find(item => item === page),
  automation: AUTOMATION_PAGES.find(item => item === page),
  search: page === "search", fleet: page === "machines", jobs: page === "jobs", statistics: page === "statistics", quota: page === "quota",
});
