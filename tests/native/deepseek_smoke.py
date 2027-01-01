#!/usr/bin/env python3
"""A chat without tools on chat.deepseek.com through the real runner: a question, its whole answer, a second turn.

Live 25.12 the adapter could not send at all: it looked for the English words of the message box, and pressed the last
button of the page, which is the BezHands bridge's. Nothing told that an answer still ran, so half of it was read as whole.
"""
import json
import sys
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, HTTPServer
from threading import Thread

from ahap_opencode_stand import RpcProcess, rpc_tool, wait_task
from bezbrowser_smoke import mutate, tool, transcript
from browser_adapter_smoke import check, exact, owner_task
from chatgpt_draft_smoke import main
from chatgpt_chain_stand import Herder, FakeOpenCode, ThreadingHTTPServer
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


def notice_sink(stack, home, env):
    received = []
    attempts = []

    class Sink(BaseHTTPRequestHandler):
        # A client that dies mid-POST must not hold the single-threaded server forever:
        # the fixture once hung past its own receipt on exactly that (and CI run
        # 52425192685 failed its notice wait on a POST that never completed).
        timeout = 30

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            if self.path != '/v1/human-requests' or self.headers.get('Authorization') != 'Bearer fixture' or body['project'] != 'fixture':
                self.send_error(400)
                return
            attempts.append((body['request_id'], time.monotonic()))
            if len(attempts) == 2:
                self.send_error(503)
                return
            received.append(body)
            self.send_response(200)
            self.end_headers()

    server = HTTPServer(('127.0.0.1', 0), Sink)
    stack.callback(server.server_close)
    Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.shutdown)
    config = home / '.config/agent-herder/herder.env'
    config.parent.mkdir(parents=True, exist_ok=True)
    config.write_text(f'NOTIFY_CENTER_EVENT_URL=http://127.0.0.1:{server.server_port}/v1/events\n')
    env.update(ASK_HUMAN_ENV_FILE=str(config), NOTIFY_CENTER_PROJECT='fixture', NOTIFY_CENTER_TOKEN='fixture')
    config.chmod(0o600)
    return received, attempts


