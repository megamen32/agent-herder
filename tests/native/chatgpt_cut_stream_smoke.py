#!/usr/bin/env python3
"""An answer whose stream the site cut must be read, although the page keeps its old copy of the chat.

Live 24.12, the summarizer of the autopilot: the stream brought the whole answer with its end and was then cut,
the page's socket named no end of the turn, and the page's data never got the turn. herder had the answer in its
events and waited for it until the run timed out. A stream cut in the middle leaves only the page: loaded again,
it shows the rest. Several turns that only the stream brought are all in the chat: the page's old copy with the last
turn alone hid the one between, and the autopilot, which had stopped there, gave the run up as failed. A request that
failed after the site had taken the question has no stream at all: the script must still name the turn.
"""
import json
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


def ask_socket(world, rpc, session, question, seconds, previous=False):
    """A real local WebSocket end after the SSE was cut (possibly a late one for the previous answer)."""
    sends = world.rows("send")
    before = len(sends)
    old = sends[-1]["answer"] if previous else None
    events_before = len(world.rows("event"))
    rpc_tool(rpc, "deliver_message", {"session_ref": session, "mode": "start", "message": question,
                                      "request_key": f"cut-stream-socket-{before}"})
    exact(bool(wait_for(lambda: len(world.rows("send")) > before, 20)), True, "socket case question sent")
    sent = world.rows("send")[-1]
    chat, answer = sent["chat"], sent["answer"]
    socket_answer = old if previous else answer

    def cut():
        return next((row for row in world.rows("event")[events_before:]
                     if row["name"] == "stream_end" and row.get("chat") == chat
                     and row.get("reason") == "aborted" and not row["lost"]), None)

    event = wait_for(cut, 10)
    exact(bool(event), True, f"{question}: actual cut observed")
    # This runs in precisely the browser tab whose MAIN script observed the cut.
    # The fixture socket is on the same local TLS endpoint, not a provider.
    url = json.dumps(f"wss://chatgpt.com/fixture/turn-socket?chat={chat}")
    opened = world.page(event["tab"], f"""new Promise(resolve => {{
        const previous = globalThis.__fixtureTurnSocket;
        if (previous?.readyState === 1) {{ resolve(true); return; }}
        const socket = globalThis.__fixtureTurnSocket = new WebSocket({url});
        socket.onopen = () => resolve(true);
        socket.onerror = () => resolve(false);
        setTimeout(() => resolve(false), 4000);
    }})""")
    exact(opened, True, f"{question}: fake TLS socket connected")
    loads = len(world.rows("document"))
    exact(world.ask({"socket_end": {"chat": chat, "answer": socket_answer, "previous": previous}}), True,
          "fixture sent the requested socket end")

    def socket_done():
        return any(row["name"] == "done" and row.get("chat") == chat and row.get("reason") == "turn_complete"
                   and row.get("answer") == socket_answer and not row["lost"]
                   for row in world.rows("event")[events_before:])

    exact(wait_for(socket_done, 10), True, f"{question}: page script heard exact WebSocket end")

    def read():
        if not turn(rpc, session).startswith("ended"):
            return False
        page = tool(rpc, "session_messages", session_ref=session)["page"]
        rows = page["messages"]
        return (len(rows) >= 2 and rows[-2]["text"] == question and rows[-1]["id"] == answer
                and rows[-1]["text"] == sent["reply"] and answer in page.get("ended_message_ids", []))

    exact(wait_for(read, seconds), True, f"{question}: exact final reply after socket end")
    exact(len(world.rows("send")), before + 1, "socket case sent only once")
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
    # New isolated socket scenario; the earlier wholly failed request is unchanged.
    world.flag("lost-reply", on=False)
    world.flag("cut")
    world.flag("socket-end")
    exact(ask_socket(world, rpc, session, "Полный ответ и конец по сокету", 40), 0,
          "no reload for a whole cut stream with socket end")
    world.flag("cut-half")
    exact(ask_socket(world, rpc, session, "Часть ответа и конец по сокету", 60), 1,
          "one reload for a partial cut stream with socket end")
    # A late socket end naming the previous answer is not authority to reload this new turn.
    # The current page already knows the whole answer even though the SSE carried only half.
    world.flag("stale", on=False)
    exact(ask_socket(world, rpc, session, "Новый ответ и запоздалое завершение старого", 60, previous=True), 0,
          "no reload for a stale socket end when the current page has the answer")
    return {"chat": world.rows("send")[0]["chat"]}


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
