#!/usr/bin/env python3
"""A chat without tools on chat.deepseek.com through the real runner: a question, its whole answer, a second turn.

Live 25.12 the adapter could not send at all: it looked for the English words of the message box, and pressed the last
button of the page, which is the BezHands bridge's. Nothing told that an answer still ran, so half of it was read as whole.
"""
import json
import sys

from ahap_opencode_stand import RpcProcess, rpc_tool
from bezbrowser_smoke import mutate, tool, transcript
from browser_adapter_smoke import check, exact, owner_task
from chatgpt_draft_smoke import main
from stand import World, base_env, bridge_config, owner_profiles, wait_for

INSTANCE = "deepseek-maha-srv"
QUESTION = "Оцени по шкале от 1 до 5, понятен ли текст: «Кот спит на окне». Ответь JSON."
SCORE = '```json\n{"score":5,"why":"Смысл ясен."}\n```'


def texts(rpc, session):
    try:
        return [text for _, _, text in transcript(rpc, session)]
    except (AssertionError, KeyError, RuntimeError):
        return []


def status(rpc, session):
    return tool(rpc, "session_status", session_ref=session).get("status")


def start(bins, home, world, config, env):
    profile = owner_profiles(bins, home, world, config, env, harness="deepseek", instance=INSTANCE)["deepseek"]
    return profile, RpcProcess(bins["herder_native_stdio"], profile, env)