def run(stack, bins, root):
    world = World(root, "deepseek")
    stack.callback(world.close)
    home = root / "home"
    home.mkdir(mode=0o700)
    env = base_env(home)
    notices, attempts = notice_sink(stack, home, env)
    runner = root / 'runner'
    runner.mkdir(mode=0o700)
    config = bridge_config(root, world)
    # The settings server and stdio owner share only the core HOME, with independent databases.
    fake = ThreadingHTTPServer(('127.0.0.1', 0), FakeOpenCode)
    fake.daemon_threads = True
    stack.callback(fake.server_close)
    Thread(target=fake.serve_forever, daemon=True).start()
    stack.callback(fake.shutdown)
    profiles = owner_profiles(bins, home, world, config, env, f'http://127.0.0.1:{fake.server_port}')
    http = Herder(bins['herder_native_stdio'].with_name('herder-http'), {'opencode': profiles['opencode']}, env, home, root / 'http.log')
    stack.callback(http.close)
    def save(minute, hour=100):
        limits = dict(minute=minute, hour=hour)
        origin = f'http://{http.address}'
        req = urllib.request.Request(f'{origin}/api/settings/deepseek-pace', json.dumps(limits).encode(),
                                     {'Content-Type': 'application/json', 'Origin': origin}, method='PUT')
        with urllib.request.urlopen(req, timeout=10) as response:
            exact(json.load(response), limits, 'saved pace')
    state = '.local/state/agent-herder'
    mailbox = 'channels/topics/agent-herder.jsonl'
    def letters(count):
        exact(len((home / state / mailbox).read_text().splitlines()), count, 'one core letter per pause')
        check(not (runner / state / mailbox).exists(), 'runner never posts mail')
    save(40)
    profile = owner_profiles(bins, runner, world, config, env, harness='deepseek', instance=INSTANCE)['deepseek']
    rpc = RpcProcess(bins['herder_native_stdio'], profile, env)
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
    exact(world.ask({"only": [0]}), True, "every tab but the keeper is closed")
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

    for n, flag in enumerate(('captcha', 'login'), 1):
        world.flag('slow')
        paused = mutate(rpc, 'session_create', {'instance_ref': INSTANCE, 'request_key': flag,
            'prompt': '@mcp Проверка паузы'})['create']['session_ref']
        sent = len(world.rows('send'))
        topic = home / state / mailbox
        if n == 1:
            topic.mkdir(parents=True)  # a directory where the mailbox needs a file
        world.flag(flag)
        exact(wait_for(lambda: len(notices) == n, 55), True, 'one owner request even with mailbox down')
        if n == 1:
            topic.rmdir()
            exact(wait_for(lambda: topic.is_file() and bool(topic.read_text()), 45), True, 'mailbox recovers independently')
        else:
            exact(len(attempts), 3, 'only the failed request retried')
            exact(attempts[1][0], attempts[2][0], 'stable request key')
            check(attempts[2][1] - attempts[1][1] >= 29.9, 'no hot retry')
        message = notices[-1]['message']
        check('DeepSeek приостановлен' in message and 'https://chat.deepseek.com' in message and 'Chrome на stand' in message, message)
        check(('капчу' if n == 1 else 'войдите') in message, message)
        letters(n)
        exact(status(rpc, session), 'idle', 'finished sibling keeps its status')
        exact(status(rpc, paused), 'running', 'paused work is still running')
        started = time.monotonic()
        tool(rpc, 'session_list', instance_ref=INSTANCE)
        tool(rpc, 'session_messages', session_ref=session)
        check(time.monotonic() - started < 5, 'sibling reads remain available')
        for method in ('session_status', 'session_messages'):
            wait = tool(rpc, method, session_ref=paused)['wait']
            check(wait['url'] in message and wait['hostId'] == 'stand', f'{method}: {wait} vs {message}')
            exact(wait['reason'], 'captcha' if flag == 'captcha' else 'sign_in', 'owner wait reason')
            check(wait['since'] > 0 and wait['until'] is None, 'until owner clears the page')
        exact(wait_for(lambda: len(world.rows('call')) > 2+n, 8), False, 'no press during owner wait')
        exact(len(world.rows('send')), sent, 'no send during owner wait')
        world.flag(flag, on=False)
        if flag == 'login':
            world.flag('unanswered-extra')
            for attempt in range(20):
                probe = world.ask({'open': 'https://chat.deepseek.com/fixture-probe'})
                world.page(probe, "localStorage.removeItem('__appKit_userInfo')")
                world.ask({'close': probe})
                exact(world.ask({'sign_in_elsewhere': True}), True, f'sign-in elsewhere attempt {attempt + 1}')
                signed_in = world.ask({'open': 'https://chat.deepseek.com/fixture-probe'})
                exact(
                    world.page(signed_in, 'localStorage.getItem("__appKit_userInfo")'),
                    '{"value":"fixture-user","__version":"0"}',
                    f'sign-in value visible in a second page attempt {attempt + 1}',
                )
                world.ask({'close': signed_in})
            world.flag('unanswered-extra', on=False)
        world.flag('slow', on=False)
        exact(wait_for(lambda: texts(rpc, paused)[-1:] == ['Нашёл: server-100.'], 40), True, 'owner cleared page')
        exact(len(notices), n, 'owner request was not repeated')

    def ledger():
        """The runner's own record of sends of this account, in ms (one file per account scope)."""
        files = [p for p in (runner / state).glob('deepseek-*.json') if len(p.stem) == len('deepseek-') + 64]
        exact(len(files), 1, 'one send ledger for the one account')
        now = time.time() * 1000
        return sorted(at for at in json.loads(files[0].read_text()) if now - at < 3_600_000)

    def pace_until(minute, hour):
        """The end of the wait that the limits in force allow, as the runner must compute it, or None for room now."""
        times, now = ledger(), time.time() * 1000
        ends = [times[-count] + window for count, window in ((minute, 60_000), (hour, 3_600_000)) if len(times) >= count]
        return max((end for end in ends if end > now), default=None)

    world.flag('slow')
    many = mutate(rpc, 'session_create', {'instance_ref': INSTANCE, 'request_key': 'many',
        'prompt': '@mcp Пятнадцать'})['create']['session_ref']
    world.flag('slow', on=False)
    save(1)
    exact(wait_for(lambda: any('pace' in p.read_text() for p in (runner / state).glob('deepseek-*.wait')), 25), True, 'lower limit takes effect')
    world.flag('rate-four')
    save(4)
    # The sends of the earlier turns may still fill the minute: then waiting is right, but only as long as 4/min asks.
    def follows_raised_limit():
        until = (tool(rpc, 'session_status', session_ref=many).get('wait') or {}).get('until')
        expected = pace_until(4, 100)
        return until == expected or (until is not None and expected is not None and abs(until - expected) <= 1_000)
    exact(wait_for(follows_raised_limit, 5), True, 'raising the live limit moves the pace wait to the new limit')
    exact(wait_for(lambda: texts(rpc, many)[-1:] == ['Нашёл: server-100.'], 320), True, 'paced answer')
    # A message with tools goes out with the tool instructions between "@mcp" and the question.
    exact(sum(row['text'].startswith('@mcp') and row['text'].endswith('Пятнадцать') for row in world.rows('send')), 1,
          'the paced message is sent exactly once')
    exact(len(world.rows('call')), 20, 'fifteen calls')
    exact(world.rows('over-rate'), [], 'no rate refusals')

    world.flag('rate-four', on=False)

    # Live 29.12 on server-100: a finished, idle chat; the hour was used up; the send over the limit came back
    # "outcome unknown", the chat stayed running for 57 minutes and refused every later message, also after the
    # limit was raised. Now the send is plainly not sent, the chat stays idle, and a raised limit frees it at once.
    # A chat nobody stopped: `session` above carries a person's stop, which holds every later send (not_claimed).
    old = many
    # The answer text can be readable a moment before the runner reports the turn finished.
    exact(wait_for(lambda: status(rpc, old) == 'idle', 30), True, 'the old chat is finished')
    save(40, len(ledger()))
    time.sleep(3)  # the core hands the limits to the runner every second
    sent = len(world.rows('send'))
    # The runner can wait up to 18 s for pace before refusing. The MCP task still
    # completes even when the page never receives a message; read its result.
    pace_request = {'session_ref': old, 'mode': 'current',
                    'message': 'Сверх лимита.', 'request_key': 'over-pace'}
    handle = rpc_tool(rpc, 'deliver_message', pace_request, timeout=60)
    task_id = handle.get('taskId')
    check(task_id, f'over-limit send missing task: {handle}')
    task = wait_task(rpc, task_id)
    exact(task.get('taskId'), task_id, 'over-limit task correlation')
    exact(task.get('status'), 'completed', 'over-limit task status')
    refused = task['result']
    body = refused.get('structuredContent', {})
    reason = body.get('reason') or ''
    check(refused.get('isError') and body.get('effect') == 'none' and
          'deepseek_pace' in reason and 'retry after' in reason,
          f'a send over the limit is plainly not sent, with when to retry: {refused}')
    exact(len(world.rows('send')), sent, 'nothing is sent over the limit')
    exact(status(rpc, old), 'idle', 'a refused send does not leave the finished chat running')
    save(40)
    time.sleep(3)
    mutate(rpc, 'deliver_message', {'session_ref': old, 'mode': 'current', 'message': 'После лимита.',
                                    'request_key': 'after-pace'})
    exact(wait_for(lambda: texts(rpc, old)[-2:] == ['После лимита.', 'Ответ: После лимита.'], 30), True,
          'a raised limit frees the chat')
    exact(sum(row['text'] == 'После лимита.' for row in world.rows('send')), 1, 'the message arrives exactly once')
    exact(sum(row['text'] == 'Сверх лимита.' for row in world.rows('send')), 0, 'the refused message never went out')
    world.flag('slow')
    mutate(rpc, 'session_create', {'instance_ref': INSTANCE, 'request_key': 'restart-pause',
        'prompt': '@mcp Пауза перед перезапуском'})
    world.flag('captcha')
    exact(wait_for(lambda: len(notices) == 3, 20), True, 'captcha before restart')
    exact(len({notice['request_id'] for notice in notices}), 3, 'each distinct wait has its own request')
    letters(3)
    rpc.close()
    exact(world.ask({'only': [0]}), True, 'every tab is closed for the restart')
    again = RpcProcess(bins["herder_native_stdio"], profile, env)
    stack.callback(again.close)
    again.preflight()
    tool(again, 'session_list', instance_ref=INSTANCE)
    exact(wait_for(lambda: len(notices) > 3, 3), False, 'restart while still paused')
    letters(3)
    world.flag('captcha', on=False)
    world.flag('slow', on=False)
    resumed = mutate(again, 'session_create', {'instance_ref': INSTANCE, 'request_key': 'after-pause',
        'prompt': 'Продолжай.'})['create']['session_ref']
    exact(wait_for(lambda: texts(again, resumed)[-1:] == ['Ответ: Продолжай.'], 30), True, 'new tab recovered')
    exact(len(notices), 3, 'restart did not repeat the notice')
    letters(3)
    exact(wait_for(lambda: texts(again, session)[:len(asked)] == asked, 30), True, "the chat is read after a restart")
    exact(world.rows("unexpected"), [], "herder makes no request of its own")
    return {"turns": 4}


if __name__ == "__main__":
    sys.exit(main(run, __doc__))
