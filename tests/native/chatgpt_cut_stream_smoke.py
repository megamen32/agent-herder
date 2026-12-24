#!/usr/bin/env python3
"""An answer whose stream the site cut must be read, although the page keeps its old copy of the chat.

Live 24.12, the summarizer of the autopilot: the stream brought the whole answer with its end and was then cut,
the page's socket named no end of the turn, and the page's data never got the turn. herder had the answer in its
events and waited for it until the run timed out. A stream cut in the middle leaves only the page: loaded again,
it shows the rest. Several turns that only the stream brought are all in the chat: the page's old copy with the last
turn alone hid the one between, and the autopilot, which had stopped there, gave the run up as failed. A request that
failed after the site had taken the question has no stream at all: the script must still name the turn.
"""
import sys

from ahap_opencode_stand import rpc_tool
from bezbrowser_smoke import mutate, tool
from browser_adapter_smoke import exact
from chatgpt_draft_smoke import main, open_chat, wait_for
from chatgpt_lost_end_smoke import texts, turn


def final(rpc, session):
    page = tool(rpc, "session_messages", session_ref=session)["page"]
    return page["messages"][-1]["id"] in page.get("ended_message_ids", [])


def ask(world, rpc, session, question, seconds, send=rpc_tool):
    before = len(world.rows("send"))
    send(rpc, "deliver_message", {"session_ref": session, "mode": "start", "message": question,
                                  "request_key": f"cut-stream-{before}"})
    exact(bool(wait_for(lambda: len(world.rows("send")) > before, 20)), True, "the question is sent")
    answered = [question, world.rows("send")[-1]["reply"]]
    loads = len(world.rows("document"))
    # As a waiting caller does: the status and the messages, until the answer is there and says itself that it ended.
    read = lambda: turn(rpc, session).startswith("ended") and texts(rpc, session)[-2:] == answered and final(rpc, session)
    exact(wait_for(read, seconds), True, f"the answer to «{question}» is read")
    return len(world.rows("document")) - loads


def run(stack, bins, root):
    world, rpc, session, _ = open_chat(stack, bins, root)
    world.flag("stale")
    world.flag("cut")
    exact(ask(world, rpc, session, "Вопрос с обрывом в конце", 40), 0, "pages loaded for an answer the stream brought whole")
    exact(ask(world, rpc, session, "Ещё вопрос с обрывом в конце", 40), 0, "pages loaded for the next one")
    said = [row["reply"] for row in world.rows("send")]
    exact([text for text in texts(rpc, session) if text in said], said, "every turn is in the chat")
    # The bridge lost the start of a turn (live 24.12): the turn before it must not disappear, nor its own question.
    world.flag("cut", on=False)
    world.flag("drop-start")
    asked = ["Вопрос до потери", "Вопрос с потерянным началом"]
    for question in asked:
        ask(world, rpc, session, question, 40)
    pairs = [text for row in world.rows("send")[-2:] for text in (row["text"], row["reply"])]
    exact(texts(rpc, session)[-4:], pairs, "both turns with their questions")
    world.flag("drop-start", on=False)
    world.flag("cut")
    world.flag("cut-half")
    exact(ask(world, rpc, session, "Вопрос с обрывом посередине", 60), 1, "pages loaded for an answer the stream lost")
    # The request itself failed after the site had taken the question (live 24.12, "Failed to fetch"): no line of a stream.
    world.flag("cut-half", on=False)
    world.flag("cut", on=False)
    world.flag("lost-reply")
    # `mutate`: the delivery is confirmed too, or the autopilot repeats it for ever.
    exact(ask(world, rpc, session, "Вопрос с оборванным запросом", 60, send=mutate), 1, "pages loaded for an answer without a stream")
    return {"chat": world.rows("send")[0]["chat"]}


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
