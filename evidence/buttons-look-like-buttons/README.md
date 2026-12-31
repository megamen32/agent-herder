# Кнопки до и после

Браузерный стенд, без подключения к рабочему пастуху: данные чатов, вопросов, машин и процессов вымышлены.
Базовая версия — `120858f03`. В каждом файле слева «до», справа «после»; сверху тёмная тема, снизу светлая. Снимки не уменьшены.

| Экран | 1440 × 900 | 390 × 844 |
| --- | --- | --- |
| Чаты | [Снимки](chat-1440.webp) | [Снимки](chat-390.webp) |
| Дела | [Снимки](unfinished-1440.webp) | [Снимки](unfinished-390.webp) |
| Вопросы | [Снимки](questions-1440.webp) | [Снимки](questions-390.webp) |
| Процессы | [Снимки](workflows-1440.webp) | [Снимки](workflows-390.webp) |
| Расписание | [Снимки](jobs-1440.webp) | [Снимки](jobs-390.webp) |
| Поиск | [Снимки](search-1440.webp) | [Снимки](search-390.webp) |
| Машины | [Снимки](machines-1440.webp) | [Снимки](machines-390.webp) |
| Статистика | [Снимки](statistics-1440.webp) | [Снимки](statistics-390.webp) |
| Лимиты | [Снимки](quota-1440.webp) | [Снимки](quota-390.webp) |
| Журнал | [Снимки](logs-1440.webp) | [Снимки](logs-390.webp) |
| Проекты | [Снимки](projects-1440.webp) | [Снимки](projects-390.webp) |
| Настройки | [Снимки](settings-1440.webp) | [Снимки](settings-390.webp) |
| Среды | [Снимки](harnesses-1440.webp) | [Снимки](harnesses-390.webp) |
| События | [Снимки](hooks-1440.webp) | [Снимки](hooks-390.webp) |
| Автопилот | [Снимки](autopilot-1440.webp) | [Снимки](autopilot-390.webp) |
| Автопродолжение | [Снимки](autocontinue-1440.webp) | [Снимки](autocontinue-390.webp) |
| Запуск чатов | [Снимки](launch-policy-1440.webp) | [Снимки](launch-policy-390.webp) |
| Открытый чат | [Снимки](chat-open-1440.webp) | [Снимки](chat-open-390.webp) |
| Редактор процесса | [Снимки](workflow-editor-1440.webp) | [Снимки](workflow-editor-390.webp) |
| Подключение | [Снимки](connection-1440.webp) | [Снимки](connection-390.webp) |
| Палитра команд | [Снимки](commands-1440.webp) | — |
| Меню «Ещё» | — | [Снимки](menu-390.webp) |

## Проверка

На исходной версии стенд нашёл 117 сочетаний «экран/кнопка» без видимого фона и границы; на новой — ни одного.
Проверены 17 адресов и дополнительные состояния, всего 84 отрисовки. Контраст текста на мягком фоне указан для покоя и наведения; проверка фокуса выполнена с клавиатуры.

```text
17 routes, 84 rendered views, 756 visible button instances; 0 plain entries by view
Quiet button text contrast at rest/on hover: dark 8.30/6.96, light 7.28/6.46; keyboard focus visible at both widths in both themes
```

## Кнопки, которые выглядели как текст до правки

Ниже вывод браузерного обхода объединён по экрану: один и тот же элемент при разных размерах и темах указан один раз. Общие элементы навигации повторяются по страницам.

<details>
<summary>Показать полный список</summary>

