# Одинаковые проверки во всех репозиториях

- **PR:** короткая проверка, несколько минут. Черновик не проверяется, пока его не переведут в готовые.
- **`integration`** (Agent Herder): один полный прогон на всех готовых участников после короткой проверки объединённого дерева на `integration-preflight`. Другие проекты пока не используют эту очередь.
- **`main`:** если файлы те же, что прошли в пачке, ничего не повторяется. Иначе полная.
- **Выкат:** только с коммита, у которого полная проверка зелёная, и со штатным откатом: прежняя версия остаётся рядом, после запуска проверяется настоящий путь пользователя, при неудаче прежняя возвращается сама.

Репозиторий без проверок зелёным не считается: `merge-green` его PR не вливает.

## Подключить репозиторий

Файл `.github/workflows/ci.yml`; вместо `<commit>` полный номер коммита agent-herder, чтобы чужая правка не меняла проверки сама:

```yaml
name: CI
on:
  push:
    branches: [main]
  pull_request:
    types: [opened, synchronize, reopened, ready_for_review, labeled]
concurrency:
  group: ci-${{ github.ref }}
  cancel-in-progress: ${{ github.event_name == 'pull_request' }}
permissions:
  contents: read
  actions: read
jobs:
  ci:
    uses: megamen32/agent-herder/.github/workflows/project-ci.yml@<commit>
    with:
      node: '22'
      short: npm ci && npx tsc --noEmit && npm test
      full: npm run build && npm run test:e2e
```

- Приватный репозиторий тратит минуты: `runner: '["self-hosted","linux"]'`. Чужие PR на своей машине не запускаются.
- Несколько команд пишутся через `|`, каждая с новой строки; первая упавшая останавливает проверку.
- Своя сложная сборка (herder, BezHands) остаётся своей, но держит те же три правила: короткая на PR, полная по метке `full-ci`, отметка `tested-…-<дерево>` вместо повтора на `main` (образец: `scripts/tested-tree.py`).
