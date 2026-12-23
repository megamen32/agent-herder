# Перенос адаптеров на Rust через AHAP

Срез `origin/main` 98dc9f3e (#319). Решение: **один внешний процесс AHAP на экземпляр профиля**, один владелец каждой сессии. Сначала переносим границу владения, затем операции. Первая проверка — уже существующий браузерный сервер. Последний шаг для каждого профиля — переключение владельцем после сравнения поведения. PR #322 ведёт TS-раннеры отдельно; здесь они не являются ни целью правок, ни свидетельством нативной реализации.

## Как читать карту

Источник — `src/types/common.ts::HarnessAdapter`, тела классов в `src/adapters/`, `crates/herder/src/adapters/ahap_contract.rs::METHODS` и [протокол](../external-adapter-protocol.md). Строки — физические, включая комментарии и встроенные тесты, без отдельных TS-тестов. Далее пути относительно двух каталогов адаптеров, расширения `.ts` и `.rs` опущены. У TS указаны экспорты времени исполнения, существенные для переноса, без типов и полного перечня вспомогательных констант. У Rust указаны также подключаемые через `path` файлы; наличие файла не доказывает доступность операции.

### Ключ матрицы — порядок METHODS в этом срезе

|№|Метод|№|Метод|№|Метод|
|---|---|---|---|---|---|
|01|init|19|getServiceTier|37|detach|
|02|isReady|20|getTranscript|38|terminate|
|03|getExecutionProfile|21|getRawTranscript|39|archiveSession|
|04|readCompletionState|22|getCodexHistoryPage|40|unarchiveSession|
|05|validateTurnModel|23|getSessionMessages|41|compactSession|
|06|listSessions|24|getSessionMessagesPage|42|recover|
|07|listActiveSessions|25|getFirstUserMessage|43|forkSession|
|08|getSessionSnapshotReceipt|26|getNativeMessageLinkage|44|resumeSession|
|09|findNamedSessions|27|readModelCatalog|45|respondPermission|
|10|getSession|28|listModels|46|setPermissions|
|11|getNativeWorkspaceDirectory|29|invalidateHistory|47|setServiceTier|
|12|getParent|30|createSession|48|changeModel|
|13|listChildren|31|renameSession|49|setSessionPinned|
|14|getCoordinationActiveTurnId|32|sendMessage|50|subscribeEvents|
|15|getCoordinationMessageAdmission|33|sendActiveMessage|51|pollEvents|
|16|getMessageAdmission|34|stopSession|52|listProjects|
|17|getPermissionState|35|cancelTurn|53|createSessionWithOptions|
|18|getSessionSettings|36|stopTurn|54|getQueuedContinuationState|

49 методов интерфейса и 5 расширений (36, 51–54); 12 видов событий считаются отдельно. `initialize` — рукопожатие, не 55-й метод. Номера только для чтения таблицы, не стабильные идентификаторы.

### Матрица адаптер × метод

Два слоя одной матрицы, в каждой ячейке **один знак на метод слева направо**. Например, у OpenCode в 21–30 `T.T.TTTT.T` означает 21, 23, 25–28 и 30. Точка — нет реализации в данном слое. Для пересечения читаем одинаковую позицию обеих строк. Таблица про классы и провайдеры, не про способность универсального RPC-клиента переслать строку.

`T` — TS-метод (включая условный по профилю или режиму); `x` — объявлен, но отказ или пустой успех без эффекта. В браузере считаем публичный класс, а не одноимённые методы драйвера. `listProjects` у ChatGPT возвращает пустой список при отсутствии драйвера. Реальные объявления `methods` проверять отдельно при запуске.

|TS|01–10|11–20|21–30|31–40|41–50|51–54|
|---|---|---|---|---|---|---|
|Claude CLI|`T....T...T`|`.TT......T`|`T......T.T`|`TT.TT...T.`|`....xx.x..`|`....`|
|Claude SDK|`T....T.TTT`|`...TT.T..T`|`T.T...TT.T`|`.TTT......`|`...TTx.T..`|`....`|
|Codex CLI|`T....T.T.T`|`.........T`|`TTT.T..T..`|`.T.T......`|`....xx.TT.`|`....`|
|Codex app-server|`TT.TTTTTTT`|`.TT.TTTTT.`|`TTT.T.TT.T`|`TTTTT.xTTT`|`.TTTTTTTTT`|`....`|
|OpenCode|`T....TT.TT`|`.TTTT.T..T`|`T.T.TTTT.T`|`TTTTT.x.T.`|`.TTTTT.T.T`|`....`|
|ZCode|`TT...TTTTT`|`.TTTTTT..T`|`T.TTT.TT.T`|`.TTTT.xTT.`|`TTxTTT.TTT`|`.T.T`|
|Z.ai через BrowserChat|`T....T..TT`|`..........`|`T.T....TTT`|`.T.TT...T.`|`...Txx.T.T`|`.T..`|
|MiniMax Code|`T....TT.TT`|`T........T`|`..T.......`|`.TTTT.....`|`....xx....`|`....`|
|Fast Agent|`TT...T...T`|`.........T`|`T.T...TT.T`|`.T.x......`|`...Txx....`|`....`|
|Hermes|`TTT..T..TT`|`....TT...T`|`T.T...TT.T`|`.TTTT.TT..`|`.TTTxx.T.T`|`....`|
|Qoder|`T....T...T`|`.........T`|`T......T..`|`.T.T......`|`...Txx.T..`|`....`|
|ACP|`T....T...T`|`.........T`|`T.T...TT.T`|`.T.TT.x...`|`.T.TTx.T.T`|`....`|
|BrowserChat / ChatGPT|`T....T..TT`|`..........`|`T.T....TTT`|`.T.TT...T.`|`...Txx.T.T`|`.x..`|
|ExternalProcess|`TT...T...T`|`..........`|`..T....T.T`|`TT.T.T....`|`....TT...T`|`....`|

`A` — Rust-сервер AHAP принимает метод; `R` — есть нативная операция за другим интерфейсом, нужна обвязка и проверка семантики; `p` — часть операции, ограниченный режим или проекция; `c` — только клиент внешнего AHAP. **Только A** засчитывается как готовый серверный маршрут. Профили CLI не наследуют возможностей app-server. У Claude проекция строк SDK не означает, что Rust умеет самостоятельно запустить SDK.

|Rust|01–10|11–20|21–30|31–40|41–50|51–54|
|---|---|---|---|---|---|---|
|Claude CLI|`..........`|`..........`|`..........`|`..........`|`..........`|`....`|
|Claude SDK|`.....p....`|`..........`|`..........`|`..........`|`..........`|`....`|
|Codex CLI|`..........`|`..........`|`..........`|`..........`|`..........`|`....`|
|Codex app-server|`p..ppp...R`|`.......RR.`|`.pR...RR.R`|`RRRpR...RR`|`.p....pp..`|`..R.`|
|OpenCode|`p....R...R`|`..........`|`R.RR..RR.R`|`.ppRR.....`|`.p.......p`|`....`|
|ZCode|`R....R...p`|`..........`|`..R...pp.R`|`..........`|`..........`|`...p`|
|Z.ai|`A....A...A`|`..........`|`..A......A`|`.A..A.....`|`..........`|`....`|
|MiniMax Code|`..........`|`..........`|`..R.......`|`..........`|`..........`|`....`|
|Fast Agent|`..........`|`..........`|`..R.......`|`..........`|`..........`|`....`|
|Hermes|`p....R....`|`..........`|`..R.......`|`..........`|`..........`|`....`|
|Qoder|`..........`|`..........`|`..R.......`|`..........`|`..........`|`....`|
|ACP|`p....R....`|`..........`|`..R.......`|`..........`|`..........`|`....`|
|BrowserChat / ChatGPT|`A....A...A`|`..........`|`..A......A`|`.A..A.....`|`..........`|`....`|
|ExternalMessages|`c.........`|`..........`|`..c.......`|`..........`|`..........`|`....`|

## Инвентаризация и основания оценок

### Claude

- `claude` 677 — `ClaudeCodeAdapter`: CLI и Web, поиск локальной истории, родитель и дети, создание, переименование, отправка, остановка и архив. `cancelTurn` требует Web ID `session_`. Права задаются при старте, смены модели в сессии нет.
- `claude-sdk` 407 — `ClaudeSDKAdapter`: SDK, живой поток на сессию, активный ход и подтверждение ввода, запросы разрешений, смена модели в простое. Проверять `cwd` и подтверждение заголовка в хранилище.
- Rust `claude/mod` 20 проверяет наличие `supportedModels`, а не читает каталог. `inventory` 45: `page` фильтрует уже полученные строки по harness/cwd и помечает неполноту. Нет нативного потока или CLI.

### Codex

- `codex` 1408 — `CodexAdapter`: CLI `exec resume`, проверка квоты, локальные страницы истории, закрепление. Запись `config.model` не доказывает смену модели текущего хода. `codex-app-server` 3940 — `CodexAppServerAdapter`, `codexTerminalQuotaEvidence`: постоянное соединение, состояние хода, активные потоки, доставка и квитанции, настройки, права, восстановление, события.
- `codex-active-runtime` 107 — `readExactCodexActiveSession`, `readCodexActiveRuntime`; `codex-delivery-receipts` 138 — `CodexDeliveryReceipts`; `codex-owned-provider` 145 — `localProviderId`, `parseCodexProviderRoutes`, `subscriptionIndependentProviderId`, `isCredentialFreeLocalChild`.
- Rust `codex/connection` 1519 запускает stdio и коррелирует RPC; `control` 1828 — `thread/start`, `thread/read`, `thread/name/set`, архив в обе стороны, `turn/start`, `turn/steer`, `interrupt_exact` (не завершение произвольного процесса). `create` 719 — `create_once`, создание с параметрами; `settings` 190 — `current_settings` и `thread/settings/update`, не обещание немедленной смены запущенного хода.
- `read` 899 — статус и ходы, `list_messages`; `inventory` 394 и `inventory_runtime` 138 — метаданные и ревизии, не полная активность; `models` 88 — `observed_models`, `control::model_in_catalog` даёт только часть проверки модели. История ходов ещё не `CodexHistoryPage`.
- `recovery` 2412, `recovery_lineage` 259, `recovery_receipt` 1026 — повторное подключение, происхождение и доказательство приёма; `autopilot` 438, `capacity_route` 593, `isolated_worker` 697 — семантическая отправка, доступная ёмкость и изоляция, не дополнительные методы. Тесты `control_catalog_tests` 177, `recovery_lineage_tests` 417. `src/bin/herder_codex.rs` внутри крейта — собственный JSONL, не AHAP.

### OpenCode

- `opencode` 1285 — `OpenCodeAdapter`, `OPENCODE_MODEL_CATALOG_SOURCE`, `resolveOpenCodeDispatchableModel`: дерево сессий, связь сообщений, события, подтверждение активной отправки, права, ветвление, восстановление. `opencode-active` 68 — `readOpenCodeActiveSessions`.
- Rust `opencode/connection` 437 открывает HTTP и подписку, `read` 841 реализует `list_sessions`, `get_session`, `raw_transcript`, `get_session_messages` и страницу; `models` 37 читает `/api/model`; `create` 351 вызывает POST `/api/session` и проверяет ID.
- `control` 535: `submit` проверяет режим и ID сессии/сообщения после `/prompt`, поддерживает очередь и steer, отказывает старту без атомарной проверки простоя; `interrupt_session` — основа stop/cancel. `recovery` 2275 и `recovery_quota` 165 читают границу, отправляют продолжение и сверяют квитанцию и квоту. Нативная подписка ещё не поток `HarnessEvent`.
- `src/bin/herder_opencode{,_read}.rs` внутри крейта используют собственные команды (`deliver`, `interrupt` у полного), не `initialize` AHAP. `ahap_opencode` 2444 и `ahap_opencode/browser_interrupt` 72 — обратное направление: клиент, включая чтение, recovery и проверку возможности прерывания браузера. Ни клиент, ни JSONL не превращают R в A.

### ZCode

- `zcode` 4026 — `ZcodeAdapter`, `zcodeConfiguredModels`, `resolveConfiguredZcodeModel`, `zcodeQuotaFailureFromSnapshot`, `pickNativeLastTurn`, `resolvePersistedZcodeStatus`. Связывает workspace, агент, очередь V4, права, архив, сжатие, закрепление и продолжение. `forkSession` всегда `unsupported`.
- `zcode-protocol` 485 — `ZcodeAppServerClient`, `encodeZcodeValue`, `decodeZcodeValue`, `encodeZcodeRpcCall`; `-server-control` 49 — `readZcodeOfficialRunning`, `connectZcodeOfficialWebSocket`; `-gptadmin-mcp` 54 — `configuredGptAdminMcp`; `-active` 24 — `zcodeStoredTailCanBeActive`, `readZcodeActiveCandidates`; `-runtime-observation` 63 — `readExistingZcodeRuntimeObservation`.
- `-native-transcript` 160 — `readZcodeNativeTranscript`, `zcodeTranscriptFailure` (SQLite и лимит); `-owned-draft` 68 — `captureZcodeOwnedDraft`, `assertZcodeOwnedDraft`; `-v4-queue` 125 — `queueProcessingState`, `openZcodeQueueSnapshot`, `prepareZcodeContinuationSubscription`.
- `-cold-continuation` 137 — `readZcodeColdPreflight`, `assertZcodeColdPreflightUnchanged`, `assertZcodePreparedContinuation`; `-recovery-boundary` 128 — `zcodeNativeAdmission`, `zcodeRecoveryBoundaryCurrent`, `zcodeConfirmedCrashBoundary`, `ownedShutdownMatches`; `-undelivered` 210 — `retainedInputFingerprint`, `validateRetainedInput`, `captureZcodeInput`, `zcodeUndeliveredFence`, `zcodeRetainedAttemptReceipt`; `-workspace-lifecycle` 178 — `workspaceProcessProbe`, `nativeHookTurn`, `workspaceInputBoundary`, `parseNativeOwnerProof`, `nativeOwnerCancellationMatches`.
- Rust `zcode/app_server` 353 реализует запуск, hello и кадры; `connection` 531 — запросы и закрытие; `read` 311 — `initialize`, `listSessions`, `readSession` с existing-only и нормализация сообщений, не полная карточка. `create` 245 — `create_once` с проверкой ответа; `models` 34 — конфигурация и pin, не живой каталог.
- `queue` 917 собирает фрагменты, проверяет CRC, подписку, эпоху и ревизию; `resume` отправляет `sendConversationCommandV4` с `setAutoDrain`, **не** 44 или 32. Снимок — лишь вход для 54. `control` 256 — подготовка и журнал попытки очереди; `workspace` 157 — наблюдение экземпляра; `recovery` 71 читает через `AhapOpenCode`, не исполняет 42. Нельзя переносить `retryRetainedInput` как обычный повтор отправки.

### MiniMax Code

- `minimax-code` 985 — `MinimaxCodeAdapter`: объединяет хранилище, активность и управление, различает обычную и активную отправку. `-active` 197 — `readMinimaxRuntimeCandidateIds`, `readMinimaxActiveSessions`; `-runtime-activity` 228 — `minimaxRuntimeStatePath`, `readMinimaxRuntimeActiveSessions`; `-native-session` 13 — `readMinimaxNativeSession`.
- `-control` 416 — `MinimaxCodeControl`, `minimaxExecArgs`, манифест, API и таймаут CLI; `-store` 19 — `MINIMAX_CODE_SESSION_STORE`, `MINIMAX_CODE_HARNESS_CWD`; `-thread-goals` 81 — `readMinimaxThreadGoals`.
- Rust `minimax_code/mod` 99 — `StoredMessages::read_messages` сверяет manifest/sessionId и читает `messages.jsonl`. Не обнаруживает активный runtime и не управляет им.

### Fast Agent, Hermes, Qoder, ACP

|Семейство|TS: файлы, экспорт, поведение|Rust: файлы, проверенная граница|
|---|---|---|
|Fast Agent|`fast-agent` 629 `FastAgentFileAdapter`: инвентарь, история, модели, создание и запуск своего runtime; чужой persisted home только для чтения, stop отказывает|`fast_agent/mod` 91 `FastAgentReader::read_messages`: проверяет `session.json`, читает `history_*.json`, не запускает runtime|
|Hermes (TS удалён)|`hermes/adapter` 955 `HermesAdapter`, `hermes/index` 2 реэкспорт (удалены, см. `hermes-rust-parity.md`): MCP, задачи gateway и локальные CLI jobs, прогресс, остановка, ответвление и события|`hermes/mod` 65 `HermesReader::open/list`, MCP initialize, `conversations_list`, `read_messages` через tools/call, история `complete:false`; нет владельца job|
|Qoder (TS удалён)|`qoder` 296 `QoderAdapter` (удалён, см. `qoder-rust-parity.md`): файлы проектов, продолжение CLI, остановка, локальный выбор модели|`qoder/mod` 86 `QoderReader::read_messages` проецирует роли, текст и UUID; это вход для экспорта, не готовый 20/21|
|ACP|`acp` 533 `AcpAdapter`: дочерний процесс, согласование возможностей, загрузка, prompt, отмена, события, ответы на запросы прав|`acp/stdio` 85 `open/notify/request`; `acp/mod` 87 `AcpReader` проверяет возможности `session/list` и `session/load`, собирает только `session/update` нужной сессии; не отвечает на разрешения|

### BrowserChat, ChatGPT и Z.ai

- `browser-chat` 631 — `BrowserChatAdapter`, `browserChatNativeId`: единая поверхность обоих провайдеров; `browser-chat-loader` 76 — `configuredBrowserProviderIds`, `loadBrowserChatProviderAdapter`, `loadBrowserChatAdapters`. Методы драйвера `stopTurn` не публикуют 36 автоматически; `stopSession` делегирует `cancelTurn`.
- `browser-chat-drafts` 173 `BrowserChatDraftStore`, `-history-cache` 284 `BrowserChatHistoryCache`, `-inventory-cache` 119 `BrowserChatInventoryCache`, `browserChatInventoryRoot`, `browserChatInventorySummary`; `-api-scripts` 401 — активные и пассивные списки, `chatgptMessagesApiScript`, `zaiMessagesApiScript`, `zaiMoveToProjectScript`; `-new-page` 575 — `verifyNewChatAccountScope`, `openOwnedBlankChatPage`, `dedupeVerifiedChatGptOwnedTabs`, `submitFirstChatMessage`.
- `chatgpt-mac-cdp-driver` 1639 — `ChatGptMacCdpDriver`, `createBrowserChatDriver`, `parseChatGptPages`, `pickChatGptPage`, `chatGptTabPath`, `isPromptPollingOptedIn`; `chatgpt-userio-driver` 213 `UserIoChatGptDriver`. `chatgpt-archive` 31 `chatgptArchiveScript`; `-full-conversation` 70 `chatgptFullConversationApiScript`, `chatgptConversationMessages`, разбиение и очистка; `-passive-history` 118 `chatgptPassiveHistoryScript`.
- `chatgpt-background-budget` 61 `ChatGptBackgroundBudget`, `-background-navigator` 77 `ChatGptBackgroundNavigator`, `backgroundChatClickScript`, `-bayes-backoff` 214 `ChatGptBayesBackoff`, `getChatGptBayesBackoff`, `-request-trace` 149 `ChatGptRequestTrace`: фоновые переходы, ограничения запросов и наблюдение.
- Z.ai — драйвер, не самостоятельный `HarnessAdapter`: `zai-cdp-driver` 1125 `ZaiCdpDriver`, `createBrowserChatDriver`, `parseZaiPages`, `pickZaiPage`, `zaiTabPath`, список проектов; `zai-userio-driver` 197 `ZaiUserIoDriver`; `zai-archive` 28 `zaiArchiveScript`; `zai-full-conversation` 35 `zaiFullConversationScript`. Архив есть у обоих драйверов, проекты проверять по выбранному транспорту.
- Транспорт: `mac-mini-chrome-transport` 96 `MacMiniChromeTransport`, `parseChromeEvaluation`; `direct-cdp-page-tools` 317 `DirectCdpPageTools`; `userio-agent-channel` 160 `UserIoAgentChannel`, `userIoAccountScope`, `userIoMessageDiagnostic`, `userIoUnknownMessage`; `userio-dot` 193 `UserIoDotClient`.
- `vibe-async-evaluation` 196 `evaluateVibeAsync`; `vibe-chrome-transport` 737 `VibeChromeTransport`, `VibeChromePageTools`, `VibeMcpPort`, `vibeStdioParameters`, `vibeOwnershipNamespace`, `vibeOperationReceipt`, `parseVibeEvaluation`, `normalizeVibePages`, `normalizeVibeSnapshot`. `browser-runtime-settings` 90 `browserTransportSettingsFromEnv`, `resolveVibeSettings`, `resolveMacMiniSettings`, проверки SSH и путей.
- `browser-mcp-profile` 46 `validateBrowserMcpUrl`, `readProtectedBrowserMcpToken`; `browser-owned-tab` 139 `ownedTabMarker`, `ownedTabUrl`, `resolveOwnedTab`, `claimOwnedTab`; `canonical-browser-actions` 132 `CanonicalBrowserActions`, `validBrowserInputId`.
- Rust `browser/mod` 352 — конфигурация и запуск; `protocol` 717 — `Runner::dispatch` после initialize, 01/06/10/23/30/32/35; `getRecoveryBoundary` и `getMessageAttachment` вне этих 54. `sessions` 1937 реализует list/get/messages/create/send/cancel, `drafts` 1418 различает подготовку и неопределённую отправку, `page` 1275 и `port` 547 проверяют вкладку, маршрут и аккаунт; `extension` 329 и `cdp` 542 — транспорт. Это не доказательство совместимости UserIO, Vibe или Mac Mini.
- `chatgpt/mod` 1015 — создание, привязка аккаунта, первый ввод; `native` 640 — чтение, активность, отправка, отмена и квитанция; `answer_ready` 536 и `answer_ready_edge` 557 — решение о завершении и наблюдатель, не 04 Codex. `zai/mod` 1055 и `native` 320 — список, проверка scope, история, первый ввод, сообщения и отмена; `chrome_tests` 747. `transcript_page` не публикует 24. Общий сервер не означает общую сессию.

### Внешние процессы и реестр

- `external-process` 348 — `ExternalProcessAdapter`: запуск, RPC, события и остановка процесса. `external-registry` 258 — `EXTERNAL_ADAPTERS_ENV`, `parseExternalAdapterEntries`, `splitExternalAdapter`, `withExternalAdapterFallback`, `applyExternalAdapterOverrides`, `applyExternalAdapterOverridesToLiveAdapters`. Реестр не отдельный HarnessAdapter. Старый split разделяет чтение и запись, может подписать обоих; использовать его для передачи владения нельзя.
- Rust `external/mod` 46 — `ExternalMessages::configured` выбирает совпадающий процесс для `getSessionMessages`. `ahap` 1017 — `AhapClient` запускает процесс, согласует возможности и вызывает RPC; `ahap_contract` 643 — описания, `by_name`, `by_tool`, `may_retry`. Общий клиент не заменяет политику реестра. Общие TS `index` 15 — реэкспорты, `quota-failure` 187 — `normalizeQuotaResetAt`, `terminalQuotaFailure`, `splitProviderModel`, `safeNativeErrorField`, `normalizeSendAdmission`.

## Целевая граница и переключение

**Отдельный AHAP-процесс обязателен по AGENTS.md.** Встроенный trait экономит сериализацию и запуск, но создаёт второй путь вызова, разделяет память с ядром и не изолирует падения. Допустим общий Rust-trait **внутри** процесса для тестирования портов. Ядро видит только AHAP. Один исполняемый файл с выбором профиля допустим; процесс долгоживущий, без запуска на каждый вызов. Не добавлять интерфейс из 54 дублированных заглушек.

1. Реестр разрешает профиль → команду и окружение → `AhapClient` → stdio JSON-RPC 2.0 → Rust-диспетчер → порт провайдера. Сопоставить harness и версию при `initialize`, затем один `init` на соединение. Отделить диагностику stderr от stdout. Размеры, дедлайн и число запросов ограничены. Проверить также фоновые recovery, автопилот, MCP и прямые native-ветки: для переключённого профиля все проходят ту же проверку владельца.
2. Диспетчер сверяет `by_name` и объявленные методы; `params/result` — описания, не валидаторы: нужны типизированные декодеры, проверка ID, формы результата и ошибки. `Requirement::Required` (01, 06, 10, 32, 34, 45, 46) относится к TS; частичный профиль не рекламирует отказ, возвращает `-32601`. Для допуска сравнивать с используемыми возможностями конкретного профиля. Новая операция вне контракта — сначала отдельное согласование AHAP, без скрытого прямого RPC из ядра.
3. Чистая функция получает состояние, команду, `now_ms`, конфигурацию и наблюдения; возвращает новое состояние и описание эффекта. Край выполняет I/O и возвращает наблюдение. `Effect::Read` и `may_retry` — необходимое условие повтора, дополнительно нужны бюджет, та же цель и поколение. `Connection` заново устанавливается на новом соединении; `Mutation`, включая вычитывающий очередь `pollEvents`, не повторять. Подписка и pull не должны дважды доставлять событие; тестировать все 12 видов, разрыв, порядок и `dropped`.
4. Предлагаемый флаг владельца `adapter_backend=ts|rust` на экземпляр профиля, по умолчанию прежний маршрут. Флаг задаёт желаемое состояние, не переключает активный процесс напрямую. Ключ владения — хост, нативный профиль/аккаунт и нативная сессия, без названия реализации; до создания — ключ операции и резерв профиля. Связать алиасы CLI/SDK и адреса черновика с итоговым ID. Использовать существующую аренду и журнал, проверить атомарность между процессами.
5. Остановить приём новых эффектов для профиля, дождаться завершения хода, запросов прав и очереди; сохранить курсор и квитанции. При неизвестном исходе заморозить переход до сверки с нативной историей по inputId. Теневое сравнение только на записях или изолированных данных: даже чтение может активировать SDK или вкладку.
6. Отписать и остановить старый процесс, подтвердить выход вместе с дочерними писателями и освобождение вкладки. Атомарно сменить владельца с увеличением поколения; перед каждым эффектом проверять поколение под той же блокировкой, отклонять запоздалые события. Истечение аренды без подтверждения остановки не разрешает второй запуск. После сбоя продолжать переход по журналу, не угадывать владельца.
7. Запустить выбранный процесс, проверить возможности и точное чтение, восстановить одну подписку, открыть очередь. При ошибке оставить профиль закрытым. Откат — тем же протоколом в обратную сторону, без fallback на отдельном вызове и без повторной отправки. После успешного окна наблюдения убрать TS из запуска профиля; удаление старых файлов только после отключения последнего потребителя.

Владельцу нужно выбрать **профили и обязательные режимы**, а не тип подключения: сохранять ли CLI параллельно SDK/app-server для разных сессий, какие из UserIO/Vibe/Mac Mini необходимы, допустим ли внешний SDK-хост при отсутствии эквивалента Rust. По умолчанию сохраняем прежние профили, не подменяем SDK CLI и не включаем неполный маршрут. Решение о первом переключении и сроке хранения отката — у владельца.

## Очередь поставки

25 PR, бюджет — добавленные строки Rust **вместе с тестами**, предел 600 на PR и на файл. Вынесение кода из больших модулей не маскировать переносом строк. Не увеличивать уже oversized-файлы. Номера зависимостей означают слияние; остальные ветки можно вести параллельно с разными файлами. В колонке тестов — имена без `tests/` и `.test.ts`, `@` означает `src/adapters/`. Переносить проверяемые условия, не переписывать тестовый раннер.

Исключение для OpenCode: `opencode-{first-user-message,message-projection,prompt-timeout,stop,client-permissions,rename}` находятся в `packages/agent-resume/tests/`.

|PR|После|Кто / лимит|Результат и критерий приёмки|TS-источник сценариев|
|---|---|---|---|---|
|01|—|Astra 450|Общий диспетчер и проверка методов: неизвестный метод, неверные параметры, расхождение объявления и вызова обнаружены|ahap-legacy-read-runner, ahap-browser-runner|
|02|01|Astra 500|Состояние соединения, подписка, pull и потери; разрыв после mutation не даёт второго эффекта|ahap-opencode-runner, @external-registry|
|03|01|Astra 550|Реестр и выбор единственного маршрута, без split; пустая конфигурация сохраняет прежний выбор|@external-registry|
|04|02,03|Astra 600|Передача аренды, журнал и поколение: гонка старта, авария во время смены, откат без второго писателя|session-supervisor, codex-delivery-receipts|
|05|01|Terra 400|Браузерный сервер как эталон: проверить реальные объявления, чтение и отмену на изолированной вкладке|ahap-browser-runner, ahap-browser-foreground|
|06|01|Terra 480|OpenCode: обернуть read, страницы, каталог и create; не терять связь и первый ввод|opencode-native-raw, opencode-first-user-message, opencode-message-projection|
|07|06,02|Astra 600|OpenCode: очередь, steer, отмена, сопоставление событий и admission; не выдавать timeout за отказ|opencode-prompt-timeout, opencode-stop, opencode-quota-admission|
|08|07|Astra 580|OpenCode: согласовать recovery, права и операции с деревом; проверить запрет на чужого потомка|opencode-native-recovery, opencode-client-permissions, opencode-native-subagent-guard, opencode-rename|
|09|01|Terra 500|ZCode: кадры, точное чтение, каталог и создание с pin; не запускать workspace ради истории|zcode-protocol, ahap-zcode-model-pin, zcode-native-transcript|
|10|09,02|Astra 560|ZCode: статус, активность, проекты и очередь; stale revision не включает autoDrain|@zcode-status, zcode-active-runtime, zcode-project-list, zcode-queue-processing|
|11|10,04|Astra 600|ZCode: отправка и отмена, владение черновиком и восстановление после падения; чужой ввод не повторяется|zcode-owned-draft, zcode-undelivered-delivery, zcode-workspace-lifecycle, ahap-zcode-runner|
|12|01|Terra 480|Codex app-server: метаданные, страницы и модели; сравнить архив и порядок сообщений|codex-native-projection, codex-message-turns, codex-archive-path|
|13|12,02|Astra 580|Codex: создать, переименовать, архивировать, сверить настройки и ограничения прав после записи|codex-app-server-sandbox.integration, codex-native-permission|
|14|13,04|Astra 600|Codex: start/steer/interrupt и восстановление по квитанции, проверить квоту и отсутствие повторной отправки|codex-delivery-receipts, codex-resume-receipt, codex-quota-guard, ahap-codex-runner|
|15|01|Terra 440|Qoder и общий край CLI: ограниченный запуск, чтение проектов, продолжение и остановка только своего процесса|qoder-adapter|
|16|15,12|Astra 500|Codex CLI: история, exec resume, модель и квота; не передавать CLI-сессию app-server по совпадению ID|codex-adapter, codex-quota-guard|
|17|15|Terra 520|Claude CLI/Web: список, дерево, чтение и управление собственным процессом, отличить Web interrupt от CLI stop|claude-native-smoke, claude-web-wire|
|18|17,02,04|Astra 600|Claude SDK: проверить доступный нативный протокол, поток, busy, разрешения и admission; при отсутствии эквивалента оставить SDK выключенным в Rust|claude-sdk-lifecycle|
|19|15|Terra 480|Fast Agent: чтение, каталог и запуск своего runtime; чужой home не изменяется|fast-agent-file-adapter, fast-agent-runtime-script|
|20|02,15|Astra 590|ACP: list/load, prompt/cancel, смена модели и permission request; чужие session/update отфильтрованы|qoder-adapter, session-supervisor|
|21|02,15|Astra 600|Hermes: развести gateway и job, сверить прогресс, отмену и повторное подключение без второго запуска|hermes-adapter, hermes-gateway-task, hermes-conversion|
|22|01|Terra 420|MiniMax: объединить точное чтение, активность, cwd и цели; старый след не означает активность|minimax-native-exact-read, minimax-active-runtime, minimax-goal-source|
|23|22,04,15|Astra 550|MiniMax: контрольный API, exec и остановка; при неизвестном результате API не стартует CLI|minimax-exec-policy, minimax-hook-control, harness-mesh-minimax-delivery, harness-mesh-minimax-stop|
|24|05,04|Astra 600|ChatGPT/Z.ai: сравнить границы аккаунта, первый ввод и архив; отдельно проверить владение для CDP, UserIO, Vibe и Mac Mini, неподтверждённое не объявлять|chatgpt-mac-cdp-driver, chatgpt-account-archive, zai-foreground-draft, zai-queue-delivery, browser-vibe-ownership, vibe-chrome-transport|
|25|04,05 и PR выбранного профиля|Astra 500|Сквозное переключение и откат на изолированном профиле; проверить все входы, точный ID, одну запись и один поток событий|@external-registry, session-supervisor, ahap-browser-vibe-selection|

**Распараллеливание.** После 01 одновременно идут граница 02–04, браузер 05, OpenCode 06, ZCode 09, Codex 12, CLI 15 и MiniMax 22. Общий диспетчер меняет только владелец 01–02, реестр — 03–04; семейства поставляют собственные модули и записи тестов. 25 сначала прогнать на браузере, затем применять тот же сценарий к каждому кандидату без ожидания всех остальных.

**Граница оценки.** Это план переноса с повторным использованием нативных портов, не обещание переписать все драйверы за 25 PR. Особенно неопределённы SDK, транспорт браузера и операции ZCode за пределами очереди. До начала каждого семейства составить разность `T − A` по реально включённым режимам и привязать каждый метод к проверке. Если обязательная операция не помещается, заменить менее приоритетный слот по решению владельца или оставить профиль на TS до следующей серии. Не закрывать семейство по факту слияния его PR.

**Готовность каждого PR:** сначала падающий тест на расхождение, затем таблицы чистых решений без I/O и один изолированный сквозной тест на путь. Проверить ошибки, пустые страницы, курсор, ограничения режима, разрыв сразу после эффекта. Прогнать тесты крейта по AGENTS.md, для бинарников также `cargo check --bins` и настоящий обмен кадрами. Никакого нового TS.

**Готовность профиля:** все используемые `T` подтверждены через `initialize` и фактический вызов, отказ не рекламируется, нет потери событий без учёта, доказан маршрут от потребителя до нативной квитанции и обратно. На двух конкурирующих стартах и при откате — один владелец, одна отправка, ни одной поздней записи. Сохранить обезличенное сравнение, перечень неподдерживаемых режимов и решение владельца о флаге.