```text
chat
  chat-filter-reset: Сбросить
  chat-welcome-open: План на январьЖдёт задачиCodex · fixture-machine
  command-trigger: Палитра команд
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
  session-pin: Закрепить сессию: План на январь
  session-row : План на январь, Codex · fixture-machine, Ожидает задачи
unfinished
  command-trigger: Палитра команд
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
questions
  command-trigger: Палитра команд
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
  quiet-button: Обновить
workflows
  BUTTON: Запускаются сами
  BUTTON: Сценарии
  command-trigger: Палитра команд
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
workflow-editor
  BUTTON: Запускаются сами
  BUTTON: Запуски
  command-trigger: Палитра команд
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
  quiet-button: Запустить вручную
  quiet-button: Создать
jobs
  command-trigger: Палитра команд
  job-open: FixtureИдёт 38 мин
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
search
  command-trigger: Палитра команд
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
machines
  command-trigger: Палитра команд
  fleet-chat: План на январьCodex · Тестовая машина
  fleet-machine: Тестовая машинаНа связиНедавних чатов: 1
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
statistics
  BUTTON: 7 дней
  BUTTON: 90 дней
  BUTTON: Codex
  BUTTON: OpenCode
  BUTTON: ZCode
  btn: Обновить
  command-trigger: Палитра команд
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
quota
  command-trigger: Палитра команд
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
  pick: 7 дней
logs
  BUTTON: Сводка повторов
  command-trigger: Палитра команд
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
projects
  command-trigger: Палитра команд
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
settings
  BUTTON: Подключение
  BUTTON: События
  BUTTON: Среды
  command-trigger: Палитра команд
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
  worker-grip: Переместить Быстрая
  worker-grip: Переместить Основная
  worker-place-set: Указать
connection
  BUTTON: Раздача дел
  BUTTON: События
  BUTTON: Среды
  command-trigger: Палитра команд
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
harnesses
  BUTTON: Подключение
  BUTTON: Раздача дел
  BUTTON: События
  command-trigger: Палитра команд
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
hooks
  BUTTON: Подключение
  BUTTON: Раздача дел
  BUTTON: Среды
  command-trigger: Палитра команд
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
autopilot
  chat-welcome-open: План на январьЖдёт задачиCodex · fixture-machine
  command-trigger: Палитра команд
  mobile-back: К списку чатов
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
  settings-close: Закрыть настройки Автопилот
autocontinue
  chat-welcome-open: План на январьЖдёт задачиCodex · fixture-machine
  command-trigger: Палитра команд
  mobile-back: К списку чатов
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
  settings-close: Закрыть настройки Автопродолжение
launch-policy
  chat-welcome-open: План на январьЖдёт задачиCodex · fixture-machine
  command-trigger: Палитра команд
  mobile-back: К списку чатов
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
  quiet-button: Открыть настройки проектов
  settings-close: Закрыть настройки Запуск сессий
chat-open
  chat-filter-reset: Сбросить
  chat-harness-link: Codex
  command-trigger: Палитра команд
  composer-delivery-mode: Режим отправки
  composer-plus: Добавить
  icon-button session-inspector-button : Панель чата
  limit-ring tone-neutral: Лимиты
  mobile-back: К списку чатов
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
  quiet-button: Обновить историю
  work-target-caret-button: Развернуть рабочую машину
  work-target-summary: Машина и папка: Тестовая машина
commands
  chat-filter-reset: Сбросить
  chat-harness-link: Codex
  command-trigger: Палитра команд
  composer-delivery-mode: Режим отправки
  composer-plus: Добавить
  icon-button session-inspector-button : Панель чата
  limit-ring tone-neutral: Лимиты
  nav-item nav-item-menu nav-menu-toggle nav-on-phone: Ещё
  quiet-button: Обновить историю
  work-target-caret-button: Развернуть рабочую машину
  work-target-summary: Машина и папка: Тестовая машина
menu
  chat-harness-link: Codex
  composer-delivery-mode: Режим отправки
  composer-plus: Добавить
  icon-button session-inspector-button : Панель чата
  limit-ring tone-neutral: Лимиты
  mobile-back: К списку чатов
  nav-item nav-item-menu nav-menu-toggle nav-on-phone active: Ещё
  quiet-button: Настройки этого чата
  quiet-button: Обновить историю
17 routes, 84 rendered views, 772 visible button instances; 117 plain entries by view
```

</details>
