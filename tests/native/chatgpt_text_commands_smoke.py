#!/usr/bin/env python3
"""A chat that works through commands it writes. A message `@run <host>:<folder>` gets an answer that ends with one
```run block; herder runs it once, sends its output as the next message, and the answer without a block ends the turn.
The same with the runner stopped while the block runs: the new runner reads the outcome and sends it, the block still ran
once. A new `@run` message after the end is judged only by a page that shows it, however long the page stays old. A block
that hangs is stopped by the wrapper at its limit (short here: AGENT_HERDER_TEXT_RUN_BLOCK_LIMIT_S) and its output so far
comes back with exit 124.
The host is a local shell of the stand (AGENT_HERDER_TEXT_RUN_LOCAL_SHELL); GPT Admin is not called.
"""
import json
import sys
import time
from contextlib import ExitStack

from ahap_opencode_stand import RpcProcess
from bezbrowser_smoke import mutate
from browser_adapter_smoke import check, exact
from chatgpt_draft_smoke import HERE, main
from deepseek_smoke import status, texts
from stand import CHATGPT, World, base_env, bridge_config, owner_profiles, wait_for


def lines(path):
    return path.read_text().splitlines() if path.exists() else []


def ask(rpc, key, folder, task):
    prompt = f"@run stand:{folder}\n{task}"
    return mutate(rpc, "session_create", {"instance_ref": CHATGPT, "request_key": key, "prompt": prompt})["create"]["session_ref"]


def check_turn(rows, folder, task, name):
    exact(len(rows), 4, f"{name}: the ask, the block, its output, the end: {rows}")
    check(rows[0].startswith(f"@run stand:{folder}\nYou work on stand") and rows[0].endswith(f"The task:\n{task}"),
          f"{name}: the instruction is in front of the task: {rows[0][:200]}")
    check(rows[1].rstrip().endswith("echo ran >> runs.txt\n```"), f"{name}: the answer ends with the block: {rows[1]}")
    check(rows[2].startswith("[Output of your block]\nexit 0\n") and "text-commands-ok" in rows[2] and str(folder) in rows[2],
          f"{name}: the output came back as the next message: {rows[2]}")
    check(rows[3].endswith("DONE: блок выполнен"), f"{name}: the answer without a block: {rows[3]}")


def finished(world, folder, before):
    sends = world.rows("send")[before:]
    return (lines(folder / "runs.txt") == ["ran"] and len(sends) == 2
            and sends[0]["chat"] == sends[1]["chat"] and sends[1]["text"].startswith("[Output of your block]")
            and sends[1]["reply"].endswith("DONE: блок выполнен")
            and sends[1]["answer"] in lines(world.dir / "block-answers"))


