#!/usr/bin/env python3
"""The site changed its message markup (24.12): no `data-message-author-role`, a user turn is a bubble, an assistant turn a
response. A chat on such a page is still sent to, answered and read: the scripts of the page look for both markups.

The fake chatgpt.com draws the new markup when the `new-markup` flag is set. Before the selectors were put in one place
(`dom_selectors.rs`), `answer-ready.js` saw no assistant turn on such a page.
"""
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "chatgpt_stand"))
from bezbrowser_smoke import mutate, transcript  # noqa: E402
from browser_adapter_smoke import exact  # noqa: E402
from ahap_opencode_stand import RpcProcess  # noqa: E402
from chatgpt_draft_smoke import main  # noqa: E402
from stand import CHATGPT, World, base_env, bridge_config, owner_profiles, wait_for  # noqa: E402


def run(stack, bins, root):
    world = World(root)
    stack.callback(world.close)
    world.flag("new-markup", "1")
    home = root / "home"
    home.mkdir(mode=0o700)
    env = base_env(home)
    profile = owner_profiles(bins, home, world, bridge_config(root, world), env)["chatgpt"]
    rpc = RpcProcess(bins["herder_native_stdio"], profile, env)
    stack.callback(rpc.close)
    rpc.preflight()
    session = mutate(rpc, "session_create", {"instance_ref": CHATGPT, "request_key": "new-markup",
                                             "prompt": "Ответь: ГОТОВ"})["create"]["session_ref"]
    done = wait_for(lambda: [row for row in world.rows("event") if row["name"] == "done"], 60)
    exact(len(done), 1, "one turn is done")
    exact([row["text"] for row in world.rows("send")], ["Ответь: ГОТОВ"], "one send, with the text")
    rows = wait_for(lambda: readable(rpc, session), 60)
    exact(any("ГОТОВ" in text for text in rows), True, f"the chat is read on the new markup: {rows}")
    return {"rows": len(rows)}


def readable(rpc, session):
    """The texts of the chat, or nothing yet: a read refused while the first turn ran is refused again for some seconds."""
    try:
        return [text for _, _, text in transcript(rpc, session)] or None
    except AssertionError as error:
        if "source_unavailable" not in str(error):
            raise
        return None


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
