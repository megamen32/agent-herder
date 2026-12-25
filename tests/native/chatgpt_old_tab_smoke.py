#!/usr/bin/env python3
"""A question into a tab whose page script was saved for a lease that is over must be confirmed, its answer seen.

Live 23.12, the summarizer of the autopilot: the page script of the tab was saved for the lease of an
earlier read and went silent with it, although it had said `ready`. The receipt drawn on the page did not count
either, because the site folds a long prompt under a button and its label was compared as part of the text.
The question had arrived and was answered, and the delivery ended as unknown after 150 seconds.
"""
import json
import sys

from ahap_opencode_stand import rpc_tool
from bezbrowser_smoke import transcript
from browser_adapter_smoke import exact
from chatgpt_draft_smoke import main, open_chat, wait_for
from chatgpt_lost_end_smoke import texts, turn

LONG = "Ответь одним словом. " + "Подробности задачи, которые занимают много места. " * 12


# An attachment-only owner draft, using Chrome's actual FileList API and a provider-style
# preview. These data are synthetic and never sent to the fake site.
ATTACH = """(() => {
  const editor = document.querySelector("#prompt-textarea");
  const form = editor.closest("form");
  const input = document.createElement("input");
  input.type = "file"; input.id = "fixture-draft-file";
  const selection = new DataTransfer();
  selection.items.add(new File(["synthetic attachment"], "fixture-draft.txt", {type:"text/plain"}));
  input.files = selection.files; form.append(input);
  const chip = document.createElement("div");
  chip.id = "fixture-draft-preview"; chip.dataset.fileId = "fixture-draft";
  form.append(chip);
})()"""
ATTACHMENT = """(() => {
  const editor = document.querySelector("#prompt-textarea");
  const input = document.querySelector("#fixture-draft-file");
  const chip = document.querySelector("#fixture-draft-preview");
  return [editor.textContent, input?.files?.[0]?.name ?? null,
    input?.files?.[0]?.size ?? null, chip?.dataset.fileId ?? null];
})()"""
DRAFT_FILE = ["", "fixture-draft.txt", len("synthetic attachment"), "fixture-draft"]
CLEAR_ATTACHMENT = """(() => {
  document.querySelector("#fixture-draft-file").remove();
  document.querySelector("#fixture-draft-preview").remove();
})()"""


def read_without_losing_attachment(world, rpc, session, tab):
    world.page(tab, ATTACH)
    exact(world.page(tab, ATTACHMENT), DRAFT_FILE, "the owner selected a file with no text")
    sends = len(world.rows("send"))
    documents = len(world.rows("document"))
    calls = len(world.rows("tool"))
    exact(bool(wait_for(lambda: transcript(rpc, session), 30)), True, "the chat is read in the other tab")
    exact(any(row["name"] == "browser_cdp" and row.get("tab") == tab for row in world.rows("tool")[calls:]),
          True, "Herder actually evaluated the attachment-bearing tab")
    exact(world.page(tab, ATTACHMENT), DRAFT_FILE, "attachment-only draft survives the read and script check")
    exact(world.page(tab, "document.querySelector('#fixture-draft-file').files[0].text()"),
          "synthetic attachment", "the selected file bytes survive")
    exact(len(world.rows("document")), documents, "no document reload with an attachment-only draft")
    exact(len(world.rows("send")), sends, "no owner attachment is sent by the read")
    world.page(tab, CLEAR_ATTACHMENT)  # The fixture owner removes its own synthetic file.



def read_without_losing_structure(world, rpc, session, tab):
    # A line break and unsupported owner markup can both have empty textContent. The
    # document must not be reloaded unless it is the canonical empty placeholder.
    box = 'document.querySelector("#prompt-textarea")'
    for markup in ("<p><br></p><p><br></p>", '<p><span data-fixture-owner-markup=""></span></p>'):
        world.page(tab, f"{box}.innerHTML = {json.dumps(markup)}")
        exact(world.page(tab, f"[{box}.innerHTML, {box}.textContent]"), [markup, ""],
              "the structural owner draft has empty textContent")
        sends = len(world.rows("send"))
        documents = len(world.rows("document"))
        calls = len(world.rows("tool"))
        exact(bool(wait_for(lambda: transcript(rpc, session), 30)), True, "the structural draft's chat is read")
        exact(any(row["name"] == "browser_cdp" and row.get("tab") == tab for row in world.rows("tool")[calls:]),
              True, "Herder evaluated the structural draft's tab")
        exact(world.page(tab, f"{box}.innerHTML"), markup, "owner line breaks and unknown markup survive")
        exact(len(world.rows("document")), documents, "the structural draft must not reload")
        exact(len(world.rows("send")), sends, "the owner draft is never sent by reading")
    world.page(tab, f"{box}.innerHTML = '<p><br></p>'")  # The fixture owner clears its own synthetic markup.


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
    read_without_losing_attachment(world, rpc, session, old)
    read_without_losing_structure(world, rpc, session, old)
    # The page's data does not get the new turn: only the script and what the page draws tell of it.
    world.flag("stale")
    ask(world, rpc, session, old, LONG.strip())
    return {"tab": old, "attachment_only_draft_preserved": True, "structural_drafts_preserved": True}


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
