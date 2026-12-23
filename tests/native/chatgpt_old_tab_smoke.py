#!/usr/bin/env python3
"""A question into a tab whose page script was saved for a lease that is over must be confirmed, its answer seen.

Live 23.12, the summarizer of the autopilot: the page script of the tab was saved for the lease of an
earlier read and went silent with it, although it had said `ready`. The receipt drawn on the page did not count
either, because the site folds a long prompt under a button and its label was compared as part of the text.
The question had arrived and was answered, and the delivery ended as unknown after 150 seconds.
"""
import sys

from ahap_opencode_stand import rpc_tool
from bezbrowser_smoke import transcript
from browser_adapter_smoke import exact
from chatgpt_draft_smoke import main, open_chat, wait_for
from chatgpt_lost_end_smoke import texts, turn

LONG = "Ответь одним словом. " + "Подробности задачи, которые занимают много места. " * 12


def ask(world, rpc, session, tab, question):
    before = len(world.rows("send"))
    rpc_tool(rpc, "deliver_message", {"session_ref": session, "mode": "start", "message": question,
                                      "request_key": f"old-tab-{before}"})
    exact(bool(wait_for(lambda: len(world.rows("send")) > before, 20)), True, "the question is sent")
    answered = [question, world.rows("send")[-1]["reply"]]
    exact(wait_for(lambda: texts(rpc, session)[-2:] == answered, 20), True, f"the answer in tab {tab} is read")
    exact(turn(rpc, session), "ended", f"the end of the turn in tab {tab} is seen")
    exact([(row["tab"], row["lost"]) for row in world.rows("event") if row["name"] == "done"][-1], (tab, False),
          "the page script is heard")


def run(stack, bins, root):
    world, rpc, session, tab = open_chat(stack, bins, root)
    # Every sweep of the autopilot reads chats from a process of its own, which saves the script for its lease and
    # lets the tab go: the runner that opened the tab must not trust what it saved itself.
    world.ask({"lease_over": tab})
    ask(world, rpc, session, tab, "Вопрос после чужого чтения")
    chat = world.rows("send")[0]["chat"]
    old = world.ask({"open": f"https://chatgpt.com/c/{chat}"})
    world.ask({"close": tab})
    exact(bool(wait_for(lambda: transcript(rpc, session), 30)), True, "the chat is read in the other tab")
    # The page's data does not get the new turn: only the script and what the page draws tell of it.
    world.flag("stale")
    ask(world, rpc, session, old, LONG.strip())
    return {"tab": old}


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
