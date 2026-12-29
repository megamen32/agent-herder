"""Run through rehearse-migration.sh with a fresh private home."""
import collections
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import sys

run = Path(sys.argv[1])
home = run / "herder-owner-home"
assert run.parent == Path("/home/roomhacker/herder-artifacts/hx-rust-migration")
assert home.resolve() == home and home.stat().st_mode & 0o077 == 0
state = home / ".local/state/agent-herder"
state.mkdir(parents=True)
env = {"HOME": str(home), "PATH": "/usr/local/bin:/usr/bin:/bin", "NODE_PATH": os.environ["NODE_PATH"]}
bins = Path(os.environ["CARGO_TARGET_DIR"]) / "debug"


def save(path, value):
    path.write_text(json.dumps(value))


failures = []


def check(label, ok, detail):
    if not ok:
        failures.append(label)
    print(f"{'PASS' if ok else 'FAIL'}  {label} — {detail}", flush=True)


def read_ts(mode):
    return json.loads(subprocess.check_output(["node", run / "reader.cjs", mode], cwd=home, env=env))


def read_copy(name):
    src = Path("/home/roomhacker/.local/state/agent-herder") / name
    assert src.resolve() == src and src.is_file()
    raw = run / "projection.private"
    try:
        subprocess.run(["cp", "-a", "--", src, raw], check=True)
        assert not raw.is_symlink()
        return json.loads(raw.read_bytes())
    finally:
        raw.unlink(missing_ok=True)


def safe_id(value):
    if re.fullmatch(r"[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}", value):
        return value
    return "redacted-" + hashlib.sha256(value.encode()).hexdigest()


def inventory_copy():
    # Positive projection. No copied title, path, message, arbitrary key or environment survives.
    rows = read_copy("active-inventory.json")["sessions"]
    projected = []
    preserved = 0
    for row in rows:
        native = safe_id(row["id"])
        preserved += native == row["id"]
        harness = row["harness"] if row["harness"] in {"codex","opencode","chatgpt","zcode","hermes","claude","zai"} else "redacted"
        projected.append((harness, native))
    now = datetime.datetime.now(datetime.timezone.utc).isoformat()
    pairs = projected + [("chatgpt", "legacy-held"), ("chatgpt", "legacy-open")]
    save(state / "active-inventory.json", {"partial": True, "hosts": [{"hostId":"fixture","state":"ready","observedAt":now}],
        "sessions":[{"id":i,"harness":h,"runtimeHostId":"fixture","workspaces":[],"activity":{"state":"idle","observedAt":now}} for h,i in pairs]})
    print(f"Snapshot: {len(projected)} copied inventory rows, {preserved} UUIDs retained verbatim; two synthetic session controls.")
    # Preserve a narrow, explicitly lossy projection for privacy. Controlled
    # records below exercise exact input IDs and stop provenance through TS.
    stops = [r for r in read_copy("human-stops.json")["sessions"] if r["active"] is True and r["harness"]=="codex"]
    save(state / "human-stops.json", {"version":1, "sessions":[
        {"harness":"codex","id":safe_id(r["id"]),"active":True,"ignoredStopIds":[],
         "stop":{"id":safe_id(r["stop"]["id"]),"at":now,"reason":"redacted"}} for r in stops]})
    receipts = {k:{"at":1,"result":{"ok":True,"admitted":True}}
                for k,v in read_copy("codex-delivery-receipts.json").items()
                if re.fullmatch("[0-9a-f]{64}",k) and v.get("result",{}).get("ok") is True}
    save(state / "codex-delivery-receipts.json",receipts)
    print(f"Projection: {len(stops)} active Codex stop rows, {len(receipts)} prior success keys; payloads discarded.")
    return sorted(map(list,pairs))


expected = inventory_copy()
before = read_ts("seed")
assert before["held"] and before["earlier"] == "earlier-native-message" and before["pending"] == "pending"
assert sorted(before["sessions"]) == expected
check("TS baseline", True, "TS readers see inventory, active stop, pending input and previous admission")
seed = json.loads(subprocess.check_output([bins / "ahap-owner-bootstrap", home], env=env))
dbfile = Path(seed["database"])
profile = {k:seed[k] for k in ("database","gate","generation")}
adapter = home / "adapter.py"
shutil.copyfile(Path(__file__).with_name("adapter.py"), adapter)
adapter.chmod(0o700)
profile["owner"] = {"kind":"chatgpt","node":"fixture","instance":"fixture-chat","principal":"owner",
    "cwd":str(home),"code_home":str(home),"executable":str(Path("/usr/bin/python3").resolve()),"ahap_script":str(adapter)}
save(dbfile.parent / "profile.json", profile)
save(home / "native.json", ["legacy-open","legacy-held"])
save(home / "effects.json", [])
proc = subprocess.Popen([bins / "herder_native_stdio","--trusted-owner-profile",dbfile.parent / "profile.json"],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env, cwd=home)
meta = {"io.modelcontextprotocol/protocolVersion":"2026-07-28",
    "io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}},
    "io.modelcontextprotocol/clientInfo":{"name":"rehearsal","version":"1"}}
