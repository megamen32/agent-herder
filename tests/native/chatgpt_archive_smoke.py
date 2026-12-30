#!/usr/bin/env python3
"""A chat that herder opened and archived leaves the owner's ChatGPT list too, and can still be continued.

Live 29.12: every short question to the free model left its chat in the sidebar for good. herder hid the row in its
own registry only. The real runner works here with the fake chatgpt.com of chatgpt_stand.
"""
from bezbrowser_smoke import tool
from chatgpt_draft_smoke import CHATGPT, exact, main, mutate, open_chat, wait_for


def run(stack, bins, root):
    world, rpc, session, _ = open_chat(stack, bins, root)
    chat = world.rows("send")[0]["chat"]
    said = lambda: [(row["chat"], row["archived"]) for row in world.rows("archive")]

    def listed():
        tool(rpc, "session_messages", session_ref=session)  # the runner asks the site between two reads
        return said()

    exact(said(), [], "nothing is archived before somebody asks")
    tool(rpc, "session_archive", session_ref=session, request_key="done-1")
    exact(wait_for(lambda: listed() == [(chat, True)], 60), True, "the site archived the chat")
    mutate(rpc, "deliver_message", {"session_ref": session, "mode": "start", "message": "Ещё вопрос.", "request_key": "again"})
    exact(said(), [(chat, True), (chat, False)], "a chat that is continued is back first")
    exact([row["chat"] for row in world.rows("send")], [chat, chat], "the message went into the same chat")
    return {"cases": ["archived on the site", "continued"]}


if __name__ == "__main__":
    raise SystemExit(main(run, __doc__))
