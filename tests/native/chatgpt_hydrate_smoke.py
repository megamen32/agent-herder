#!/usr/bin/env python3
"""A page that is still loading must not make a send fail.

The fake chatgpt.com draws its message box again at the first thing typed into it until its model picker appears,
3 s after the runner first asked the page (then it draws the box once more). Before, the fill was refused
(chatgpt_fill_refused). Now the runner waits for the box to stand still and the picker to be there: one send, one chat.
"""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "chatgpt_stand"))
from ahap_opencode_stand import RpcProcess, persist_evidence  # noqa: E402
from bezbrowser_smoke import mutate  # noqa: E402
from browser_adapter_smoke import exact  # noqa: E402
from stand import CHATGPT, World, base_env, bridge_config, owner_profiles, wait_for  # noqa: E402


def run(stack, bins, root):
    world = World(root)
    stack.callback(world.close)
    world.flag("hydrate", "3000")
    home = root / "home"
    home.mkdir(mode=0o700)
    env = base_env(home)
    profile = owner_profiles(bins, home, world, bridge_config(root, world), env)["chatgpt"]
    rpc = RpcProcess(bins["herder_native_stdio"], profile, env)
    stack.callback(rpc.close)
    rpc.preflight()
    def diag():
        return [line for found in home.rglob("native-diag.log") for line in found.read_text().splitlines()][-12:]
    try:
        created = mutate(rpc, "session_create", {"instance_ref": CHATGPT, "request_key": "slow-page",
                                                 "prompt": "Ответь: ГОТОВ"})
    except Exception as error:
        raise AssertionError(f"{error}; native-diag: {diag()}; sends: {world.rows('send')}") from error
    exact((created.get("prompt") or {}).get("code"), None, f"the send of a page that loads was not refused: {created}")
    done = wait_for(lambda: [row for row in world.rows("event") if row["name"] == "done"], 60)
    exact(len(done), 1, "one turn is done")
    refusals = [line for line in diag() if "fill refused" in line]
    exact(refusals, [], "the fill was not refused (the page was waited for)")
    exact([row["text"] for row in world.rows("send")], ["Ответь: ГОТОВ"], "one send, with the text")
    return {"case": "page that is still loading", "diag": diag()}


def main(run=run, about=__doc__):
    parser = argparse.ArgumentParser(description=about)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True, help="fresh receipt directory")
    args = parser.parse_args()
    names = ("herder-browser", "herder_native_stdio", "ahap-owner-bootstrap")
    bins = {name: (args.bin_dir / name).resolve(strict=True) for name in names}
    args.output.mkdir(mode=0o700, parents=True)
    record = {}
    try:
        with tempfile.TemporaryDirectory(prefix="herder-draft-", dir=Path.home()) as temp, ExitStack() as stack:
            record.update(run(stack, bins, Path(temp)), status="PASS")
    except Exception as error:
        record.update(status="FAIL", error=str(error))
    persist_evidence(args.output / "receipt.json", record)
    print(json.dumps(record, ensure_ascii=False, sort_keys=True), flush=True)
    return 0 if record["status"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
