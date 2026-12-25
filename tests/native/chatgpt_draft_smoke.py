#!/usr/bin/env python3
"""Text already in the message box of an open ChatGPT chat must not stop a send.

A send that was refused leaves herder's own text in the box, and a person may have a draft there. Before,
every later send into that chat was refused with chatgpt_draft_present. The real runner sends into the fake
chatgpt.com of chatgpt_stand: its own leftover goes away, the person's draft is back after the send.
"""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "chatgpt_stand"))
from ahap_opencode_stand import RpcProcess, persist_evidence  # noqa: E402
from bezbrowser_smoke import mutate, owner_task  # noqa: E402
from browser_adapter_smoke import exact  # noqa: E402
from stand import CHATGPT, World, base_env, bridge_config, owner_profiles, wait_for  # noqa: E402

LEFTOVER = "Выполни шаг 2.\nСразу."
DRAFT = "черновик человека\nвторая строка"
CASES = (("own leftover", LEFTOVER, LEFTOVER, ""), ("draft of a person", DRAFT, "Выполни шаг 3.", DRAFT))
BOX = 'document.querySelector("#prompt-textarea")'
READ = f'[...{BOX}.childNodes].map(node => node.textContent).join("\\n")'


# The box goes away for a while the moment it is emptied, as when the page reloads its composer.
BLINK = f"""(() => {{ const run = document.execCommand.bind(document); document.execCommand = (name, ...rest) => {{
  const done = run(name, ...rest); if (name === "delete") {{ document.execCommand = run;
    {BOX}.setAttribute("aria-disabled", "true"); setTimeout(() => {BOX}.removeAttribute("aria-disabled"), 3500); }}
  return done; }}; }})()"""


def typed(text):
    """Types `text` into the box the way a person does: line by line, through the browser."""
    return f"""(() => {{ {BOX}.focus(); {json.dumps(text.split(chr(10)))}.forEach((line, index) => {{
      if (index) document.execCommand("insertParagraph"); document.execCommand("insertText", false, line); }}); }})()"""


def open_chat(stack, bins, root):
    """The runner in the fake world with one chat that has answered: (world, rpc, session, tab)."""
    world = World(root)
    stack.callback(world.close)
    home = root / "home"
    home.mkdir(mode=0o700)
    env = base_env(home)
    profile = owner_profiles(bins, home, world, bridge_config(root, world), env)["chatgpt"]
    rpc = RpcProcess(bins["herder_native_stdio"], profile, env)
    stack.callback(rpc.close)
    rpc.preflight()
    session = mutate(rpc, "session_create", {"instance_ref": CHATGPT, "request_key": "first",
                                             "prompt": "Ответь: ГОТОВ"})["create"]["session_ref"]
    done = wait_for(lambda: [row for row in world.rows("event") if row["name"] == "done"])
    return world, rpc, session, done[0]["tab"]


def run(stack, bins, root):
    world, rpc, session, tab = open_chat(stack, bins, root)
    for number, (name, left, message, after) in enumerate(CASES):
        world.page(tab, typed(left))
        exact(world.page(tab, READ), left, f"{name}: text in the box before the send")
        mutate(rpc, "deliver_message", {"session_ref": session, "mode": "start", "message": message,
                                        "request_key": f"case-{number}"})
        exact([row["text"] for row in world.rows("send")][number + 1:], [message], f"{name}: sent text")
        exact(wait_for(lambda: world.page(tab, READ) == after, 10), True, f"{name}: box after the send")
    # The box was emptied, but the page could not confirm it: nothing is sent, and the draft is not lost.
    world.page(tab, BLINK)
    before = len(world.rows("send"))
    task, _ = owner_task(rpc, "deliver_message", {"session_ref": session, "mode": "start", "message": "Выполни шаг 4.",
                                                  "request_key": "blink"})
    exact(wait_for(lambda: world.page(tab, READ) == DRAFT, 15), True, "the draft is back after an unconfirmed clear")
    exact(len(world.rows("send")), before, f"nothing was sent: {task['status']}")
    new_chat_over_a_file(world, rpc)
    return {"cases": [name for name, *_ in CASES] + ["unconfirmed clear", "file in the draft of a new chat"]}


def new_chat_over_a_file(world, rpc):
    """Live 25.12 (pro100): a long text pasted into the box of a new chat stayed there as a file, the site gave it to every new
    chat, and each create was refused with chatgpt_foreign_draft_confirmation_unavailable: there was nobody to ask."""
    world.flag("home-file")
    created = mutate(rpc, "session_create", {"instance_ref": CHATGPT, "request_key": "over-a-file", "prompt": "Ответь: ГОТОВ по *.rs"})
    exact((created.get("prompt") or {}).get("outcome"), "confirmed", f"a new chat is started over the file: {created}")
    sent = world.rows("send")[-1]
    exact((sent["text"], sent.get("files")), ("Ответь: ГОТОВ по *.rs", None), "the site gets our text and not the file")


def main(run=run, about=__doc__):
    parser = argparse.ArgumentParser(description=about)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True, help="fresh receipt directory")
    args = parser.parse_args()
    names = ("herder-browser", "herder_native_stdio", "ahap-owner-bootstrap")
    bins = {name: (args.bin_dir / name).resolve(strict=True) for name in names}
    args.output.mkdir(mode=0o700, parents=True)
    record = {}
    try:
        with tempfile.TemporaryDirectory(prefix="herder-draft-", dir=Path.home()) as temp, ExitStack() as stack:
            record.update(run(stack, bins, Path(temp)), status="PASS")
    except Exception as error:
        record.update(status="FAIL", error=str(error))
    persist_evidence(args.output / "receipt.json", record)
    print(json.dumps(record, ensure_ascii=False, sort_keys=True), flush=True)
    return 0 if record["status"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
