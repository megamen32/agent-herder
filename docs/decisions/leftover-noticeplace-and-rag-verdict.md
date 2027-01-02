# Notice Place и RAG: сверка сохранённых веток, 2 января 2027

Источник: [agent-herder/leftover-noticeplace-and-rag-verdict](https://agent.bezrabotnyi.com/unfinished?plan=agent-herder), из `leftover-1798881911`. База Herder: `253fecb8e55aebf70d79126cfb563921eec5dc04` (`origin/main` и `herder-http` на порту 18787 server-100). База Notice Place: `ab1a137a404432de208d414abe6690341debc8ba`. Проверка не брала задания из живой очереди, не запускала сессий, не отправляла уведомлений и не читала рабочие чаты или векторное хранилище.

## Notice Place: обычный запуск заменён; два свойства не сохранились

`leftover/1798799110-herder-noticeplace-native-contract-20261209-52c4c9ba` (`4ec19c148`, реализация `52c4c9ba4`) описывала один новый ввод для анализа без починки и автопродолжения; повтор исходного запроса возвращает прежнюю квитанцию; наблюдение привязано к операции и нативному вводу. Случаи заданы в `v1-noticeplace-diagnosis-once.test.ts` и `v1-noticeplace-diagnosis-messages.test.ts`. Старый запуск и его HTTP-формат не переносить.

- **Обычный запуск и отчёт есть.** Текущий [контракт Notice Place](https://github.com/megamen32/noticeplace/blob/ab1a137a404432de208d414abe6690341debc8ba/docs/repair-worker-pull-api.md) — pull с устойчивым ключом, lease, heartbeat и идемпотентным `report`. [`np-repair`](../../crates/herder/workflows/np-repair.ts) хранит задание и фазу, использует `ask`, при неизвестном исходе ищет прежнего исполнителя и отдельно повторяет отчёт. Отчёт не закрывает инцидент без проверки источника. В Rust `POST /api/automation/project-launch` намеренно отсутствует ([контракт маршрутов](../../crates/herder-http/src/operator/connections.rs)); оставшийся MJS-лаунчер импортирует удалённый TS-бандл, а тест подставляет заглушки. Это не рабочий старый фасад и не причина его восстанавливать. #2056 и #2253 касаются раздачи/допуска, не точной привязки результата.
- **Нет отдельного режима «только диагноз».** `workerPrompt` для `kind: "diagnosis"` безусловно начинает с *“Find the cause of this incident and repair it”*; `job.prompt` появляется только ниже основных инструкций. `work` может доставлять реплики оператора в дочернюю сессию или снова вызвать `ask` при продолжении. Старый контракт отличал явную одноразовую диагностику от обычного repair-first. Не менять default Notice Place.
- **Нет гарантии точного чтения при конфликте привязки.** [`observeTurn`](../../crates/herder/src/bin/herder_ahap_opencode/main.rs) читает историю до prompt ID из квитанции, но общий [`opencode_observation`](../../crates/herder/src/adapters/opencode/read/workflow.rs) выбирает последнюю assistant-строку из хронологического окна. [`opencode_turn_len`](../../crates/herder/src/workflows/remote_poll.rs) оставляет второй user-ввод внутри окна, если до него не было stop. Контрпример по исходникам: `A(user,t1)`, `B(user,t2)`, `C(assistant,t3,parent_id=B,stop,partial=false)`, активной работы нет. Для квитанции `A` окно содержит все три строки, `C` устанавливает `terminal_turn=true` и становится ответом `A`. Старый TS отвергал второй user-ввод; восстанавливать общий запрет на входящую почту не нужно, но порядок и idle не могут перевесить явную привязку к `B`. Уже есть заготовка Rust-фикса `maha-dot/herder-leftover-notice-exact-parent-20261231` (`1be63cd10`, локальная сохранённая ветка), но её нет в `main`, и общий AHAP reader находится в другом файле. Продолжить от её регрессионного случая, не брать патч целиком. Это трассировка исходников, не запуск Rust-теста.

## RAG: предел скрывает уже проиндексированное совпадение

`leftover/rag-paging-fixture-20261230` (`129f6f4d2`) добавляла только проектирование и фикстуру курсора. В `main` уже есть тот же запрос по immutable ключу (`7b2504967`), bounded sweep (`30425eb72`) и точный поиск метаданных (`2eb2b96f3`), с проверками области владельца и membership proof. Ветка больше не нужна.

Но [`SessionSearch`](../../crates/herder/src/bin/herder_native_stdio/owner_reads/handle_read.rs) один раз строит `allowed_rows` из `registered_corpus_with_limit(..., REGISTRY_LIMIT, ...)`: **2048 новейших строк регистрации до проверки членства**, потом допуски и фильтры. И полнотекстовый поиск, и список `session_id` для векторного запроса получают только эти допустимые адреса; курсор выдачи перелистывает уже найденные совпадения, а `registry_truncated` только сообщает об усечении. Фоновый индексатор использует тот же ограниченный discovery, а `bounded_candidate` повторяет ограничение при получении разрешения на чтение текста. Точный lookup метаданных сам по себе такого разрешения не даёт.

**Измерение на фикстуре.** Единственное допустимое совпадение уже находится в FTS, но его регистрация на позиции 2049. Текущий SQL и фильтр FTS возвращают **0**; контроль с обходом двух страниц возвращает **1**, а совпадения без допуска и вне области остаются исключены. Это потеря результата в воспроизводимой фикстуре, не оценка частоты на бою. Векторный путь проверен по входному фильтру в исходниках, не по запросу в Qdrant.

Из корня checkout: `sed -n '/^```python$/,/^```$/p' docs/decisions/leftover-noticeplace-and-rag-verdict.md | sed '1d;$d' | python3 -B -`. Фикстура извлекает реальный SQL выбора/страниц и предикат полнотекстового поиска v5, применяет реальную миграцию FTS v5 в SQLite `:memory:`. Членство задано фикстурой на входе в поиск; настоящий `ListingProofs` этим скриптом не тестируется (пограничный случай с настоящей проверкой членства задан в [`metadata_exact_tests.rs`](../../crates/herder/src/rag/scope/metadata_exact_tests.rs)).

```python
import json
import re
import sqlite3
from pathlib import Path

root = Path("crates/herder/src")
read = lambda name: (root / name).read_text()
limit = int(re.search(r"REGISTRY_LIMIT: usize = (\d+)", read("rag/scope.rs"))[1])
bounded_sql = re.search(r'db\.prepare\("(SELECT b\.session_ref[^"]+)"\)',
                        read("rag/scope/authority.rs"))[1]
page_sql = re.search(r'const PAGE_SQL: &str = "([^"]+)"',
                     read("rag/scope/metadata_paging.rs"))[1]
predicate = re.search(r"WHERE \{table\} MATCH t\.term AND f\.session_ref IN "
                      r"\(SELECT value FROM json_each\(\?2\)\)",
                      read("search/messages/global.rs"))[0].format(table="session_search_fts")

db = sqlite3.connect(":memory:")
db.executescript("""
    CREATE TABLE session_bindings(session_ref TEXT PRIMARY KEY, node_ref TEXT,
        instance_id TEXT, native_session_id TEXT, UNIQUE(node_ref, instance_id, native_session_id));
    CREATE TABLE lineage(session_ref TEXT PRIMARY KEY, creator_ref TEXT);
    CREATE TABLE humanstop_sessions(session_ref TEXT PRIMARY KEY, authority_generation TEXT);
    CREATE TABLE session_search_state(snapshot_id TEXT);
    CREATE VIRTUAL TABLE session_search_fts USING fts5(session_ref UNINDEXED, content);
    PRAGMA user_version=4;
""")
db.executescript(read("store/migration_v4_v5.sql"))
db.create_function("herder_writer_version", 0, lambda: 5)
scope = ("owner", "node", "instance", "generation")

def put(native, match=False, owner="owner"):
    db.execute("INSERT INTO session_bindings VALUES (?,'node','instance',?)", (native, native))
    db.execute("INSERT INTO lineage VALUES (?,?)", (native, owner))
    db.execute("INSERT INTO humanstop_sessions VALUES (?,'generation')", (native,))
    if match:
        db.execute("""INSERT INTO session_search_messages
            (session_ref, message_id, message_no, role, content, is_final)
            VALUES (?, 'm', 1, 'assistant', 'zirconneedle', 1)""", (native,))

put("old", match=True)
for i in range(limit):
    put(f"a-{i:04d}", match=i == 0)  # matching row, but unproved
put("foreign", match=True, owner="other")

def matches(rows):
    allowed = [native for ref, native in rows if ref != "a-0000"]  # fixture proof outcome
    sql = "WITH terms(term) AS (SELECT ?1) SELECT f.session_ref FROM terms t "
    sql += "CROSS JOIN session_search_fts f " + predicate + " ORDER BY f.session_ref"
    return [ref for (ref,) in db.execute(sql, ("zirconneedle", json.dumps(allowed)))]

bounded = db.execute(bounded_sql, (*scope, limit + 1)).fetchall()
assert len(bounded) == limit + 1 and bounded[-1] == ("old", "old")
first = db.execute(page_sql, (*scope, "", limit + 1)).fetchall()
second = db.execute(page_sql, (*scope, first[limit-1][1], limit + 1)).fetchall()
before, after = matches(bounded[:limit]), matches(first[:limit] + second[:limit])
assert before == [] and after == ["old"] and second == [("old", "old")]
print(f"registry_truncated=true candidates={limit} hits={len(before)}; "
      f"scoped_pages=2 hits={len(after)} ({after[0]}); foreign/unproved=0")
```

Результат на server-100: `registry_truncated=true candidates=2048 hits=0; scoped_pages=2 hits=1 (old); foreign/unproved=0`.

## Три карточки координатору для внесения в общий список

Общие поля: `topic: agent-herder`, `parent: herder-reliable`, `gain: owner`. Список не менялся по инструкции задания.

| ID | Текст и проверка приёмки | Ветка |
|---|---|---|
| `noticeplace-read-only-diagnosis` | «Запустить один разбор инцидента без починки и автопродолжения». Изолированный явный запрос сейчас попадает в repair-first `workerPrompt`; повтор с тем же ключом и перезапуск не должны добавлять новый нативный ввод или включать автопродолжение. Обычная починка остаётся как есть. Проверить на синтетической очереди без уведомлений. | `leftover/1798799110-herder-noticeplace-native-contract-20261209-52c4c9ba` сохранить как спецификацию этой связки запуска и квитанции; TS не переносить. |
| `noticeplace-exact-diagnosis-readback` | «Не принимать ответ на B за итог диагностики A». Сценарий `A,B,stop(parent=B)` даёт ложное завершение A в AHAP; по квитанции A не должно быть ни terminal, ни результата B, а по квитанции B ответ B виден. Проверить границу страниц и отсутствие повтора ввода при чтении; прежнюю поддержку почты внутри активного ask сохранить. | Продолжить существующую `maha-dot/herder-leftover-notice-exact-parent-20261231` (`1be63cd10`, локальная); декабрьская ветка выше — только контракт. |
| `rag-search-past-registry-snapshot` | «Находить допустимое совпадение за 2048 регистрациями». Фикстура выше: 0 вместо 1. Провести ограниченный обход до фактического поиска и фоновой индексации с текущими проверками членства, точной привязки, проекта и ревизии; не расширять допуск, не выдавать бюджет за полное покрытие. | Использовать pager/sweep из `main`; `leftover/rag-paging-fixture-20261230` не нужна. |
