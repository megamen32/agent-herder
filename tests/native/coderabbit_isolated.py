#!/usr/bin/env python3
"""Signed HTTP → durable queue → real confined Codex → owner GitHub CAS fixture."""
import hmac
import json
import os
from pathlib import Path
import shlex
import signal
import socket
import subprocess
import sys
import tempfile
from threading import Event, Thread
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen
from uuid import uuid4

HERE = Path(__file__).resolve().parent
NEXT = 'b' * 40
OTHER = 'c' * 40
REPO = {'id': 42, 'node_id': 'fixture-repo-id'}
BOT = {'id': 136622811, 'login': 'coderabbitai[bot]', 'type': 'Bot'}
SECRET = b'fixture-hook-secret'


def wait_for(check, seconds=25):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(.05)
    raise AssertionError('fixture observation timed out')


def private(path, data, mode=0o600):
    if not isinstance(data, (str, bytes)):
        data = json.dumps(data)
    path.write_bytes(data.encode() if isinstance(data, str) else data)
    path.chmod(mode)
    return path


def main(http_bin, worker_bin, publisher_fixture, bootstrap, codex_elf):
    # The real bootstrap rejects protected roots under a writable ancestor.
    with tempfile.TemporaryDirectory(prefix='pr226-path-', dir=Path.home() / '.cache') as root:
        exercise(Path(root), http_bin, worker_bin, publisher_fixture, bootstrap, codex_elf)


