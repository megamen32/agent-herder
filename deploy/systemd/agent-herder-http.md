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
