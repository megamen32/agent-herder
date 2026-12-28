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
    world.flag("rendered-prompt")  # read when a page loads: from the start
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
    arrives_as_written(rpc, world, created)
    refuse_too_long(rpc, world, created)
    second = follow_up_drawn_otherwise(rpc, world, home, created)
    first = first_prompt_only_drawn(rpc, world, home)
    return {"seconds": round(took, 1), "drawn_otherwise_seconds": second, "first_only_drawn_seconds": first}


def arrives_as_written(rpc, world, created):
    """Live 25.12 (pro100): the site's editor sent `\\_\\_init\\_\\_`, `\\*.rs`, `&#x20; \\- nested` and every address twice, so the
    model read commands and code that nobody wrote. What the site gets is what herder was given."""
    for key, text in (
        ("lines", "Ответь: ГОТОВ\nсм. https://a.example/b/pull/1 тут\n\n# не заголовок\n- item\n  - nested\n1. first\n\tls ~/a_b/*.rs | grep __init__\n```rust\nlet x = \"<t>\"; // C:\\\\new\n```\nend & done"),
        ("end", "Ответь: ГОТОВ, __init__\nи *.rs\n"),
        ("line", "Ответь: ГОТОВ, см. https://a.example/c_d и `x = a[0]` в __init__"),
    ):
        sent = mutate(rpc, "deliver_message", {"session_ref": created["create"]["session_ref"], "request_key": f"literal-{key}", "message": text, "mode": "start"})
        exact(sent.get("outcome"), "confirmed", f"the text with marks is sent ({key}): {sent}")
        exact(world.rows("send")[-1]["text"], text.strip(), f"the site gets the text as it was written ({key})")


def follow_up_drawn_otherwise(rpc, world, home, created):
    """A prompt into a known chat, on a tab whose network script says nothing and whose page data lag, drawn by the page not
    as we typed it. Live 25.12 (maha, 637f7f5b): the receipt read `text_differs` for 45 and 113 seconds, the profile's
    one runner was held all that time and every other chat waited. The one prompt drawn after the last known one is ours."""
    for name in ("drop-start", "stale"):
        world.flag(name)
    # Twice: at the second one the page's data lack the first, which the tab draws, and it must not pass for the new one.
    for turn in ("first", "second"):
        started = time.monotonic()
        answer, _ = owner_task(rpc, "deliver_message", {"session_ref": created["create"]["session_ref"], "request_key": f"drawn-{turn}",
                                                        "message": f"Прочитай <run id> {turn} и ответь: ГОТОВ", "mode": "start"})
        took = time.monotonic() - started
        sent = answer["result"]["structuredContent"]
        exact(sent.get("outcome"), "confirmed", f"the drawn prompt is the receipt ({turn}): {sent}")
        exact(took < 30, True, f"confirmed in seconds ({took:.0f} s)")
        wait_for(lambda: len(world.rows("send")) == len([row for row in world.rows("event") if row["name"] == "done"]), 30)
    diag = "\n".join(found.read_text() for found in home.rglob("native-diag.log"))
    exact("receipt accepted from the only new prompt the tab draws" in diag, True, f"the receipt came from the page, not from the text: {diag[-1500:]}")
    for name in ("drop-start", "stale"):
        world.flag(name, on=False)
    return round(took, 1)


def first_prompt_only_drawn(rpc, world, home):
    """The first prompt of a new chat, while its long answer runs. Live 26.12 (pro100, chat 6b2ffeff): the page's query cache had
    no conversation until the turn ended and the network script said nothing, but the tab stood in the new chat and drew the
    prompt with its id. The create read `cache_miss` for 100 s, was "unknown", and the autopilot dropped a chat that worked."""
    world.flag("drop-start")
    world.flag("long-turn", "20")
    started = time.monotonic()
    created = mutate(rpc, "session_create", {"instance_ref": CHATGPT, "request_key": "receipt-drawn", "on_complete": "none", "prompt": "Прочитай <run id> и ответь: ГОТОВ"})
    took = time.monotonic() - started
    exact((created.get("prompt") or {}).get("outcome"), "confirmed", f"the drawn prompt is the receipt of the create: {created}")
    exact(took < 15, True, f"the create is confirmed while the first turn runs ({took:.0f} s)")
    diag = "\n".join(found.read_text() for found in home.rglob("native-diag.log"))
    exact("receipt accepted from the only prompt the new chat draws" in diag, True, f"the receipt came from the page: {diag[-1500:]}")
    done = lambda: len(world.rows("send")) == len([row for row in world.rows("event") if row["name"] == "done"])
    wait_for(done, 40)
    # The next prompt of the same chat, in the same conditions.
    started = time.monotonic()
    sent = mutate(rpc, "deliver_message", {"session_ref": created["create"]["session_ref"], "request_key": "receipt-drawn-next",
                                           "message": "Прочитай <run id> ещё раз и ответь: ГОТОВ", "mode": "start"})
    again = time.monotonic() - started
    exact(sent.get("outcome"), "confirmed", f"the next prompt is confirmed: {sent}")
    exact(again < 15, True, f"the next prompt is confirmed while its turn runs ({again:.0f} s)")
    wait_for(done, 40)
    for name in ("drop-start", "long-turn"):
        world.flag(name, on=False)
    return round(took, 1)


def refuse_too_long(rpc, world, created):
    """A text longer than the browser takes is refused before any click, and the sender is told that reason and
    what to do: `browser_before_send` read as a passing trouble of the page, worth one more try with the same text."""
    fits = mutate(rpc, "deliver_message", {"session_ref": created["create"]["session_ref"], "request_key": "long",
                                           "message": "я" * 23_990 + " ГОТОВ", "mode": "start"})
    exact(fits.get("outcome"), "confirmed", f"a text of the longest length is sent: {fits}")
    sent = len(world.rows("send"))
    answer, _ = owner_task(rpc, "deliver_message", {"session_ref": created["create"]["session_ref"], "request_key": "too-long",
                                                    "message": "я" * 24_001, "mode": "start"})
    refusal = answer["result"]["structuredContent"]
    exact([refusal.get(key) for key in ("reason", "field", "effect")], ["message_too_long", "message", "none"], f"the refusal names its reason: {refusal}")
    exact(len(world.rows("send")), sent, "nothing was sent")


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
