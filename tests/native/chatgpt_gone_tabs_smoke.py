#!/usr/bin/env python3
"""Every tab of the profile is gone at once (the window was closed, the browser process lives): a read and a send open the
chat again without a restart of the runner, and the question is sent once.

Live 24.12 (pro100): the bridge answered every command to a gone tab with Chrome's own words (`CHROME_ERROR`, "No tab with
id: N."), the runner took it for an unknown refusal, kept the dead tab of its anchor for good and answered `Unavailable`
to everything until it was restarted. The fake bridge of the stand answers as the live one does.
"""
import sys

from ahap_opencode_stand import rpc_tool
from bezbrowser_smoke import transcript
from browser_adapter_smoke import exact
from chatgpt_draft_smoke import main, open_chat, wait_for

QUESTION = "Ответь одним словом: ПОСЛЕ"


def texts(rpc, session):
    try:
        return [text for _, _, text in transcript(rpc, session)]
    except (AssertionError, KeyError, RuntimeError):
        return []


def run(stack, bins, root):
    world, rpc, session, _ = open_chat(stack, bins, root)
    before = len(world.rows("send"))
    world.ask({"only": []})  # no tab at all
    # A send: the chat is opened again in a tab of its own, the text goes once.
    rpc_tool(rpc, "deliver_message", {"session_ref": session, "mode": "start", "message": QUESTION, "request_key": "after-window"})
    def diag():
        return [line for found in (root / "home").rglob("native-diag.log") for line in found.read_text().splitlines()][-14:]
    try:
        exact(bool(wait_for(lambda: len(world.rows("send")) > before, 60)), True, "the question is sent after every tab was lost")
    except AssertionError as error:
        raise AssertionError(f"{error}; native-diag: {diag()}") from error
    exact([row["text"] for row in world.rows("send")][before:], [QUESTION], "it is sent once")
    # A read: the chat is readable again, with the new question in it.
    exact(bool(wait_for(lambda: QUESTION in texts(rpc, session), 60)), True, "the chat is readable after the loss")
    world.ask({"only": []})
    exact(bool(wait_for(lambda: QUESTION in texts(rpc, session), 60)), True, "and again after a second loss")
    return {"sends": len(world.rows("send")) - before}


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
