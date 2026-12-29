#!/usr/bin/env python3
"""A chat that works through commands it writes. A message `@run <host>:<folder>` gets an answer that ends with one
```run block; herder runs it once, sends its output as the next message, and the answer without a block ends the turn.
The same with the runner stopped while the block runs: the new runner reads the outcome and sends it, the block still ran
once. A block that hangs is stopped by the wrapper at its limit (made short here through
AGENT_HERDER_TEXT_RUN_BLOCK_LIMIT_S) and its output so far comes back with exit 124. The host is a local shell of the stand (AGENT_HERDER_TEXT_RUN_LOCAL_SHELL); GPT Admin is not called.
"""
import sys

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


def run(stack, bins, root):
    world = World(root)
    stack.callback(world.close)
    home = root / "home"
    home.mkdir(mode=0o700)
    env = {**base_env(home), "AGENT_HERDER_TEXT_RUN_LOCAL_SHELL": str(HERE / "chatgpt_stand" / "text_shell.py"),
           "AGENT_HERDER_TEXT_RUN_GAP_S": "1"}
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

    # A block that hangs: the wrapper stops its process group at the limit, the model gets exit 124 and what came so far.
    third.close()
    short = RpcProcess(bins["herder_native_stdio"], profile, {**env, "AGENT_HERDER_TEXT_RUN_BLOCK_LIMIT_S": "2"})
    stack.callback(short.close)
    short.preflight()
    hang = root / "hang"
    hang.mkdir()
    session = ask(short, "hang", hang, "Зависни.")
    check(wait_for(lambda: world.rows("send")[-1]["reply"].endswith("DONE: блок остановлен"), 45),
          f"the hanging block is stopped and its output sent: {world.rows('send')[-1]}")
    rows = texts(short, session)
    check("\nA block is stopped after 20 minutes: narrow a command, put a long wait in shorter pieces.\n" in rows[0]
          and f"\nThe AGENTS.md of the project is in {hang} itself: do not search above that folder.\n" in rows[0],
          f"the instruction tells the limit and where AGENTS.md is: {rows[0][:900]}")
    check(rows[2].startswith("[Output of your block]\nexit 124\n") and "partial-output" in rows[2]
          and "herder stopped the block after 2 seconds: narrow the command, or put a long wait in shorter pieces." in rows[2],
          f"exit 124, the output so far and the plain line: {rows[2]}")
    exact((lines(hang / "began.txt"), lines(hang / "runs.txt")), (["begun"], []), "the block ran once and did not go on")
    exact(wait_for(lambda: status(short, session) == "idle", 30), True, "the turn ends after the stopped block")
    exact(len(world.rows("send")), 16, "the ask and the output of the stopped block")
    return {"turns": 5}


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
