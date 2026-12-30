"""One-command native startup over fake release and local HTTP, never a real harness."""
import importlib.util
import json
import os
from pathlib import Path
import select
import shlex
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.request
from unittest.mock import patch

ROOT=Path(__file__).resolve().parents[2]
sys.path.insert(0,str(ROOT/'scripts'))
import release_channel as release
_start_local_spec = importlib.util.spec_from_file_location('start_local', ROOT/'scripts/start-local.py')
start_local = importlib.util.module_from_spec(_start_local_spec)
_start_local_spec.loader.exec_module(start_local)


@unittest.skipUnless(sys.platform=='linux' and os.uname().machine=='x86_64','Linux package')
class LocalInstall(unittest.TestCase):
    # These are the provider profiles shipped by the Rust adapter catalogue.
    # The fixture deliberately supplies no provider implementation: the test
    # proves that the Herder core starts with one selected provider at a time.
    HARNESS_KINDS = (
        'codex', 'opencode', 'zcode', 'claude', 'chatgpt', 'zai', 'deepseek',
        'browser-chat', 'qoder', 'fast-agent', 'fast-agent-archive', 'minimax',
        'minimax-code', 'hermes', 'acp', 'external', 'external-ahap',
    )

    def test_install_start_with_exactly_one_harness(self):
        with tempfile.TemporaryDirectory(prefix='herder-one-harness-', dir=Path.home()) as tmp:
            root = Path(tmp)
            binary = root / 'bin'
            web = root / 'web'
            out = root / 'out'
            for folder in (binary, web, out):
                folder.mkdir()
            (web / 'index.html').write_text('core cabinet')
            (binary / 'ahap-owner-bootstrap').write_text("""#!/usr/bin/env python3
import json,pathlib,sys
authority=pathlib.Path(sys.argv[1])/'authority';authority.mkdir()
for name in ('state.db','gate'): (authority/name).write_text('fixture')
seed={'database':str(authority/'state.db'),'gate':str(authority/'gate'),'generation':'fixture'}
(authority/'seed.json').write_text(json.dumps(seed))
""")
            (binary / 'herder-http').write_text("""#!/usr/bin/env python3
import http.server,sys
args=sys.argv; addr=args[args.index('--listen')+1]
class Handler(http.server.BaseHTTPRequestHandler):
 def do_GET(self):
  if self.path=='/health':
   self.send_response(200);self.end_headers();self.wfile.write(b'{"ok":true}');return
  if self.path in ('/','/workflows','/goals','/mail'):
   self.send_response(200);self.end_headers();self.wfile.write(b'core page');return
  self.send_error(404)
 def do_POST(self):
  if self.path in ('/api/goal','/api/mail','/api/workflow'):
   self.send_response(200);self.end_headers();self.wfile.write(b'{"accepted":true}');return
  self.send_error(404)
server=http.server.HTTPServer(('127.0.0.1',int(addr.split(':')[1])),Handler)
print('herder-http: listening on '+addr,flush=True);server.serve_forever()
""")
            harness = root / 'harness'
            harness.write_text('#!/bin/sh\nexit 0\n')
            harness.chmod(0o700)
            release.pack(binary, web, 'dev-one-harness', 'd' * 40, out)
            target = root / 'releases/download/dev'
            target.parent.mkdir(parents=True)
            target.symlink_to(out)

            for kind in self.HARNESS_KINDS:
                with self.subTest(kind=kind):
                    home = root / ('install-' + kind.replace('-', '_'))
                    sock = socket.socket()
                    sock.bind(('127.0.0.1', 0))
                    port = sock.getsockname()[1]
                    sock.close()
                    env = {
                        **os.environ,
                        'AGENT_HERDER_HOME': str(home),
                        'AGENT_HERDER_RELEASES_URL': f'file://{root}/releases',
                        'AGENT_HERDER_LOCAL_PORT': str(port),
                        'AGENT_HERDER_HARNESS': kind,
                        'AGENT_HERDER_HARNESS_EXECUTABLE': str(harness),
                    }
                    proc = subprocess.Popen(
                        ['sh', str(ROOT / 'scripts/install.sh'), '--channel', 'dev',
                         '--start-local'],
                        env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                        text=True)
                    try:
                        lines = []
                        deadline = time.monotonic() + 15
                        while time.monotonic() < deadline:
                            if select.select([proc.stdout], [], [], .2)[0]:
                                line = proc.stdout.readline()
                                if not line:
                                    break
                                lines.append(line)
                                if 'Healthy local cabinet:' in line:
                                    break
                            if proc.poll() is not None:
                                break
                        self.assertIn('Healthy local cabinet:', ''.join(lines))
                        status = proc.stdout.readline().strip()
                        if kind == 'codex':
                            self.assertTrue(status.startswith('For first Codex sign-in:'))
                            status = proc.stdout.readline().strip()
                        self.assertEqual(
                            status,
                            f'Harness {kind} selected; Herder core, coordination, '
                            'workflows and pages are ready.')
                        profile = json.loads(
                            (home / 'local/herder-owner-home/authority/profile.json').read_text())
                        self.assertEqual(profile['owner']['kind'], kind)
                        for path in ('/', '/workflows', '/goals', '/mail'):
                            with urllib.request.urlopen(
                                    f'http://127.0.0.1:{port}{path}') as response:
                                self.assertEqual(response.status, 200)
                        for path in ('/api/goal', '/api/mail', '/api/workflow'):
                            request = urllib.request.Request(
                                f'http://127.0.0.1:{port}{path}',
                                data=b'{}', method='POST')
                            with urllib.request.urlopen(request) as response:
                                self.assertEqual(response.status, 200)
                    finally:
                        proc.terminate()
                        try:
                            proc.communicate(timeout=5)
                        except subprocess.TimeoutExpired:
                            proc.kill()
                            proc.communicate()

    def test_install_start_health_and_preserve_profile(self):
        # Put the disposable authority below the caller's real private HOME,
        # since actual bootstrap correctly rejects /tmp ancestors.
        with tempfile.TemporaryDirectory(prefix='herder-install-fixture-',dir=Path.home()) as tmp:
            root=Path(tmp)
            home=root/"install $literal 'quote'"; binary=root/'bin'; web=root/'web'; out=root/'out'
            for folder in (binary,web,out):folder.mkdir()
            (web/'index.html').write_text('fixture')
            (binary/'ahap-owner-bootstrap').write_text("""#!/usr/bin/env python3
import json,pathlib,sys
authority=pathlib.Path(sys.argv[1])/'authority';authority.mkdir()
for name in ('state.db','gate'): (authority/name).write_text('retained fixture')
seed={'database':str(authority/'state.db'),'gate':str(authority/'gate'),'generation':'fixture-generation','profile_seed':str(authority/'seed.json')}
(authority/'seed.json').write_text(json.dumps(seed))
print(json.dumps(seed))
""")
            (binary/'herder-http').write_text("""#!/usr/bin/env python3
import http.server,sys
args=sys.argv; addr=args[args.index('--listen')+1]
assert addr.startswith('127.0.0.1:')
class Handler(http.server.BaseHTTPRequestHandler):
 def do_GET(self):
  if self.path!='/health':self.send_error(404);return
  self.send_response(200);self.end_headers();self.wfile.write(b'{"ok":true}')
server=http.server.HTTPServer(('127.0.0.1',int(addr.split(':')[1])),Handler)
print('herder-http: listening on '+addr,flush=True)
server.serve_forever()
""")
            fixture=root/'fixture-codex';fixture.write_text('#!/bin/sh\nexit 0\n');fixture.chmod(0o700)
            release.pack(binary,web,'dev-fixture','a'*40,out)
            target=root/'releases/download/dev';target.parent.mkdir(parents=True);target.symlink_to(out)
            sock=socket.socket();sock.bind(('127.0.0.1',0));port=sock.getsockname()[1];sock.close()
            env={**os.environ,'AGENT_HERDER_HOME':str(home),'AGENT_HERDER_RELEASES_URL':f'file://{root}/releases',
                 'AGENT_HERDER_LOCAL_PORT':str(port),'AGENT_HERDER_CODEX_EXECUTABLE':str(fixture)}
            cmd=['sh',str(ROOT/'scripts/install.sh'),'--channel','dev','--start-local']
            snapshots=[]
            for iteration in range(2):
                if iteration:
                    # Install a new exact release after stopping the first,
                    # without moving the persistent owner profile.
                    newer=root/'out-new';newer.mkdir()
                    release.pack(binary,web,'dev-fixture-2','b'*40,newer)
                    target.unlink();target.symlink_to(newer)
                proc=subprocess.Popen(cmd,env=env,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,text=True)
                lines=[];deadline=time.monotonic()+15
                try:
                    while time.monotonic()<deadline:
                        if select.select([proc.stdout],[],[],.2)[0]:
                            line=proc.stdout.readline()
                            if not line:break
                            lines.append(line)
                            if 'Healthy local cabinet:' in line:break
                        if proc.poll() is not None:break
                    self.assertIn('Healthy local cabinet:', ''.join(lines))
                    # Read the next line, exactly as an owner would copy it.
                    login=proc.stdout.readline().strip()
                    self.assertEqual(login,f'For first Codex sign-in: CODEX_HOME={shlex.quote(str(home/"local/codex-home"))} codex login')
                    self.assertEqual(shlex.split(login.split('For first Codex sign-in: ',1)[1]),
                                     [f'CODEX_HOME={home}/local/codex-home','codex','login'])

                    auth=home/'local/herder-owner-home/authority'
                    snapshots.append({p.name:p.read_bytes() for p in auth.iterdir() if p.is_file()})
                    self.assertIn('profile.json',snapshots[-1])
                    profile=json.loads((home/'local/herder-owner-home/authority/profile.json').read_text())
                    self.assertEqual(profile['owner']['kind'],'codex')
                finally:
                    # Terminate only the command's owned process group.
                    proc.terminate()
                    try:proc.communicate(timeout=5)
                    except subprocess.TimeoutExpired:proc.kill();proc.communicate()
            self.assertEqual(snapshots[0],snapshots[1])
            self.assertEqual((home/'current/VERSION').read_text().strip(),'dev-fixture-2')
            self.assertEqual(os.readlink(home/'previous'),'releases/dev-fixture')
            # An unrelated listener must never be treated as our healthy
            # cabinet, restarted, or killed.
            with socket.socket() as other:
                other.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
                other.bind(('127.0.0.1',port));other.listen()
                blocked=subprocess.run(cmd,env=env,capture_output=True,text=True,timeout=10)
                self.assertNotEqual(blocked.returncode,0)
                self.assertNotIn('Healthy local cabinet:',blocked.stdout)
                self.assertEqual(other.getsockname()[1],port)


    def test_harness_selection_is_independent_for_each_provider(self):
        fake = Path('/bin/true').resolve()
        for kind in ('codex', 'opencode', 'claude', 'zcode', 'chatgpt', 'zai'):
            with self.subTest(kind=kind):
                selected = start_local.select_harness(
                    {'AGENT_HERDER_HARNESS': kind,
                     'AGENT_HERDER_HARNESS_EXECUTABLE': str(fake)},
                    lambda _: None, lambda _: fake)
                self.assertEqual(selected, (kind, fake))
        self.assertEqual(
            start_local.select_harness({'PATH': '/usr/bin:/bin'}, lambda _: None, lambda _: None),
            ('none', None))
        self.assertEqual(
            start_local.select_harness(
                {'AGENT_HERDER_HARNESS': 'opencode',
                 'AGENT_HERDER_HARNESS_EXECUTABLE': '/missing/provider'},
                lambda _: None, lambda _: None),
            ('opencode', None))
        self.assertIn('not available', start_local.harness_status('opencode', None))

    def test_clean_profile_accepts_one_selected_harness_at_a_time(self):
        with tempfile.TemporaryDirectory(prefix='herder-one-harness-', dir=Path.home()) as tmp:
            root = Path(tmp)
            bundle = root / 'bundle'
            bootstrap = bundle / 'bin' / 'ahap-owner-bootstrap'
            bootstrap.parent.mkdir(parents=True)
            bootstrap.write_text("""#!/usr/bin/env python3
import json,pathlib,sys
authority=pathlib.Path(sys.argv[1])/'authority';authority.mkdir()
for name in ('state.db','gate'): (authority/name).write_text('fixture')
seed={'database':str(authority/'state.db'),'gate':str(authority/'gate'),'generation':'fixture'}
(authority/'seed.json').write_text(json.dumps(seed))
""")
            bootstrap.chmod(0o700)
            fake = Path('/bin/true').resolve()
            for kind in ('codex', 'opencode', 'claude', 'zcode', 'chatgpt', 'zai'):
                with self.subTest(kind=kind):
                    local = root / kind
                    local.mkdir(mode=0o700)
                    with patch.dict(os.environ, {
                        'AGENT_HERDER_HARNESS': kind,
                        'AGENT_HERDER_HARNESS_EXECUTABLE': str(fake),
                    }, clear=False):
                        previous_umask = os.umask(0o077)
                        try:
                            profile, _ = start_local.setup(bundle, local)
                        finally:
                            os.umask(previous_umask)
                    self.assertEqual(
                        json.loads(profile.read_text())['owner']['kind'], kind)

    def test_install_start_without_any_harness(self):
        with tempfile.TemporaryDirectory(prefix='herder-no-harness-',dir=Path.home()) as tmp:
            root=Path(tmp)
            home=root/'install'; binary=root/'bin'; web=root/'web'; out=root/'out'
            for folder in (binary,web,out): folder.mkdir()
            (web/'index.html').write_text('core cabinet')
            (binary/'ahap-owner-bootstrap').write_text("""#!/usr/bin/env python3
import json,pathlib,sys
authority=pathlib.Path(sys.argv[1])/'authority';authority.mkdir()
for name in ('state.db','gate'): (authority/name).write_text('retained fixture')
seed={'database':str(authority/'state.db'),'gate':str(authority/'gate'),'generation':'fixture-generation','profile_seed':str(authority/'seed.json')}
(authority/'seed.json').write_text(json.dumps(seed))
""")
            (binary/'herder-http').write_text("""#!/usr/bin/env python3
import http.server,sys
args=sys.argv; addr=args[args.index('--listen')+1]
class Handler(http.server.BaseHTTPRequestHandler):
 def do_GET(self):
  if self.path=='/health':
   self.send_response(200);self.end_headers();self.wfile.write(b'{"ok":true}');return
  if self.path in ('/','/workflows','/goals','/mail'):
   self.send_response(200);self.end_headers();self.wfile.write(b'core page');return
  self.send_error(404)
 def do_POST(self):
  if self.path in ('/api/goal','/api/mail','/api/workflow'):
   self.send_response(200);self.end_headers();self.wfile.write(b'{"accepted":true}');return
  self.send_error(404)
server=http.server.HTTPServer(('127.0.0.1',int(addr.split(':')[1])),Handler)
print('herder-http: listening on '+addr,flush=True);server.serve_forever()
""")
            release.pack(binary,web,'dev-no-harness','c'*40,out)
            target=root/'releases/download/dev';target.parent.mkdir(parents=True);target.symlink_to(out)
            sock=socket.socket();sock.bind(('127.0.0.1',0));port=sock.getsockname()[1];sock.close()
            env={**os.environ,'PATH':'/usr/bin:/bin','AGENT_HERDER_HOME':str(home),
                 'AGENT_HERDER_RELEASES_URL':f'file://{root}/releases',
                 'AGENT_HERDER_LOCAL_PORT':str(port)}
            env.pop('AGENT_HERDER_CODEX_EXECUTABLE',None)
            env.pop('AGENT_HERDER_HARNESS',None)
            env.pop('AGENT_HERDER_HARNESS_EXECUTABLE',None)
            proc=subprocess.Popen(
                ['sh',str(ROOT/'scripts/install.sh'),'--channel','dev','--start-local'],
                env=env,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,text=True)
            try:
                lines=[]; deadline=time.monotonic()+15
                while time.monotonic()<deadline:
                    if select.select([proc.stdout],[],[],.2)[0]:
                        line=proc.stdout.readline()
                        if not line: break
                        lines.append(line)
                        if 'Healthy local cabinet:' in line: break
                    if proc.poll() is not None: break
                self.assertIn('Healthy local cabinet:', ''.join(lines))
                status=proc.stdout.readline().strip()
                self.assertEqual(status,
                    'No harness installed; Herder core, coordination, workflows and pages are ready.')
                profile=json.loads(
                    (home/'local/herder-owner-home/authority/profile.json').read_text())
                self.assertEqual(profile['owner']['kind'],'none')
                # The disposable cabinet exposes the core paths even though no
                # provider executable exists.
                for path in ('/','/workflows','/goals','/mail'):
                    with urllib.request.urlopen(f'http://127.0.0.1:{port}{path}') as response:
                        self.assertEqual(response.status,200)
                for path in ('/api/goal', '/api/mail', '/api/workflow'):
                    request=urllib.request.Request(
                        f'http://127.0.0.1:{port}{path}',data=b'{}',method='POST')
                    with urllib.request.urlopen(request) as response:
                        self.assertEqual(response.status,200)
            finally:
                proc.terminate()
                try: proc.communicate(timeout=5)
                except subprocess.TimeoutExpired: proc.kill();proc.communicate()