def checks_scene(bins, root):
    """Only the check reader works while the chat is busy, even across a restart. Herder's own process has no GitHub
    login (live 30.12: its HOME is the home of its instance, so its `gh` refuses): the checks are read on the host of
    the chat, with the `gh` of the user there, as its blocks are. A host that cannot read either is told so after five
    reads: the chat is not held for three hours and not told the checks did not finish."""
    root.mkdir(mode=0o700)
    with ExitStack() as stack:
        world = World(root)
        stack.callback(world.close)
        home = root / "home"
        home.mkdir(mode=0o700)
        # The home of the user the host runs as: logged in to GitHub, as herder's home is not.
        host = root / "host-home"
        (host / ".config" / "gh").mkdir(parents=True, mode=0o700)
        (host / ".config" / "gh" / "hosts.yml").write_text("")
        fake = root / "bin" / "gh"
        fake.parent.mkdir()
        # As the real gh: without a login of the user it runs as, it refuses.
        fake.write_text(
            '#!/bin/sh\n'
            'test -f "$HOME/.config/gh/hosts.yml" || { echo refused >> "$(dirname "$0")/../gh-refused"; '
            'echo "To get started with GitHub CLI, please run:  gh auth login" >&2; exit 4; }\n'
            'test "$1 $2 $3" = "pr view https://github.com/fixture/repo/pull/1931" || exit 2\n'
            'echo read >> "$(dirname "$0")/../gh-reads"\n'
            'cat "$(dirname "$0")/../gh-result.json"\n'
        )
        fake.chmod(0o700)
        state = root / "gh-result.json"
        url = "https://github.com/fixture/repo/actions/runs/50/job/100"
        def report(status, conclusion):
            pending = state.with_suffix(".tmp")
            pending.write_text(json.dumps({"state": "OPEN", "headRefOid": "abcd", "statusCheckRollup": [
                {"name": "build", "status": "COMPLETED", "conclusion": "SUCCESS"},
                {"name": "smoke", "status": status, "conclusion": conclusion, "detailsUrl": url},
            ]}))
            pending.replace(state)

        report("IN_PROGRESS", "")
        # The host of the chat: the home of its user, logged in to GitHub, and the `gh` of that user in the PATH.
        shell = root / "host-shell"
        shell.write_text(f'#!/bin/sh\nexec env HOME={host} PATH={fake.parent}:"$PATH" '
                         f'{HERE}/chatgpt_stand/text_shell.py "$@"\n')
        shell.chmod(0o700)
        env = base_env(home)
        env.update(AGENT_HERDER_TEXT_RUN_GAP_S="1", AGENT_HERDER_TEXT_RUN_LOCAL_SHELL=str(shell))
        profile = owner_profiles(bins, home, world, bridge_config(root, world), env)["chatgpt"]
        rpc = RpcProcess(bins["herder_native_stdio"], profile, env)
        stack.callback(rpc.close)
        rpc.preflight()
        pull = "https://github.com/fixture/repo/pull/1931"
        session = ask(rpc, "checks", root, "Дождись проверок PR.")
        check(wait_for(lambda: lines(root / "gh-reads"), 30),
              f"the checks are read on the host, where its user is logged in: {world.rows('send')}")
        book = next((home / ".local/state/agent-herder/text-runs").glob("chatgpt-*.json"))
        saved = list(json.loads(book.read_text())["checks"].values())
        exact([wait["url"] for wait in saved], [pull], "a pending wait was saved before querying GitHub")
        exact(saved[0]["target"], {"host": "stand", "folder": str(root)}, "the wait is read on the host of the ask")
        exact(status(rpc, session), "running", "pending checks keep the chat busy")
        exact(len(world.rows("send")), 1, "pending checks send no message")
        check("WAIT: checks megamen32/agent-herder#1931" in texts(rpc, session)[0],
              "the instruction explains the plain wait line")
        rpc.close()

        report("COMPLETED", "FAILURE")
        again = RpcProcess(bins["herder_native_stdio"], profile, env)
        stack.callback(again.close)
        again.preflight()
        check(wait_for(lambda: len(world.rows("send")) > 1, 100),
              "the restarted runner returns the check result without reading the chat on request")
        exact(wait_for(lambda: status(again, session) == "idle", 30), True, "DONE ends the chat")
        exact(len(world.rows("send")), 2, "one output after the restart")
        output = world.rows("send")[1]["text"]
        check(output.startswith("[Output of your block]\nGitHub checks for ")
              and f"smoke: FAILURE {url}" in output and "build:" not in output,
              f"only red checks are returned, with conclusion and link: {output}")

        # The host is not logged in either: what herder could not tell from its own state for three hours.
        (host / ".config" / "gh" / "hosts.yml").unlink()
        before, began = len(world.rows("send")), time.monotonic()
        session = ask(again, "blind", root, "Дождись проверок PR.")
        check(wait_for(lambda: len(world.rows("send")) > before + 1, 200),
              f"failed reads end the wait with a message, not three hours: {lines(root / 'gh-refused')} refused")
        took = round(time.monotonic() - began)
        output = world.rows("send")[-1]["text"]
        exact(output, f"[Output of your block]\nGitHub checks for {pull}:\nherder cannot read the checks: "
                      "gh pr view failed (exit 4): To get started with GitHub CLI, please run:  gh auth login; "
                      "read them yourself", "the chat gets the first line of the error and reads by itself")
        exact(len(lines(root / "gh-refused")), 5, "one message after five failed reads, then no more")
        exact(wait_for(lambda: status(again, session) == "idle", 30), True, "DONE ends the second chat too")
        exact(len(world.rows("send")), before + 2, "the ask and one message, nothing more")
        diag = [line for found in home.rglob("native-diag.log") for line in found.read_text().splitlines()]
        exact(sum("cannot read the checks" in line for line in diag), 1, f"the error is logged once: {diag[-3:]}")
        exact(world.rows("unexpected"), [], "the stand receives no unexpected requests")
        return {"unreadable_checks": f"told after {took} s"}


