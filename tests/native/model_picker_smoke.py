#!/usr/bin/env python3
"""Smoke herder's ChatGPT model selection against the fake ChatGPT picker.

The fixture page renders the picker that model-picker.js reads (fixture_model_picker.mjs,
enabled by --model-picker). One draft sends with an unlisted model (fail open:
use the page's current choice), then with an explicit reasoning level, then with
no override (keep the explicit choice). A fresh draft with no choice uses Instant.
The fixture records every submitted model and herder reads it back on the reply.
Usage mirrors browser_adapter_smoke.py; --output must not exist.
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
from contextlib import ExitStack

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from ahap_opencode_stand import persist_evidence
from browser_adapter_smoke import INSTANCE, NODE, JsonLines, exact, private_env

WANTED_SLUG = "gpt-6-2-sol-instant"
UNLISTED = "9.9 Nova"
RAISED = "6.2 Sol Thinking"
RAISED_SLUG = "gpt-6-2-sol-thinking"
PAGE_DEFAULT_SLUG = "gpt-6-3-astra-thinking"  # initialPickerState() in fixture_model_picker.mjs
PROMPT = "Model picker acceptance, identical input"


def send(rpc, session, key, text, model=None):
    options = {"queue": True, "activeTurnOnly": False, "message": text, "inputId": key}
    if model is not None:
        options["model"] = model
    return rpc.call("sendMessage", {"id": session, "options": options})


def assistant_models(rpc, session):
    rows = rpc.call("getSessionMessages", {"id": session, "limit": 20})
    return [row.get("model") for row in rows if row.get("role") == "assistant"]


def run(bins, output):
    output.mkdir(mode=0o700, parents=True)
    record = {"phase": "fixture", "status": "FAIL"}
    with tempfile.TemporaryDirectory(prefix="herder-model-picker-", dir=Path.home()) as temp, ExitStack() as stack:
        home = Path(temp)
        env = private_env(home)
        for key in ("PLAYWRIGHT_MODULE", "PLAYWRIGHT_BROWSERS_PATH", "HERDER_FIXTURE_CHROMIUM"):
            if key in os.environ:
                env[key] = os.environ[key]
        case = output / "chatgpt-model-picker"
        case.mkdir(mode=0o700)
        fixture = JsonLines([shutil.which("node"), HERE / "browser_adapter_fixture.mjs", "chatgpt", "9222",
                             str(case), "--model-picker"], env, home)
        stack.callback(fixture.close)
        try:
            setup = fixture.call("setup")
            record.update(chrome=setup["version"], phase="ahap session with picker sends")
            rpc = JsonLines([bins["herder-browser"], "--harness", "chatgpt", "--node", NODE,
                             "--instance", INSTANCE], {**private_env(home), **setup["env"]}, home)
            stack.callback(rpc.close)
            hello = rpc.call("initialize", {"harness": "chatgpt", "ahapVersion": "0.1"})
            exact(hello["harness"], "chatgpt", "initialize harness")
            rpc.call("init")
            session = rpc.call("createSession", {"options": {"name": "Model picker draft", "cwd": str(home)}})["id"]
            record["session"] = session
            send(rpc, session, "picker-unlisted", PROMPT, UNLISTED)
            record["phase"] = "ahap send with a level above the default"
            send(rpc, session, "picker-raised", PROMPT + " again", RAISED)
            record["phase"] = "ahap follow-up with the saved model"
            send(rpc, session, "picker-follow-up", PROMPT + " once more")
            record["phase"] = "ahap send in a fresh session with the default model"
            fresh = rpc.call("createSession", {"options": {"name": "Default model draft", "cwd": str(home)}})["id"]
            send(rpc, fresh, "picker-default", PROMPT)
            snapshot = fixture.call("snapshot")
            expected = [PAGE_DEFAULT_SLUG, RAISED_SLUG, RAISED_SLUG]
            exact([s.get("model") for s in snapshot["sends"]], [*expected, WANTED_SLUG],
                  "model recorded by the fixture for each submit")
            record["phase"] = "herder reads the assistant model back"
            exact(assistant_models(rpc, session), expected, "herder message model per assistant reply")
            exact(assistant_models(rpc, fresh), [WANTED_SLUG], "herder message model in the fresh session")
            exact(snapshot["unexpected"], [], "unexpected browser requests")
            record.update(status="PASS", phase="complete", sends=[s.get("model") for s in snapshot["sends"]])
        except Exception as error:
            record.update(status="FAIL", error=str(error))
            if fixture.process.poll() is None:
                record["fixture"] = fixture.call("snapshot")
        finally:
            persist_evidence(output / "receipt.json", record)
    return record


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True, help="fresh receipt directory")
    args = parser.parse_args()
    bins = {"herder-browser": (args.bin_dir / "herder-browser").resolve(strict=True)}
    record = run(bins, args.output.resolve())
    print(json.dumps({k: record[k] for k in ("status", "phase", "error", "sends") if k in record}), flush=True)
    return 0 if record["status"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
