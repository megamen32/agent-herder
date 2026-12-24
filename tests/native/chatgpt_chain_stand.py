#!/usr/bin/env python3
"""The whole /autopilot chain on the fake chatgpt.com: real herder-http, real runner, real page scripts.

A chat asks for three steps, one per answer. The autopilot finds it, asks the summarizer and the leader
(two more chats), sends «продолжай» and reports to the parent chat once. The minute sweep is real, so a run
takes about ten minutes: this is a manual run before a rollout, not a CI job.

    chatgpt_chain_stand.py --bin-dir <dir> --output <fresh dir> [--drop-events N] [--drop-start N] [--stale N] [--cut N] [--lost-reply N] [--busy N:SECONDS] [--close-work N] [--net-error N] [--full]

N is the number of messages sent so far when the fault starts: the page script goes silent (--drop-events)
or loses the start of every turn (--drop-start), the page's query cache stops (--stale), the site cuts the answer streams (--cut),
the page's requests fail although the site answers them (--lost-reply), or another program holds every tab for SECONDS (--busy).
--close-work closes the tab of the working chat once, --net-error closes the tab of
the summarizer and makes the next page load fail once. --full starts the
chain in a browser with as many tabs as herder allows, where only the working
chat and two finished ones are tabs of herder: it must close a finished one to make room.
"""
import argparse
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import time
import urllib.request

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "chatgpt_stand"))
from stand import CHATGPT, OPENCODE, World, base_env, bridge_config, owner_profiles, private_dir, wait_for, write_private  # noqa: E402

TASK = ("/autopilot\nСделай 3 шага, по одному за ответ: 1) река 2) дерево 3) планета. "
        "Каждый ответ заканчивай «ШАГ N ГОТОВ», после третьего добавь «ГОТОВО».")
ROLES = ("summarizer", "leader", "parent")
BINARIES = ("herder-browser", "herder_native_stdio", "ahap-owner-bootstrap", "herder-http")
STEPS = ("ШАГ 1 ГОТОВ", "ШАГ 2 ГОТОВ", "ШАГ 3 ГОТОВ")


def verdict(sends, worker, parent):
    """Pure: what is still wrong with the chain, from the sends of the world ([] when it is complete)."""
    answers = [send["reply"] for send in sends if send["chat"] == worker]
    reports = [send for send in sends if send["chat"] == parent][1:]
    wrong = [f"{step}: {count} answers" for step in STEPS if (count := sum(step in text for text in answers)) != 1]
    return wrong + ([] if len(reports) == 1 else [f"{len(reports)} reports to the parent"])


class FakeOpenCode(BaseHTTPRequestHandler):
    """An OpenCode server without sessions: its owner instance hosts the workflows, as in production."""

    PAGES = {"/openapi.json": {"openapi": "3.1.0", "paths": {"/api/session": {"get": {}, "post": {}},
                                                              "/api/event": {"get": {}}}},
             "/api/session": [], "/api/session/active": {}}

    def log_message(self, *_):
        pass

    def do_GET(self):
        path = self.path.split("?")[0]
        if path == "/api/event":
            self.send_response(200)
            self.send_header("content-type", "text/event-stream")
            self.end_headers()
            try:
                while True:
                    self.wfile.write(b": idle\n\n")
                    self.wfile.flush()
                    time.sleep(15)
            except OSError:
                return
        body = json.dumps(self.PAGES.get(path, {})).encode()
        self.send_response(200 if path in self.PAGES else 404)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class Herder:
    def __init__(self, binary, profiles, env, home, log):
        self.log = log
        start = log.stat().st_size if log.exists() else 0
        argv = [str(binary), "--listen", "127.0.0.1:0"]
        for name in ("opencode", "chatgpt"):
            argv += ["--trusted-owner-profile", str(profiles[name])]
        with open(log, "a") as output:
            self.process = subprocess.Popen(argv, env=env, cwd=home, stdout=output, stderr=output)
        mark = "herder-http: listening on "
        line = wait_for(lambda: next((line for line in log.read_text()[start:].splitlines() if mark in line), None), 60)
        if not line:
            raise RuntimeError("herder-http did not start: " + log.read_text()[-2000:])
        self.address = line.split(mark)[1].strip()

    def tool(self, tool, /, **arguments):
        body = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}
        request = urllib.request.Request(f"http://{self.address}/mcp", json.dumps(body).encode(), {
            "content-type": "application/json", "accept": "application/json, text/event-stream",
            "mcp-protocol-version": "2025-03-26"})
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        text = opener.open(request, timeout=200).read().decode()
        data = [line[5:] for line in text.splitlines() if line.startswith("data:") and '"id"' in line]
        answer = json.loads(data[-1] if data else text)
        return answer["result"].get("structuredContent") or answer["result"]

    def create(self, key, prompt):
        made = self.tool("session_create", instance_ref=CHATGPT, prompt=prompt, request_key=key, on_complete="none")
        if "session_ref" not in made.get("create", {}):
            raise RuntimeError(f"{key}: {json.dumps(made, ensure_ascii=False)[:900]}")
        return made["create"]["session_ref"]

    def runs(self, name):
        return self.tool("workflow_runs", name=name, limit=40, instance_ref=OPENCODE).get("runs", [])

    def close(self):
        self.process.terminate()
        try:
            self.process.wait(30)
        except subprocess.TimeoutExpired:
            self.process.kill()


