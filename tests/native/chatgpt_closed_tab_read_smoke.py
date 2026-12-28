#!/usr/bin/env python3
"""A person closed the tab of a chat that herder had bound; the runner was not restarted. Reading the chat opens a tab
for it and gives the answer, and the next read does too (24.12: a binding to a gone tab was dropped, so the chat fell to the
anchor, which cannot read it, and every such chat stayed unread until the next restart).

A chat that was bound under another identity of this browser (25.12: 39 old chats of one account) has no tab of its own
either. It is read the same way, and does not hold the serial runner with tries on the anchor, which shows another page.
"""
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "chatgpt_stand"))
from bezbrowser_smoke import transcript  # noqa: E402
from browser_adapter_smoke import exact  # noqa: E402
from bezbrowser_smoke import mutate  # noqa: E402
from chatgpt_draft_smoke import main, open_chat, wait_for  # noqa: E402
from stand import CHATGPT  # noqa: E402


def answers(rpc, session):
    try:
        return [text for _, _, text in transcript(rpc, session)]
    except (AssertionError, KeyError, RuntimeError):
        return []


def bind_elsewhere(root):
    """Every saved chat keeps its conversation, but its tab was recorded for another identity of the browser."""
    changed = 0
    for path in (root / "home").rglob("browser-chat-drafts/chatgpt/*/*.json"):
        record = json.loads(path.read_text())
        if "targetBinding" in record:
            path.write_text(json.dumps({**record, "targetBinding": "a" * 64}))
            changed += 1
    return changed


def diag_lines(root):
    return [line for found in (root / "home").rglob("native-diag.log") for line in found.read_text().splitlines()]


def run(stack, bins, root):
    world, rpc, first, _ = open_chat(stack, bins, root)
    # A second chat: the anchor of the runner can show only one of them, the other is read through its binding.
    second = mutate(rpc, "session_create", {"instance_ref": CHATGPT, "request_key": "second", "prompt": "Ответь: ГОТОВ"})["create"]["session_ref"]
    wait_for(lambda: len([row for row in world.rows("event") if row["name"] == "done"]) >= 2 or None, 60)
    for session in (first, second):
        exact(any("ГОТОВ" in text for text in wait_for(lambda: answers(rpc, session) or None, 60)), True, "the chat is read before")
    world.flag("no-ring", "1")  # the ring of the bridge has forgotten the old events: no stream rows to fall back on
    reads = []
    for round_ in ("first", "second", "third"):
        world.ask({"only": []})  # the person closes every tab; no restart of the runner
        for session in (first, second):
            rows = wait_for(lambda: answers(rpc, session) or None, 60)
            diag = [line for line in diag_lines(root) if "local_read_pause" not in line][-16:]
            exact(bool(rows) and any("ГОТОВ" in text for text in rows), True, f"a chat is read after its tab was closed ({round_}); native-diag: {diag}")
            reads.append(len(rows))
    exact(bind_elsewhere(root), 2, "both chats are bound under another identity")
    world.ask({"only": []})
    seen = len(diag_lines(root))
    for session in (first, second):
        rows = wait_for(lambda: answers(rpc, session) or None, 90)
        diag = [line for line in diag_lines(root)[seen:] if "local_read_pause" not in line][-16:]
        exact(any("ГОТОВ" in text for text in rows or []), True, f"a chat bound under another identity is read; native-diag: {diag}")
    exact([line for line in diag_lines(root)[seen:] if "chat_not_on_the_anchor" in line], [], "no read ends on the anchor")
    return {"reads": reads}


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
