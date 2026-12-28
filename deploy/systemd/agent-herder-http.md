# Agent Herder Rust HTTP unit

Проверка манифеста выполняется без установки unit и без обращения к systemd manager:

```sh
systemd-analyze verify deploy/systemd/agent-herder-http.service
python3 - <<'PY'
from pathlib import Path

unit = Path("deploy/systemd/agent-herder-http.service").read_text()
required = (
    "ExecStart=%h/agents-projects/agent-herder/crates/herder-http/target/release/herder-http",
    "--trusted-owner-profile %h/herder-artifacts/installed-v1/herder-owner-home/authority/profile-process-leases-native-3b1169868914-d16539f44e0e9f35af4f.json",
    "--listen 127.0.0.1:19089",
    "--web-root %h/agents-projects/agent-herder/dist/web-static",
    "Restart=on-failure",
    "KillSignal=SIGINT",
    "TimeoutStopSec=30",
)
missing = [item for item in required if item not in unit]
if missing:
    raise SystemExit("missing unit contract: " + ", ".join(missing))

for path in (
    Path.home() / "agents-projects/agent-herder/crates/herder-http/target/release/herder-http",
    Path.home() / "herder-artifacts/installed-v1/herder-owner-home/authority/profile-process-leases-native-3b1169868914-d16539f44e0e9f35af4f.json",
    Path.home() / "agents-projects/agent-herder/dist/web-static/index.html",
):
    if not path.exists():
        raise SystemExit("missing runtime path: " + str(path))
print("static unit contract: PASS")
PY
```

## Список профилей без перезапуска

Необязательный флаг `--owner-profile-list PATH` (один раз) задаёт файл
`{"version":1,"profiles":["/abs/profile.json", ...]}`. Профиль из списка заменяет
`--trusted-owner-profile` того же instance, остальные добавляются. Проверки файла
те же, что у профиля (владелец, права 0600, без симлинков). Смена только
`owner.executable` или `owner.ahap_script` переключает раннер без перезапуска;
прочие изменения требуют перезапуска, и сервис в это время продолжает работать.
Состояние по каждому instance пишется в `<PATH>.status.json`. Подробности:
[docs/external-adapter-protocol.md](../../docs/external-adapter-protocol.md),
раздел «Updating an adapter without restarting herder».

### Команды

Обновить, добавить или вернуть адаптер на работающем сервисе. Без `--apply`
печатается только план:

```sh
python3 deploy/fleet/adapter_refresh.py update --runner /abs/<sha>/herder_native_stdio SHA256 [--instance NAME] --apply
python3 deploy/fleet/adapter_refresh.py add --profile /abs/profile.json --apply
python3 deploy/fleet/adapter_refresh.py rollback --to /abs/owners.json.<UTC>.bak --apply
```

`update` без `--instance` берёт все раннеры того же имени, которые сервис может
заменить на ходу. Команда ждёт, пока сервис сообщит `current` и новый процесс
окажется с нужным SHA-256, и проверяет, что PID сервиса не изменился. При ошибке
или по сроку она сама возвращает прежний список. Ход, который уже идёт,
заканчивается на старом раннере, поэтому ожидание может занять минуты.

Флаг вводится один раз обычным выкатом с перезапуском:
`rollout-rust-http.py ... --owner-profile-list /abs/owners.json`. Файла может ещё
не быть, тогда создаётся пустой список. Следующие выкаты флаг сохраняют. Выкат с
`--chatgpt-runner` убирает обновлённые им instance из списка, иначе список вернул бы
старый раннер, и оставляет копию прежнего списка рядом.