seq = 0


def rpc(method, **params):
    global seq
    seq += 1
    params["_meta"] = meta
    print(json.dumps({"jsonrpc":"2.0","method":method,"params":params,"id":seq}), file=proc.stdin, flush=True)
    response = json.loads(proc.stdout.readline())
    assert response["id"] == seq and "result" in response
    return response["result"]


def call(name, **args):
    return rpc("tools/call", name=name, arguments=args)


def register(native):
    result = call("session", action="register", instance_ref="fixture-chat", native_session_id=native, request_key="register-"+native)
    assert result["structuredContent"]["address"]["native_session_id"] == native
    return result["structuredContent"]["session_ref"]


def send(ref, key, message):
    return call("deliver", action="session", mode="queue", session_ref=ref, request_key=key, message=message)


def effects(message):
    return sum(row["text"] == message for row in json.loads((home / "effects.json").read_text()))


try:
    listed = call("sessions", action="list")["structuredContent"]["sessions"]
    check("Rust owner startup", True, "pinned schema-v4 authority, MCP stdio, local pipe adapter")
    found = sorted(["chatgpt",r["address"]["native_session_id"]] for r in listed)
    check("native ID continuity", found == expected, f"TS reader lists {len(expected)}, Rust owner lists {len(found)}")
    with sqlite3.connect(f"file:{dbfile}?mode=ro", uri=True) as db:
        pending = db.execute("SELECT count(*) FROM intents WHERE request_key=?", (before["input"],)).fetchone()[0]
        receipt = db.execute(
            "SELECT count(*) FROM intents WHERE request_key=? AND instr(native_receipt,?)>0",
            ("earlier-input", before["earlier"]),
        ).fetchone()[0]
    check("pending import", pending == 1, f"{pending} matching Rust intents before manual replay")
    check("earlier delivery receipt", receipt > 0, f"{receipt} matching intent receipts in fresh authority for TS-confirmed baseline")

    held = register("legacy-held")
    blocked = send(held, "probe-old-hold", "held probe")
    check("TS HumanStop enforcement after registration", blocked.get("isError") and effects("held probe")==0,
          f"native effect count {effects('held probe')} against TS-stopped session")
    opened = register("legacy-open")
    enrolled = call("sessions", action="list")["structuredContent"]["sessions"]
    check("explicit registration", sorted(r["address"]["native_session_id"] for r in enrolled)==["legacy-held","legacy-open"],
          "two controlled native IDs read back after enrollment")
    first = send(opened, before["input"], before["message"])
    second = send(opened, before["input"], before["message"])
    task = rpc("tasks/get", taskId=first["taskId"])
    count = effects(before["message"])
    check("manual pending input replay twice", task["status"]=="completed" and first["taskId"]==second.get("taskId") and count==1,
          f"native effect count {count}; explicit enrollment and TS inputId mapped to Rust request_key")
    create = call("create", action="create", instance_ref="fixture-chat", request_key="new", prompt="first")
    result = rpc("tasks/get", taskId=create["taskId"])
    ref = result["result"]["structuredContent"]["create"]["session_ref"]
    check("Rust create", json.loads((home/"native.json").read_text()).count("new-session")==1, "native fixture and task result")
    delivered = send(ref, "new-input", "after switch")
    check("Rust delivery", rpc("tasks/get", taskId=delivered["taskId"])["status"]=="completed" and effects("after switch")==1, "task and adapter effect")
    stop = call("stop", action="stop", session_ref=ref, request_key="stop-new")
    denied = send(ref, "post-stop", "post-stop probe")
    check("Rust new hold", stop["structuredContent"].get("hold")=="active" and denied.get("isError") and effects("post-stop probe")==0,
          "stop followed by delivery probe")
finally:
    proc.stdin.close()
    proc.wait(timeout=10)
assert proc.returncode == 0
after = read_ts("rollback")
observed = collections.Counter(map(tuple,after["sessions"]))
wanted = collections.Counter(map(tuple,expected)) + collections.Counter({("chatgpt","new-session"):1})
check("rollback JSON integrity", all(isinstance(json.loads(p.read_text()),dict) for p in state.rglob("*.json")), "parsed each TS state JSON")
check("rollback materialized session completeness", observed == wanted, f"{sum((wanted-observed).values())} missing")
check("rollback duplicate or phantom IDs", not (observed-wanted) and max(observed.values())==1, f"{sum((observed-wanted).values())} excess rows")
check("rollback old hold and receipt", after["held"] and after["earlier"]==before["earlier"], "fresh TS process reads baseline")
check("rollback Rust hold", after["newHeld"], "TS isHeld on new native ID")
check("rollback pending settlement", after.get("pending")!="pending" and count==1, f"TS queue state {after.get('pending')} after {count} effect")
print("NOT-POSSIBLE  live writer drain and real harness replay — production excluded; effects measured in local adapter.")
print("NOT-POSSIBLE  native discovery by the production TS adapters — only the TS materialized reader was restarted.")
print("NO-GO" if failures else "All executed checks passed", flush=True)
