"""Verify a parent receives exactly one callback using real Codex and a loopback model."""
import argparse
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time

from ahap_opencode_stand import RpcProcess, parse_fresh_seed, probe_native_tools, rpc_tool, wait_task
from v1_codex_stand import fixture_config


def until(read, timeout=45):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = read()
        if result:
            return result
        time.sleep(0.25)
    raise AssertionError(f"Timed out awaiting {read.__name__}")


def rollout_records(home, session_id):
    paths = list((home / "sessions").rglob(f"*-{session_id}.jsonl"))
    if not paths:
        return []
    assert len(paths) == 1
    with paths[0].open() as source:
        return [json.loads(line) for line in source if line.endswith("\n")]


def run(args, model_url, root):
    home = root / "codex"
    home.mkdir(mode=0o700)
    (home / "config.toml").write_text(fixture_config(model_url))
    env = {"PATH": "/usr/bin:/bin", "HOME": str(root), "CODEX_HOME": str(home)}
    seed = parse_fresh_seed(subprocess.check_output([args.bootstrap, root], env=env, text=True), root)
    profile = Path(seed["database"]).parent / "fixture.json"
    config = {key: seed[key] for key in ("generation", "gate", "database")}
    config["owner"] = dict(kind="codex", principal="callback-test", node="fixture",
                           instance="codex-fixture", executable=args.codex, code_home=str(home), cwd=str(root))
    profile.write_text(json.dumps(config))
    profile.chmod(0o600)

    def start():
        client = RpcProcess(args.herder, profile, env)
        probe_native_tools(client)
        return client

    def create(prompt, **options):
        accepted = rpc_tool(client, "create", dict(action="create", instance_ref="codex-fixture",
                            request_key=prompt, prompt=prompt, **options))
        result = wait_task(client, accepted["taskId"])["result"]["structuredContent"]
        assert result["prompt"]["outcome"] == "confirmed", result
        with sqlite3.connect(f'file:{seed["database"]}?mode=ro', uri=True) as db:
            sid, = db.execute("SELECT native_session_id FROM session_bindings WHERE session_ref=?",
                              (result["create"]["session_ref"],)).fetchone()
        until(lambda: any(row["payload"].get("type") == "task_complete" for row in rollout_records(home, sid)))
        return sid

    client = start()
    try:
        parent = create("Callback smoke parent")
        client.close()
        env["CODEX_THREAD_ID"] = parent
        client = start()
        child = create("Callback smoke child")
        def messages():
            return [part["text"] for row in rollout_records(home, parent)
                    if row["type"] == "response_item" and row["payload"].get("role") == "user"
                    for part in row["payload"]["content"] if part.get("text", "").startswith("[Herder] Child")]
        observed = until(messages)
        assert len(observed) == 1 and child in observed[0] and "completed" in observed[0], observed
        assert "HERDER_TEST_MODEL_OK" in observed[0], observed
        client.close()
        # The parent may have accepted the message just before the first
        # owner exited. Reopen the original authority and wait for the durable
        # confirmation, including expiry of an interrupted send's lease.
        client = start()
        def confirmed_after_restart():
            with sqlite3.connect(f'file:{seed["database"]}?mode=ro', uri=True) as db:
                row = db.execute("SELECT value_json FROM settings WHERE scope='completion-outbox-v1'").fetchone()
            if not row:
                return None
            record = json.loads(row[0])
            return record if record["finished"] else None
        confirmed = until(confirmed_after_restart, timeout=155)
        receipt = confirmed["receipt"]
        assert receipt.get("outcome") == "confirmed", receipt
        opted_out = create("Callback smoke opted-out child", on_complete="none")
        time.sleep(5)  # Allow the restarted observer to reconcile both completed turns.
        assert messages() == observed, messages()
        return dict(parent=parent, child=child, opted_out=opted_out, messages=observed,
                    outcome=receipt["outcome"], attempts=confirmed["attempts"],
                    parent_rollout=str(next((home / "sessions").rglob(f"*-{parent}.jsonl"))))
    finally:
        client.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("herder", "codex", "bootstrap", "artifacts"):
        parser.add_argument("--" + name, required=True)
    args = parser.parse_args()
    artifacts = Path(args.artifacts)
    artifacts.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(dir=artifacts)) / "herder-owner-home"
    root.mkdir(mode=0o700)
    model = subprocess.Popen([sys.executable, str(Path(__file__).with_name("test-model-server.py"))],
                             stdout=subprocess.PIPE, text=True)
    try:
        result = run(args, f"http://127.0.0.1:{int(model.stdout.readline())}/v1", root)
        proof = root.parent / "callback-proof.json"
        proof.write_text(json.dumps(result, indent=2))
        print(proof)
    finally:
        model.terminate()
        model.wait()