def run(stack, bins, root):
    told = checks_scene(bins, root / "checks")
    world = World(root)
    stack.callback(world.close)
    home = root / "home"
    home.mkdir(mode=0o700)
    env = {**base_env(home), "AGENT_HERDER_TEXT_RUN_LOCAL_SHELL": str(HERE / "chatgpt_stand" / "text_shell.py"),
           "AGENT_HERDER_TEXT_RUN_GAP_S": "1", "AGENT_HERDER_TEXT_RUN_STALL_S": "1",
           # One short limit for the whole stand, above the 8 s of the slow blocks.
           "AGENT_HERDER_TEXT_RUN_BLOCK_LIMIT_S": "12"}
    profile = owner_profiles(bins, home, world, bridge_config(root, world), env)["chatgpt"]
    rpc = RpcProcess(bins["herder_native_stdio"], profile, env)
    stack.callback(rpc.close)
    rpc.preflight()

    work = root / "work"
    work.mkdir()
    task = "Скажи медленно, где ты."
    session = ask(rpc, "plain", work, task)
    exact(wait_for(lambda: lines(work / "began.txt"), 60), ["begun"], "the first block began")
    exact(status(rpc, session), "running", "a turn that ended with a block works")
    exact(wait_for(lambda: len(texts(rpc, session)) >= 4, 60), True, f"the turn goes on by itself: {texts(rpc, session)}")
    exact(wait_for(lambda: status(rpc, session) == "idle", 30), True, "the answer without a block ends the turn")
    check_turn(texts(rpc, session), work, task, "plain")
    exact(lines(work / "runs.txt"), ["ran"], "the block ran once, in its folder")
    exact(len(world.rows("send")), 2, "the ask and the output: nothing more is sent")

    lost = root / "lost"
    lost.mkdir()
    task = "Сделай медленно."
    session = ask(rpc, "lost", lost, task)
    exact(wait_for(lambda: lines(lost / "began.txt"), 60), ["begun"], "the block began before tab loss")
    world.ask({"only": []})
    exact(wait_for(lambda: finished(world, lost, 2), 90), True, "the runner sends after tab loss without a read")
    check_turn(texts(rpc, session), lost, task, "after tab loss")
    exact((lines(lost / "began.txt"), lines(lost / "runs.txt")), (["begun"], ["ran"]), "ran once after tab loss")
    exact(len(world.rows("send")), 4, "one output after tab loss")

    # The runner stops while the block runs; the new one reads what the host kept and sends it.
    slow = root / "slow"
    slow.mkdir()
    task = "Сделай медленно."
    session = ask(rpc, "slow", slow, task)
    exact(wait_for(lambda: lines(slow / "began.txt"), 60), ["begun"], "the slow block began")
    rpc.close()
    again = RpcProcess(bins["herder_native_stdio"], profile, env)
    stack.callback(again.close)
    again.preflight()
    exact(wait_for(lambda: finished(world, slow, 4), 90), True, "the new runner sends the output without a read")
    check_turn(texts(again, session), slow, task, "after a restart")
    exact((lines(slow / "began.txt"), lines(slow / "runs.txt")), (["begun"], ["ran"]), "the block still ran once")
    exact(wait_for(lambda: status(again, session) == "idle", 30), True, "the turn ends after the restart")
    exact(len(world.rows("send")), 6, "two more sends: the slow ask and its output")
    exact(world.rows("unexpected"), [], "herder makes no request of its own")

    # A reloaded page shows only its last ten messages. Seven blocks push the ask out, and the runner stops in between.
    seven = root / "seven"
    seven.mkdir()
    world.flag("short-window")
    world.flag("seven-rounds")
    session = ask(again, "seven", seven, "Сделай семь раундов.")
    check(wait_for(lambda: len(lines(seven / "runs.txt")) >= 6, 120), f"six blocks ran: {lines(seven / 'runs.txt')}")
    again.close()
    third = RpcProcess(bins["herder_native_stdio"], profile, env)
    stack.callback(third.close)
    third.preflight()
    check(wait_for(lambda: world.rows("send")[-1]["reply"].startswith("DONE: семь"), 120),
          f"the turn goes on to its end without the ask on the page: {world.rows('send')[-1]}")
    exact(wait_for(lambda: status(third, session) == "idle", 30), True, "the end of the short page ends the turn")
    exact(lines(seven / "runs.txt"), ["ran"] * 7, "every block ran once")
    exact(len(world.rows("send")), 14, "the ask and seven outputs")
    world.flag("short-window", on=False)
    world.flag("seven-rounds", on=False)
    old_page(world, third, root / "again")
    hanging_block(world, third, root / "hang")
    paste_of_a_lost_lease(world, third, root / "pasted")
    unanswered_nudge(world, third, root / "nudge")
    page_left_empty(world, third, root / "empty")
    return {"turns": 11, "wait_for_checks": "passed", **told}


