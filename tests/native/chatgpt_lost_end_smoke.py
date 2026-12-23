#!/usr/bin/env python3
"""An answer whose end the browser never reported must not leave the chat running for ever.

The chat was created by herder (its session id is not the id in the address). The fake bridge loses the
`answer` and `done` of the second turn and says that it dropped events. Before, the status said `running`
and every read of the messages was refused until the tab's hold ended: the autopilot waited for nothing.
"""
import sys

from ahap_opencode_stand import rpc_tool
from bezbrowser_smoke import tool, transcript
from browser_adapter_smoke import exact
from chatgpt_draft_smoke import main, open_chat, wait_for

QUESTION = "Проверь ещё раз."


def turn(rpc, session):
    return tool(rpc, "session_status", session_ref=session).get("turn")


def texts(rpc, session):
    try:
        return [text for _, _, text in transcript(rpc, session)]
    except (AssertionError, KeyError, RuntimeError):
        return []


def ask_and_lose_the_end(world, rpc, session, number):
    question = f"{QUESTION} Раз {number}."
    # The task of the delivery ends when the message is readable, which here may take the page's reload.
    rpc_tool(rpc, "deliver_message", {"session_ref": session, "mode": "start", "message": question,
                                      "request_key": f"lost-end-{number}"})
    exact(bool(wait_for(lambda: len(world.rows("send")) > number, 20)), True, "the question is sent")
    answer = world.rows("send")[-1]["reply"]
    ended = lambda: turn(rpc, session) == "ended"
    readable = lambda: texts(rpc, session)[-2:] == [question, answer]
    # A caller may ask for the status first, or (while its delivery waits for a receipt) for the messages only.
    for name, check in (("status", ended), ("messages", readable))[::1 if number == 1 else -1]:
        exact(bool(wait_for(check, 40)), True, f"turn {number}: its lost end is seen by the {name}")
    exact(turn(rpc, session), "ended", "the next status says the same")
    return answer


def run(stack, bins, root):
    world, rpc, session, _ = open_chat(stack, bins, root)
    world.flag("drop-events")
    world.flag("drop-notice")
    answers = [ask_and_lose_the_end(world, rpc, session, 1)]
    # The page itself no longer shows new turns either: only loading it again does.
    world.flag("stale")
    answers.append(ask_and_lose_the_end(world, rpc, session, 2))
    return {"answers": answers}


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
