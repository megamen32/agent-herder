#!/usr/bin/env python3
"""An answer whose end the browser never reported must not leave the chat running for ever.

The chat was created by herder (its session id is not the id in the address). The fake bridge loses the
`answer` and `done` of the second turn and says that it dropped events. Before, the status said `running`
and every read of the messages was refused until the tab's hold ended: the autopilot waited for nothing.
"""
import sys

from bezbrowser_smoke import mutate, tool, transcript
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


def run(stack, bins, root):
    world, rpc, session, _ = open_chat(stack, bins, root)
    world.flag("drop-events")
    world.flag("drop-notice")
    mutate(rpc, "deliver_message", {"session_ref": session, "mode": "start", "message": QUESTION,
                                    "request_key": "lost-end"})
    exact(bool(wait_for(lambda: turn(rpc, session) == "ended", 40)), True, "the turn ends without its event")
    exact(turn(rpc, session), "ended", "the next status says the same")
    answer = world.rows("send")[-1]["reply"]
    exact(bool(wait_for(lambda: texts(rpc, session)[-2:] == [QUESTION, answer], 20)), True, "the answer is readable")
    return {"answer": answer}


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
