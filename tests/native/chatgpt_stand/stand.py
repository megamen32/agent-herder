"""The fake chatgpt.com world and the owner profiles of herder that use it (see README.md)."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import time
import uuid

HERE = Path(__file__).resolve().parent
# Its own for every run: herder keeps the chats it holds open in one file per browser of the machine (tab_pins).
BROWSER_ID = f"fixture-{uuid.uuid4()}"
CHATGPT = "chatgpt-maha-srv"
OPENCODE = "opencode-local"


def write_private(path, value):
    path.write_text(json.dumps(value))
    path.chmod(0o600)


def private_dir(path):
    path.mkdir(mode=0o700)
    return path


class World:
    """The world process and its journal (world.jsonl: sends, page events, bridge calls)."""

    def __init__(self, root, site="chatgpt"):
        self.dir = private_dir(root / "world")
        self.err = root / "world.err"
        self.log = open(self.err, "w")
        self.process = subprocess.Popen([shutil.which("node"), str(HERE / "world.mjs"), str(self.dir)],
                                        env={**os.environ, "BROWSER_ID": BROWSER_ID, "SITE": site},
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log, text=True)
        self.ready = self.answer("ready", self.process.stdout.readline())

    def gone(self, command):
        """Why the world cannot answer: its exit and the last of its stderr (a dead world is not a JSON error)."""
        return RuntimeError(f"the world process is gone, exit {self.process.poll()} "
                            f"(asked {command}): {self.err.read_text()[-800:]}")

    def answer(self, command, line):
        if not line.strip():
            raise self.gone(command)
        return json.loads(line)

    def ask(self, command):
        name = next(iter(command), "page")
        if self.process.poll() is not None:
            raise self.gone(name)
        self.process.stdin.write(json.dumps(command) + "\n")
        self.process.stdin.flush()
        return self.answer(name, self.process.stdout.readline())

    def page(self, tab, js):
        return self.ask({"tab": tab, "js": js})

    def rows(self, kind):
        lines = (self.dir / "world.jsonl").read_text().splitlines()
        return [row for row in map(json.loads, lines) if row["kind"] == kind]

    def flag(self, name, value="", on=True):
        path = self.dir / name
        path.write_text(value) if on else path.unlink(missing_ok=True)

    def close(self):
        self.process.terminate()
        try:
            self.process.wait(15)
        except subprocess.TimeoutExpired:
            self.process.kill()
        self.log.close()


def wait_for(read, seconds=30):
    """The first truthy answer of `read`, or its last answer when the time is up."""
    until = time.monotonic() + seconds
    while not (value := read()) and time.monotonic() < until:
        time.sleep(0.2)
    return value


def bridge_config(root, world):
    config = root / "bezbrowser.json"
    write_private(config, {"browser_id": BROWSER_ID, "client_id": "herder-browser", "stdio_command": [
        shutil.which("node"), str(HERE / "proxy.mjs"), world.ready["sock"]]})
    return config


def owner_profiles(bins, home, world, config, env, opencode_url=None, harness="chatgpt", instance=CHATGPT):
    """Profiles of one owner database: the browser account, and OpenCode when its URL is given."""
    protected = private_dir(home / "herder-owner-home")
    seed = json.loads(subprocess.check_output([str(bins["ahap-owner-bootstrap"]), str(protected)], env=env, text=True))
    if "database" not in seed:
        seed = json.loads(Path(seed["profile_seed"]).read_text())
    base = {key: seed[key] for key in ("database", "gate", "generation")}
    common = {"principal": "stand-owner", "node": "stand", "executable": str(bins["herder_native_stdio"]),
              "cwd": str(home), "code_home": str(home)}
    owners = {harness: {"kind": harness, "instance": instance, "ahap_env": {
        "AHAP_BROWSER_TRANSPORT": "bezbrowser", "AHAP_BROWSER_ACCOUNT_SCOPE": world.ready["scope"],
        "AHAP_BEZBROWSER_CONFIG": str(config)}}}
    if opencode_url:
        owners["opencode"] = {"kind": "opencode", "instance": OPENCODE, "ahap_base_url": opencode_url}
    paths = {}
    for name, owner in owners.items():
        paths[name] = Path(base["database"]).with_name(f"{name}.json")
        write_private(paths[name], {**base, "owner": {**common, **owner}})
    return paths


def base_env(home):
    node = os.path.dirname(shutil.which("node"))
    return {"HOME": str(home), "PATH": f"{node}:{os.defpath}", "LANG": "C.UTF-8"}