def page_left_empty(world, rpc, folder):
    """While the block ran the tab was loaded again, the site answered 429 and the page stayed without a message (live 30.12,
    05:44): every look of the runner failed, nobody loaded the page again, and the chat stood for hours."""
    folder.mkdir()
    before = len(world.rows("send"))
    session = ask(rpc, "empty", folder, "Скажи медленно, где ты.")
    check(wait_for(lambda: lines(folder / "began.txt"), 60), "the block began")
    chat = world.rows("send")[-1]["chat"]
    retry_after = 16  # Longer than the slow block and the shortened first pause.
    history = lambda: [row for row in world.rows("page-history") if row["chat"] == chat]
    world.flag("page-history-429", str(retry_after))
    exact(world.ask({"reload_chat": chat}), 1, "the chat's tab was loaded again")
    check(wait_for(history, 10), "the document's own conversation request went")
    exact([row["status"] for row in history()], [429], "the page's history request was refused")
    exact(wait_for(lambda: status(rpc, session) == "idle", 60), True, "the turn ends with only status calls")
    loads = history()
    exact([row["status"] for row in loads], [429, 200], "one reload recovered the history")
    check(loads[1]["t"] - loads[0]["t"] >= retry_after * 1000, f"reload honored Retry-After: {loads}")
    sends = world.rows("send")[before:]
    exact(len(sends), 2, "the ask and its output")
    check(sends[1]["text"].startswith("[Output of your block]") and sends[1]["reply"].startswith("Вывод пришёл."),
          "the block's output went and the chat gave its final answer")
    exact(lines(folder / "runs.txt"), ["ran"], "the block ran once")


def paste_of_a_lost_lease(world, rpc, folder):
    """The bridge ran the paste of the output and then said that the lease was lost (live 30.12, 05:36): herder repeated the
    command, the text stood in the box twice, was taken for a person's draft, and the chat stood still for an hour."""
    folder.mkdir()
    before = len(world.rows("send"))
    session = ask(rpc, "pasted", folder, "Скажи медленно, где ты.")
    check(wait_for(lambda: lines(folder / "began.txt"), 60), "the block began")
    world.flag("paste-lease-lost")
    check(wait_for(lambda: len(world.rows("send")) >= before + 2, 60),
          f"the output went although its paste was reported as refused: {world.rows('send')[before:]}")
    exact(len(world.rows("paste-lease-lost")), 1, "the lease was lost at the paste")
    text = world.rows("send")[-1]["text"]
    exact(text.count("[Output of your block]"), 1, f"the output went once, not twice in one message: {text[:300]}")
    exact(wait_for(lambda: status(rpc, session) == "idle", 60), True, "the turn ends")


