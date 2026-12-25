#!/usr/bin/env python3
"""The receipt of a send is the page's own event, never a request of ours.

Live 24.12 (pro100): the receipt reads of a create fetched `/backend-api/…` from our script on every attempt, the provider
answered 429 twice and armed the cooldown of the profile, and a question that the page had sent and answered in five seconds
was reported as «outcome unknown» after 112 s. The fake chatgpt.com here refuses every request that is not the page's own, once
the first send has arrived (`limit-after-send`) and counts them: a create must be confirmed in seconds, with none.
"""
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "chatgpt_stand"))
from ahap_opencode_stand import RpcProcess  # noqa: E402
from bezbrowser_smoke import mutate, owner_task  # noqa: E402
from browser_adapter_smoke import exact  # noqa: E402
from chatgpt_draft_smoke import main  # noqa: E402
from stand import CHATGPT, World, base_env, bridge_config, owner_profiles, wait_for  # noqa: E402


def run(stack, bins, root):
    world = World(root)
    stack.callback(world.close)
    world.flag("limit-after-send", "1")
    home = root / "home"
    home.mkdir(mode=0o700)
    env = base_env(home)
    profile = owner_profiles(bins, home, world, bridge_config(root, world), env)["chatgpt"]
    rpc = RpcProcess(bins["herder_native_stdio"], profile, env)
    stack.callback(rpc.close)
    rpc.preflight()
    started = time.monotonic()
    created = mutate(rpc, "session_create", {"instance_ref": CHATGPT, "request_key": "receipt", "prompt": "Ответь: ГОТОВ"})
    took = time.monotonic() - started
    outcome = (created.get("prompt") or {}).get("outcome")
    exact(outcome, "confirmed", f"the create is confirmed by the page's own event: {created}")
    exact(took < 30, True, f"the create is confirmed in seconds, not after the receipt attempts ({took:.0f} s)")
    wait_for(lambda: [row for row in world.rows("event") if row["name"] == "done"], 60)
    own = [row for row in world.rows("own-request") if row.get("after_send")]
    exact(own, [], "no request of ours after the click")
    diag = [line for found in home.rglob("native-diag.log") for line in found.read_text().splitlines()]
    exact([line for line in diag if "cooldown armed" in line], [], "no cooldown of the profile from our own reads")
    refuse_too_long(rpc, world, created)
    return {"seconds": round(took, 1)}


def refuse_too_long(rpc, world, created):
    """A text longer than the browser takes is refused before any click, and the sender is told that reason and
    what to do: `browser_before_send` read as a passing trouble of the page, worth one more try with the same text."""
    sent = len(world.rows("event"))
    answer, _ = owner_task(rpc, "deliver_message", {"session_ref": created["create"]["session_ref"], "request_key": "too-long",
                                                    "message": "я" * 16_001, "mode": "start"})
    refusal = answer["result"]["structuredContent"]
    exact([refusal.get(key) for key in ("reason", "field", "effect")], ["message_too_long", "message", "none"], f"the refusal names its reason: {refusal}")
    exact(len(world.rows("event")), sent, "nothing was sent")


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
