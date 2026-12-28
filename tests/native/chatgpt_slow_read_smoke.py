#!/usr/bin/env python3
"""A read that already took long is not begun again by the runner.

Live 25.12 (server-100, both profiles): one `getSessionMessages` held the profile's only runner for 111 to 120 seconds. Its
first try used up its whole budget and failed, and the runner began the same read again, up to four times, each with a new
claim and page load, while the asker had left long ago and every other chat waited. The retry is for a tab that is
missing for a moment. Here every call to the browser takes seconds and fails: one read must end after one try.
"""
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "chatgpt_stand"))
from ahap_opencode_stand import RpcProcess  # noqa: E402
from bezbrowser_smoke import mutate, transcript  # noqa: E402
from browser_adapter_smoke import exact  # noqa: E402
from chatgpt_draft_smoke import main  # noqa: E402
from stand import CHATGPT, World, base_env, bridge_config, owner_profiles, wait_for  # noqa: E402

CALL_SECONDS = 3
LINE = re.compile(r"rpc method=getSessionMessages error=\S+.* ms=(\d+)")


def run(stack, bins, root):
    world = World(root)
    stack.callback(world.close)
    home = root / "home"
    home.mkdir(mode=0o700)
    env = base_env(home)
    profile = owner_profiles(bins, home, world, bridge_config(root, world), env)["chatgpt"]
    rpc = RpcProcess(bins["herder_native_stdio"], profile, env)
    stack.callback(rpc.close)
    rpc.preflight()
    created = mutate(rpc, "session_create", {"instance_ref": CHATGPT, "request_key": "slow", "prompt": "Ответь: ГОТОВ"})
    wait_for(lambda: [row for row in world.rows("event") if row["name"] == "done"], 60)
    def held():
        text = "\n".join(found.read_text() for found in home.rglob("native-diag.log"))
        return [int(ms) for ms in LINE.findall(text)]

    before = len(held())
    world.flag("slow-offline", str(CALL_SECONDS))
    try:
        transcript(rpc, created["create"]["session_ref"])
    except Exception:  # noqa: BLE001 - the asker may leave before the runner answers; the runner is what is measured
        pass

    times = wait_for(lambda: held()[before:], 90)
    exact(bool(times), True, "the read ended and said how long it held the runner")
    exact(max(times) < 25_000, True, f"one try, not four: {times}")
    return {"held_ms": times}


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