def old_page(world, rpc, folder):
    """After DONE the chat gets a new `@run` message, and for a few reads its page still gives the messages from before it
    (live 29.12: the runner looked once, saw DONE last and forgot the chat; the block of the new answer never ran). Only the
    status is asked meanwhile, as the autopilot does: no read of the messages may take the chat up again."""
    folder.mkdir()
    session = ask(rpc, "again", folder, "Сделай.")
    exact(wait_for(lambda: status(rpc, session) == "idle", 60), True, "the first turn ends")
    exact(lines(folder / "runs.txt"), ["ran"], "the first block ran")
    before = len(world.rows("send"))
    world.flag("drop-events")  # the end of the new turn is not told by the page script: only the page's data tell it
    world.flag("old-reads", "2")
    mutate(rpc, "deliver_message", {"session_ref": session, "mode": "queue", "request_key": "again-second",
                                    "message": f"@run stand:{folder}\nСделай ещё раз."})
    check(wait_for(lambda: len(lines(folder / "runs.txt")) >= 2, 60),
          f"the block of the new answer ran although the page was old at first: {world.rows('send')[before:]}")
    world.flag("drop-events", on=False)
    check(wait_for(lambda: len(world.rows("send")) == before + 2
                   and world.rows("send")[-1]["reply"].endswith("DONE: блок выполнен"), 60),
          f"its output went: {world.rows('send')[before:]}")
    exact(wait_for(lambda: status(rpc, session) == "idle", 90), True, "the second turn ends")
    exact(lines(folder / "runs.txt"), ["ran", "ran"], "each block ran once")
    exact(len(world.rows("send")), before + 2, "the new ask and its output")


def hanging_block(world, rpc, hang):
    """The wrapper stops the process group of the block at the limit; the model gets exit 124 and what came so far."""
    before = len(world.rows("send"))
    hang.mkdir()
    session = ask(rpc, "hang", hang, "Зависни.")
    check(wait_for(lambda: any(row["reply"].endswith("DONE: блок остановлен") for row in world.rows("send")[before:]), 60),
          f"the hanging block is stopped and its output sent: {world.rows('send')[before:]}")
    check(wait_for(lambda: len(texts(rpc, session)) >= 4, 30), "the chat shows the output and the last answer")
    rows = texts(rpc, session)
    check("\nA block is stopped after 20 minutes: narrow a command, put a long wait in shorter pieces.\n" in rows[0]
          and f"\nThe AGENTS.md of the project is in {hang} or at the root of its git repository: do not search outside that repository.\n" in rows[0],
          f"the instruction tells the limit and where AGENTS.md is: {rows[0][:900]}")
    check(rows[2].startswith("[Output of your block]\nexit 124\n") and "partial-output" in rows[2]
          and "herder stopped the block after 12 seconds: narrow the command, or put a long wait in shorter pieces." in rows[2],
          f"exit 124, the output so far and the plain line: {rows[2]}")
    exact((lines(hang / "began.txt"), lines(hang / "runs.txt")), (["begun"], []), "the block ran once and did not go on")
    exact(wait_for(lambda: status(rpc, session) == "idle", 30), True, "the turn ends after the stopped block")
    exact(len(world.rows("send")), before + 2, "the ask and the output of the stopped block")


def unanswered_nudge(world, rpc, folder):
    """A dropped answer leaves the output last; three real reloads send one nudge, two nudges release the chat."""
    folder.mkdir()
    before = len(world.rows("send"))
    world.flag("drop-output-answer")
    session = ask(rpc, "nudge", folder, "Сделай, но ответ потеряй.")
    check(wait_for(lambda: lines(folder / "runs.txt") == ["ran"], 60), "the block completed before its answer was dropped")
    check(wait_for(lambda: sum(row["text"].startswith("[No answer to the message above.") for row in world.rows("send")) == 2, 60),
          f"two nudges were sent: {world.rows('send')[before:]}")
    exact(wait_for(lambda: status(rpc, session) == "idle", 60), True, "two unanswered nudges release the chat")
    nudges = [row for row in world.rows("send")[before:] if row["text"].startswith("[No answer to the message above.")]
    exact(len(nudges), 2, "at most two nudges are sent")
    exact(len(texts(rpc, session)), 5, "a read shows the ask, the block, its output and the two nudges")
    exact(status(rpc, session), "idle", "a read does not take the released chat up again")
    world.flag("drop-output-answer", on=False)


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