def run(stack, bins, root):
    world = World(root, "deepseek")
    stack.callback(world.close)
    home = root / "home"
    home.mkdir(mode=0o700)
    env = base_env(home)
    limits = home / '.local/state/agent-herder/deepseek-pace.json'
    limits.parent.mkdir(parents=True, exist_ok=True)
    limits.write_text(json.dumps(dict(minute=40, hour=100)))
    profile, rpc = start(bins, home, world, bridge_config(root, world), env)
    stack.callback(rpc.close)
    # Live 25.12 after a reboot: herder started while Chrome was still closed and DeepSeek never came back.
    world.flag("offline")
    rpc.preflight()
    exact(tool(rpc, "session_list", instance_ref=INSTANCE)["sessions"], [], "with Chrome closed the list still answers")
    owner_task(rpc, "session_create", {"instance_ref": INSTANCE, "request_key": "closed", "prompt": "Рано."})
    world.flag("offline", on=False)

    world.flag("slow")
    session = mutate(rpc, "session_create", {"instance_ref": INSTANCE, "request_key": "first",
                                             "prompt": QUESTION})["create"]["session_ref"]
    exact([row["text"] for row in world.rows("send")], [QUESTION], "the question is sent once")
    row = next(row for row in tool(rpc, "session_list", instance_ref=INSTANCE)["sessions"] if row["session_ref"] == session)
    link, chat = row["native"]["meta"]["sourceRoute"], world.rows("send")[0]["chat"]
    exact(link, f"https://chat.deepseek.com/a/chat/s/{chat}", "the link opens the chat")
    exact(status(rpc, session), "running", "an answer that still comes is running")
    exact(wait_for(lambda: status(rpc, session) == "idle", 30), True, "the end of the answer is seen")
    exact(texts(rpc, session), [QUESTION, SCORE], "the whole answer, as the model wrote it")
    world.flag("slow", on=False)

    asked = [QUESTION, SCORE]
    for number in range(2, 5):
        question = f"Вопрос {number}."
        rpc_tool(rpc, "deliver_message", {"session_ref": session, "mode": "start", "message": question,
                                          "request_key": f"turn-{number}"})
        asked += [question, f"Ответ: {question}"]
        exact(wait_for(lambda: texts(rpc, session) == asked, 30), True, f"turn {number}: every message, also those not drawn")

    # Chrome is restarted under a running herder: its tabs are gone, the chat is not.
    world.flag("offline")
    world.ask({"only": [0]})
    texts(rpc, session)
    world.flag("offline", on=False)
    exact(wait_for(lambda: texts(rpc, session) == asked, 30), True, "the chat is read after Chrome came back")
    rpc_tool(rpc, "deliver_message", {"session_ref": session, "mode": "start", "message": "Ты тут?", "request_key": "back"})
    asked += ["Ты тут?", "Ответ: Ты тут?"]
    exact(wait_for(lambda: texts(rpc, session) == asked, 30), True, "a turn after Chrome came back")

    world.flag("slow")
    rpc_tool(rpc, "deliver_message", {"session_ref": session, "mode": "start", "message": "Долгий вопрос.", "request_key": "long"})
    exact(status(rpc, session), "running", "the long answer runs")
    rpc_tool(rpc, "session_stop", {"session_ref": session, "request_key": "stop"})
    exact(wait_for(lambda: len(world.rows("stopped")) == 1, 15), True, "the answer is stopped on the page")
    exact(wait_for(lambda: status(rpc, session) == "idle", 15), True, "a stopped answer does not run")
    world.flag("slow", on=False)
    asked = [*asked, "Долгий вопрос."]  # and as much of an answer as had come

    world.flag("refuse")
    refused, _ = owner_task(rpc, "session_create", {"instance_ref": INSTANCE, "request_key": "over", "prompt": "Лишний вопрос."})
    check("browser_site_refused" in json.dumps(refused), f"the site's own refusal is named: {refused}")
    world.flag("refuse", on=False)

    # A call in an answer is run only when the message gave the model the tools.
    mutate(rpc, "session_create", {"instance_ref": INSTANCE, "request_key": "quote", "prompt": "Процитируй вызов."})
    helper = mutate(rpc, "session_create", {"instance_ref": INSTANCE, "request_key": "tools",
                                            "prompt": "@mcp Какие есть серверы?"})["create"]["session_ref"]
    exact(wait_for(lambda: status(rpc, helper) == "idle", 40), True, "the chat with tools ends")
    rows = texts(rpc, helper)
    check(rows[0].startswith("@mcp") and rows[0].endswith("Какие есть серверы?"), f"the task is asked: {rows}")
    exact([rows[2][:26], rows[3]], ["[MCP Result: hub/discover]", "Нашёл: server-100."], "the call's result is answered")
    exact(len(world.rows("call")), 1, "one call is made, the quoted one is not")

    # Another chat is written to while the model still works with the tools: its calls go on.
    world.flag("slow")
    first = mutate(rpc, "session_create", {"instance_ref": INSTANCE, "request_key": "tools-2",
                                           "prompt": "@mcp А теперь?"})["create"]["session_ref"]
    exact(status(rpc, first), "running", "the first chat works")
    mutate(rpc, "session_create", {"instance_ref": INSTANCE, "request_key": "beside", "prompt": "Рядом."})
    world.flag("slow", on=False)
    exact(wait_for(lambda: len(world.rows("call")) == 2, 30), True, "the call of the first chat is pressed")
    exact(wait_for(lambda: texts(rpc, first)[-1:] == ["Нашёл: server-100."], 30), True, "its result is answered")

    world.flag('fail-result')
    retry = mutate(rpc, 'session_create', {'instance_ref': INSTANCE, 'request_key': 'retry',
        'prompt': '@mcp Повтор'})['create']['session_ref']
    exact(wait_for(lambda: len(world.rows('failed-result')) == 1, 20), True, 'result refused')
    world.flag('fail-result', on=False)
    exact(wait_for(lambda: texts(rpc, retry)[-1:] == ['Нашёл: server-100.'], 95), True, 'row recovered')
    exact(len(world.rows('call')), 3, 'command ran once')
    exact(len(texts(rpc, retry)), 4, 'no duplicate result')

    limits.write_text(json.dumps(dict(minute=1, hour=100)))
    world.flag('rate-four')
    limits.write_text(json.dumps(dict(minute=4, hour=100)))
    many = mutate(rpc, 'session_create', {'instance_ref': INSTANCE, 'request_key': 'many',
        'prompt': '@mcp Пятнадцать'})['create']['session_ref']
    exact(wait_for(lambda: texts(rpc, many)[-1:] == ['Нашёл: server-100.'], 320), True, 'paced answer')
    exact(len(world.rows('call')), 18, 'fifteen calls')
    exact(world.rows('over-rate'), [], 'no rate refusals')

    # A runner that knows nothing of the chat reads it from the page again.
    rpc.close()
    again = RpcProcess(bins["herder_native_stdio"], profile, env)
    stack.callback(again.close)
    again.preflight()
    exact(wait_for(lambda: texts(again, session)[:len(asked)] == asked, 30), True, "the chat is read after a restart")
    exact(world.rows("unexpected"), [], "herder makes no request of its own")
    return {"turns": 4}


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