def say(*parts):
    print(time.strftime("%H:%M:%S"), *parts, flush=True)


def baseline_done(herder):
    runs = [run for run in herder.runs("autopilot-discovery") if run["state"] == "completed"]
    return any("paused" not in json.dumps(run["result"]) for run in runs)


def faults(args, world, sent, held, worker):
    """Starts each fault once its number of sends is reached; ends the ones that last a while."""
    if args.drop_events is not None and sent >= args.drop_events:
        world.flag("drop-events")
    if args.drop_start is not None and sent >= args.drop_start:
        world.flag("drop-start")
    if args.stale is not None and sent >= args.stale:
        world.flag("stale")
    if args.cut is not None and sent >= args.cut:
        world.flag("cut")
    if args.lost_reply is not None and sent >= args.lost_reply:
        world.flag("lost-reply")
    if args.busy and sent >= int(args.busy.split(":")[0]):
        held.setdefault("since", time.monotonic())
        over = time.monotonic() - held["since"] > float(args.busy.split(":")[1])
        world.flag("busy", " ".join(str(tab) for tab in range(100, 130)), on=not over)


    if args.close_work is not None and sent >= args.close_work and not held.get("closed"):
        held["closed"] = world.ask({"close_chat": worker})
    if args.net_error is not None and sent >= args.net_error and "net" not in held:
        held["net"] = world.ask({"close_chat": world.rows("send")[0]["chat"]})
        world.flag("net-error")


def run(stack, bins, args):
    root = args.output
    world = World(root)
    stack.callback(world.close)
    opencode = ThreadingHTTPServer(("127.0.0.1", 0), FakeOpenCode)
    opencode.daemon_threads = True
    threading.Thread(target=opencode.serve_forever, daemon=True).start()
    home, state = private_dir(root / "home"), private_dir(root / "state")
    settings = state / "harness-runtime-settings.json"
    env = {**base_env(home), "AGENT_HERDER_AUTOPILOT_STATE_DIR": str(state),
           "AGENT_HERDER_RUNTIME_SETTINGS_PATH": str(settings),
           "AGENT_HERDER_TYPESCRIPT_MODULE": os.environ["AGENT_HERDER_TYPESCRIPT_MODULE"]}
    profiles = owner_profiles(bins, home, world, bridge_config(root, world), env,
                              f"http://127.0.0.1:{opencode.server_port}")
    write_private(state / "unfinished-sessions.json", {"version": 1, "sessions": []})
    write_private(settings, {})
    herder = Herder(bins["herder-http"], profiles, env, home, root / "server.log")
    try:
        roles = {role: herder.create(f"role-{role}", f"Роль {role}. Ответь: ГОТОВ") for role in ROLES}
    finally:
        herder.close()
    write_private(settings, {"autopilot": {"enabled": True, "accounts": [{
        "profile": "maha", "account": world.ready["scope"], "worker": CHATGPT, "summarizer": roles["summarizer"],
        "leader": roles["leader"], "callback": roles["parent"]}]}})
    herder = Herder(bins["herder-http"], profiles, env, home, root / "server.log")
    stack.callback(herder.close)
    # A chat that exists before the first sweep is an old one and is left alone.
    wait_for(lambda: baseline_done(herder), 300)
    herder.create("chain", TASK)
    chats = [send["chat"] for send in world.rows("send")]
    parent, worker = chats[2], chats[3]
    if args.full:
        world.ask({"only": [chats[1], parent, worker]})
        say("tabs", world.ask({"fill": 20}))
    until, settled, seen, held = time.monotonic() + args.limit, None, 0, {}
    while time.monotonic() < until and (settled is None or time.monotonic() < settled):
        sends = world.rows("send")
        for send in sends[seen:]:
            say(send["chat"][:8], send["text"][:80].replace("\n", " "), "=>", send["reply"][:60].replace("\n", " "))
        seen = len(sends)
        faults(args, world, seen, held, worker)
        if settled is None and not verdict(sends, worker, parent):
            settled = time.monotonic() + args.after
        time.sleep(1)
    for name in ("autopilot-discovery", "autopilot-chat-run", "autopilot-ask"):
        (root / f"{name}.json").write_text(json.dumps(herder.runs(name), ensure_ascii=False, indent=1))
    return verdict(world.rows("send"), worker, parent)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--drop-events", type=int)
    parser.add_argument("--drop-start", type=int)
    parser.add_argument("--stale", type=int)
    parser.add_argument("--cut", type=int)
    parser.add_argument("--lost-reply", type=int)
    parser.add_argument("--busy", metavar="N:SECONDS")
    parser.add_argument("--close-work", type=int)
    parser.add_argument("--net-error", type=int)
    parser.add_argument("--full", action="store_true")
    parser.add_argument("--limit", type=float, default=1800, help="seconds for the whole chain")
    parser.add_argument("--after", type=float, default=150, help="seconds to watch for a second report")
    args = parser.parse_args()
    bins = {name: (args.bin_dir / name).resolve(strict=True) for name in BINARIES}
    args.output = args.output.resolve()
    args.output.mkdir(mode=0o700, parents=True)
    with ExitStack() as stack:
        wrong = run(stack, bins, args)
    say("PASS" if not wrong else "FAIL " + "; ".join(wrong))
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