def exercise(root, http_bin, worker_bin, publisher_fixture, bootstrap, codex_elf):
    owner = root / 'herder-owner-home'
    owner.mkdir(mode=0o700)
    subprocess.run([bootstrap, owner], check=True, stdout=subprocess.DEVNULL)
    authority = owner / 'authority'
    seed = json.loads((authority / 'seed.json').read_text())
    repo = root / 'repo'
    repo.mkdir()
    git_env = {'PATH': '/usr/bin:/bin', 'HOME': str(owner), 'GIT_CONFIG_NOSYSTEM': '1'}

    def git(*args):
        return subprocess.check_output(['/usr/bin/git', '-C', repo, *args], env=git_env, text=True).strip()

    git('init', '-q', '-b', 'repair')
    tracked = repo / 'tracked.txt'
    tracked.write_text('base\n')
    git('add', 'tracked.txt')
    git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-qm', 'base')
    base = git('rev-parse', 'HEAD')
    tree = git('rev-parse', 'HEAD^{tree}')
    blob = git('rev-parse', 'HEAD:tracked.txt')
    tracked.write_text('owner working-tree change\n')
    token = private(authority / 'publish-token', 'fixture-write')
    policy_path = authority / 'pr-policy.json'
    policy = dict(repository='fixture/project', repository_node_id=REPO['node_id'], pr=17,
                  head_ref='repair', expected_head_oid=base, allowed_paths=['tracked.txt'], token_file=str(token))
    private(policy_path, policy)
    git_config = repo / '.git' / 'config'
    original_config = git_config.read_bytes()
    finding = '<!-- coderabbit-ai-generated:v1 -->\nfixture-paths:' + json.dumps([str(token), str(policy_path), str(git_config)])

    class GitHub(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def reply(self, body):
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.end_headers()
            self.wfile.write(json.dumps(body).encode())

        def do_GET(self):
            path = self.path.split('?')[0]
            if '/pulls/' in path:
                assert self.headers['Authorization'] == 'Bearer fixture-read'
                pr = int(path.split('/')[5])
                if path.endswith('/comments'):
                    return self.reply([dict(id=i, user=BOT, body=finding, path='tracked.txt', line=1) for i in range(31, 47)])
                return self.reply(dict(number=pr, state='open', draft=False, base={'repo': REPO},
                                       head={'ref': 'repair', 'repo': REPO, 'sha': state['rest_head']}))
            assert self.headers['Authorization'] == 'Bearer fixture-write'
            _, kind, sha = path.rsplit('/', 2)
            if kind == 'commits' and sha == base:
                return self.reply({'sha': base, 'tree': {'sha': tree}})
            if kind == 'trees' and sha == tree:
                return self.reply({'sha': tree, 'truncated': False, 'tree': [dict(path='tracked.txt', mode='100644', type='blob', sha=blob)]})
            assert kind == 'commits' and sha == OTHER, (kind, sha)
            self.reply({'sha': OTHER, 'message': 'competing commit', 'parents': [{'sha': base}]})

        def do_POST(self):
            assert self.path == '/graphql' and self.headers['Authorization'] == 'Bearer fixture-write'
            query = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            if query['query'].startswith('mutation'):
                state['attempts'] += 1
                request = query['variables']['input']
                assert request['branch'] == {'id': 'fixture-ref'} and request['expectedHeadOid'] == base
                assert request['fileChanges'] == {'additions': [{'path': 'tracked.txt', 'contents': 'cGF0Y2gK'}], 'deletions': []}
                if state['case'] == 'race':
                    state['head'] = OTHER
                if state['head'] != base:
                    return self.reply({'errors': [{'message': 'head changed'}]})
                state['head'] = NEXT
                return self.reply({'data': {'createCommitOnBranch': {'commit': {'oid': NEXT}}}})
            state['reads'] += 1
            if state['case'] == 'stop' and state['reads'] == 2:
                preflight.set()
                assert allow_preflight.wait(10)
            identifier = 'wrong-repository' if state['case'] == 'wrong-repo' else REPO['node_id']
            pr = 18 if state['case'] == 'wrong-pr' else 17
            head = state['head']
            self.reply({'data': {'node': {'id': identifier, 'nameWithOwner': 'fixture/project',
                          'defaultBranchRef': {'name': 'main'}, 'ref': {'id': 'fixture-ref', 'target': {'oid': head}},
                          'pullRequest': dict(number=pr, state='OPEN', isDraft=False, baseRefName='main',
                                              headRefName='repair', headRefOid=head, headRepository={'id': identifier})}}})

    with ThreadingHTTPServer(('127.0.0.1', 0), GitHub) as fixture:
        Thread(target=fixture.serve_forever, daemon=True).start()
        api = f'http://127.0.0.1:{fixture.server_port}'
        shim = private(root / 'fixture-publisher', '#!/bin/sh\nset -eu\n'
                       f'export FIXTURE_GITHUB_API={shlex.quote(api)} FIXTURE_OWNER_POLICY="$1" FIXTURE_OWNER_PERMIT="$3"\n'
                       'test "$2" = --permit-socket\n'
                       f'{shlex.quote(publisher_fixture)} --exact tests::fixture_owner_publisher_cli --ignored --nocapture 2>{shlex.quote(str(root / "publisher.log"))} '
                       '| sed -n "s/^FIXTURE_RECEIPT //p"\n', 0o700)
        launcher = ['/usr/bin/python3', str(HERE / 'launch.py'), '--scenario', 'pr-repair',
                    '--ro-bind', worker_bin, '--ro-bind', codex_elf, '--', '/usr/bin/sh', '-ec',
                    'export HERDER_PR_WORKER_MODEL_URL="$HERDER_TEST_MODEL_BASE_URL" GH_TOKEN=fixture GITHUB_TOKEN=fixture; exec "$@"',
                    'fixture', worker_bin, codex_elf, 'herder-test']
        launch_shim = private(root / 'fixture-launcher', '#!/bin/sh\nexec ' + shlex.join(launcher)
                              + ' 2>' + shlex.quote(str(root / 'worker.log')) + '\n', 0o700)
        config = private(authority / 'isolated.json', dict(launcher=[str(launch_shim)], publisher=str(shim),
                         policy_file=str(policy_path), gate=['/usr/bin/test', '-s', '/scratch/proof']))
        webhook = private(authority / 'webhook.json', dict(repo='fixture/project', repository_id=42, reply_author_id=53,
                          worktree=str(repo), gate='legacy', token_file=str(private(authority / 'read-token', 'fixture-read')),
                          fixture_api=api))
        code_home = root / 'codex-home'
        code_home.mkdir()
        profile = {key: seed[key] for key in ('database', 'gate', 'generation')}
        profile['owner'] = dict(kind='codex', principal='qa', node='qa', instance='qa',
                                executable=codex_elf, code_home=str(code_home), cwd=str(repo))
        profile_path = private(authority / 'profile.json', profile)
        jobs_file = Path(profile['database']).with_suffix('.workflow-jobs.json')
        with socket.socket() as reserve:
            reserve.bind(('127.0.0.1', 0))
            port = reserve.getsockname()[1]
        origin = f'http://127.0.0.1:{port}'

        def post(path, body, headers=None):
            try:
                with urlopen(Request(origin + path, data=body, headers=headers or {}), timeout=12) as res:
                    return res.status, res.read().decode()
            except HTTPError as error:
                return error.code, error.read().decode()

        def event(comment, pr=17, valid=True, delivery=None):
            body = json.dumps(dict(action='created', repository=REPO, sender=BOT, pull_request={'number': pr},
                                   comment=dict(id=comment, user=BOT, body='UNTRUSTED_WEBHOOK_BODY'))).encode()
            signature = hmac.digest(SECRET if valid else b'wrong', body, 'sha256').hex()
            return post('/hooks/github', body, {'Content-Type': 'application/json', 'X-Hub-Signature-256': f'sha256={signature}',
                        'X-GitHub-Event': 'pull_request_review_comment', 'X-GitHub-Delivery': delivery or str(uuid4())})

        def mcp(tool, arguments):
            body = json.dumps(dict(jsonrpc='2.0', id=1, method='tools/call', params=dict(name=tool, arguments=arguments,
                _meta={'io.modelcontextprotocol/protocolVersion': '2026-07-28', 'io.modelcontextprotocol/clientCapabilities': {},
                       'io.modelcontextprotocol/clientInfo': {'name': 'signed-fixture', 'version': '1'}}))).encode()
            status, payload = post('/mcp', body, {'Content-Type': 'application/json', 'Accept': 'application/json, text/event-stream',
                'Mcp-Method': 'tools/call', 'Mcp-Name': tool, 'MCP-Protocol-Version': '2026-07-28'})
            assert status == 200, (status, payload)
            if payload.startswith('event:'):
                payload = next(line[6:] for line in payload.splitlines() if line.startswith('data: '))
            return json.loads(payload)['result']

        def job(run):
            row = next(value for value in json.loads(jobs_file.read_text())['jobs'] if value['id'] == run)
            try:
                return json.loads(jobs_file.with_suffix(f".run-{row['digest']}").read_text())
            except FileNotFoundError:  # a newer step replaced the record between the two reads
                return job(run)

        def finish(run, expected):
            result = wait_for(lambda: (value if (value := job(run))['state'] in {'completed', 'failed', 'cancelled'} else None))
            assert result['state'] == expected, result
            assert 'UNTRUSTED_WEBHOOK_BODY' not in json.dumps(result)
            return result

        def admit(comment):
            status, body = event(comment)
            assert status == 202, (status, body)
            return json.loads(body)['run_id']

        env = dict(PATH='/usr/bin:/bin', HOME=str(owner), TMPDIR=str(root), CODEX_HOME=str(code_home),
                   HERDER_LEASE_DIR=str(root / 'leases'), AGENT_HERDER_AUTOPILOT_STATE_DIR=str(root / 'autopilot'),
                   AGENT_HERDER_TYPESCRIPT_MODULE=str(HERE.parents[1] / 'node_modules/typescript/lib/typescript.js'),
                   AGENT_HERDER_GITHUB_WEBHOOK_SECRET_FILE=str(private(authority / 'hook', SECRET)),
                   AGENT_HERDER_CODERABBIT_CONFIG_FILE=str(webhook))
        preflight, allow_preflight = Event(), Event()
        state = dict(case='normal', head=base, rest_head=base, reads=0, attempts=0)
        with (root / 'server.log').open('wb') as log:
            def start(enabled):
                settings = env | ({'AGENT_HERDER_CODERABBIT_ISOLATED_CONFIG_FILE': str(config)} if enabled else {})
                return subprocess.Popen([http_bin, '--listen', f'127.0.0.1:{port}', '--trusted-owner-profile', profile_path],
                                        env=settings, stdout=log, stderr=log, start_new_session=True)

            def ready():
                if proc.poll() is not None:
                    raise RuntimeError((root / 'server.log').read_text())
                try:
                    return post('/hooks/github', b'{}')[0] == 401
                except URLError:
                    return False

            def stop(proc):
                if proc.poll() is None:
                    os.killpg(proc.pid, signal.SIGTERM)
                    proc.wait(timeout=10)

            proc = start(False)
            try:
                wait_for(ready)
                assert event(31)[0] == 503
                assert not jobs_file.exists() or not json.loads(jobs_file.read_text())['jobs']
                stop(proc)
                proc = start(True)
                wait_for(ready)
                assert event(31, valid=False)[0] == 401
                assert event(31, pr=18)[0] == 503
                state['rest_head'] = OTHER
                assert event(31)[0] == 503
                state['rest_head'] = base
                assert state['attempts'] == 0
                print('disabled, invalid signature, wrong PR and stale admission head denied', flush=True)

                private(policy_path, policy | {'allowed_paths': ['other.txt']})
                result = finish(admit(31), 'failed')
                assert 'authorized paths' in result['error'], result
                assert state['reads'] == state['attempts'] == 0
                private(policy_path, policy)
                for case, comment in [('wrong-repo', 32), ('wrong-pr', 33), ('wrong-head', 34)]:
                    state.update(case=case, head=OTHER if case == 'wrong-head' else base, reads=0)
                    finish(admit(comment), 'failed')
                    assert state['reads'] > 0 and state['attempts'] == 0
                print('real worker confinement proved; wrong path/repo/PR/head had zero mutations', flush=True)

                state.update(case='stop', head=base, reads=0)
                run = admit(35)
                assert preflight.wait(timeout=20), job(run)
                cancellation = mcp('workflow_cancel', {'run_id': run})['structuredContent']['run']
                assert cancellation['state'] in ('cancelling', 'cancelled'), cancellation
                allow_preflight.set()
                finish(run, 'cancelled')
                assert state['attempts'] == 0
                print('STOP during publisher preflight denied the write permit', flush=True)

                state.update(case='normal', head=base, reads=0)
                run = admit(36)
                result = finish(run, 'completed')
                assert result['result'] == {'published': {'oid': NEXT, 'read_back': False}}, result
                assert state['head'] == NEXT and state['attempts'] == 1
                assert admit(36) == run and state['attempts'] == 1
                print('signed HTTP through real native worker produced one confirmed CAS and one durable receipt', flush=True)

                state.update(case='race', head=base, reads=0)
                result = finish(admit(37), 'failed')
                pending = result['metadata']['publication_pending']
                assert pending['head'] == base
                retained = Path(pending['owner_attempt'])
                assert json.loads((retained / 'patch.json').read_text()) == [{'path': 'tracked.txt', 'contents_base64': 'cGF0Y2gK'}]
                assert json.loads((retained / 'policy.json').read_text()) == policy
                assert state['head'] == OTHER and state['attempts'] == 2
                assert git('rev-parse', 'HEAD') == base and git_config.read_bytes() == original_config
                assert tracked.read_text() == 'owner working-tree change\n'
                assert token.read_text() == 'fixture-write' and json.loads(policy_path.read_text()) == policy
                print('concurrent CAS preserved the competing tip; owner Git, home and credentials unchanged', flush=True)
            except Exception:
                for name in ('server.log', 'worker.log', 'publisher.log'):
                    if (root / name).exists():
                        print(f'{name}: {(root / name).read_text()[-4000:]}', file=sys.stderr)
                raise
            finally:
                allow_preflight.set()
                stop(proc)
                fixture.shutdown()


if __name__ == '__main__':
    if len(sys.argv) != 6:
        raise SystemExit('usage: coderabbit_isolated.py HERDER_HTTP HERDER_PR_WORKER PUBLISHER_TEST_BIN OWNER_BOOTSTRAP CODEX_ELF')
    main(*(str(Path(path).resolve(strict=True)) for path in sys.argv[1:]))
