# Стенд: поддельный chatgpt.com целиком

Настоящие `herder-http`, раннер `herder_native_stdio`, `herder-browser` и скрипт вкладки
`crates/herder/assets/chatgpt-network.js` работают с поддельным сайтом и поддельным bezbrowser.

- `world.mjs`: один процесс. Сайт отправляет как настоящий (`POST /backend-api/f/conversation`, SSE delta),
  его показывает headless Chrome, к нему ведёт мост с арендами 0.8.4 и событиями скриптов.
  `BRIDGE=0.8.3` включает старые аренды: каждый захват даёт новую аренду, без аренды события теряются.
  `TRACE=1` пишет в журнал каждую команду CDP.
- `proxy.mjs`: команда stdio для `AHAP_BEZBROWSER_CONFIG`; все процессы herder видят одни вкладки и аренды.
- `stand.py`: запуск мира и профили владельца.

Журнал мира `world/world.jsonl`: отправки (`send`), события страницы (`event`), вызовы моста (`tool`),
собственные запросы herder к сайту (`own-request`).

## Что запускать

`chatgpt_draft_smoke.py` (около 20 с, в CI): текст в поле ввода не блокирует отправку.
`chatgpt_archive_smoke.py` (в CI): чат herder уходит в архив на самом сайте, а новое сообщение сначала возвращает его.
`chatgpt_old_tab_smoke.py` (в CI): вопрос доходит и ответ виден, хотя скрипт вкладки сохранён на закончившуюся аренду.

`chatgpt_extensions_smoke.py` (около 45 с, в CI): herder сам проходит форму «custom MCP server» (`plugins.mjs`): сервер без входа, со входом, отказ сайта, удаление; `enable` находит сохранённое приложение по показанному имени (в том числе с пробелом) и использует готовую связь аккаунта без нового вопроса.

`../deepseek_smoke.py` (около 20 с, в CI): тот же стенд с сайтом DeepSeek (`World(root, "deepseek")`, страница в `deepseek.mjs`): вопрос и целый ответ, четыре хода, остановка, отказ сайта, чтение после перезапуска раннера.

`chatgpt_chain_stand.py` (около 10 минут, вручную перед выкатом): вся цепочка `/autopilot` до «ГОТОВО» и одного
отчёта. Перед выкатом запустите на проверяемой ветке:

```sh
gh workflow run fleet-session-browser.yml --ref <ветка> -f chatgpt_chain_only=true
```

Проверьте итог на нужном коммите в артефакте `fake-chatgpt-autopilot-chain`: `commit.txt`,
`chain.log`, журнал отправок стенда и запуски автопилота. Этот прогон теряет события начала
хода после первых четырёх отправок; успех — три шага по одному разу и один отчёт.
Самостоятельный запуск стенда принимает и другие поломки: `--drop-events N`, `--drop-start N`, `--stale N`, `--cut N`, `--lost-reply N` (запросы страницы обрываются, а сайт отвечает), `--busy N:СЕКУНДЫ`,
`--close-work N` (закрыта вкладка рабочего чата), `--net-error N` (закрыта вкладка сводчика, новая один раз не загрузилась), `--full` (браузер полон). Бинари собирать вне `/tmp`:

    T=$HOME/herder-core
    cargo build --manifest-path crates/herder/Cargo.toml --bin herder_native_stdio --bin herder-browser --target-dir $T
    cargo build --manifest-path deploy/fleet/owner-bootstrap/Cargo.toml --target-dir $T
    cargo build --manifest-path crates/herder-http/Cargo.toml --target-dir $T
    AGENT_HERDER_TYPESCRIPT_MODULE=.../typescript/lib/typescript.js PLAYWRIGHT_MODULE=.../playwright-core/index.mjs \
      tests/native/chatgpt_chain_stand.py --bin-dir $T/debug --output $HOME/chain-1
