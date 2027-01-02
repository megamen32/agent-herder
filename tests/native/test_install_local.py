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


def _fixture(root):
    """Fake release channel below root: stub bootstrap, HTTP server, codex."""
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
import http.server,json,os,pathlib,sys
args=sys.argv; addr=args[args.index('--listen')+1]
pathlib.Path(os.environ['AGENT_HERDER_MESHD_SERVICE_SOCKET']).write_text(json.dumps({key:os.environ.get(key) for key in ('CODEX_HOME','AGENT_HERDER_MESHD_SOCKET','AGENT_HERDER_MESHD_SERVICE_SOCKET','AGENT_HERDER_MESHD_ALLOWED_PEERS','AGENT_HERDER_MAIL_HOME')}))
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
    return home,binary,web,target


@unittest.skipUnless(sys.platform=='linux' and os.uname().machine=='x86_64','Linux package')
class LocalInstall(unittest.TestCase):
    def test_install_start_health_and_preserve_profile(self):
        # Put the disposable authority below the caller's real private HOME,
        # since actual bootstrap correctly rejects /tmp ancestors.
        with tempfile.TemporaryDirectory(prefix='herder-install-fixture-',dir=Path.home()) as tmp:
            root=Path(tmp)
            home,binary,web,target=_fixture(root)
            sock=socket.socket();sock.bind(('127.0.0.1',0));port=sock.getsockname()[1];sock.close()
            receipt=root/'herder-env.json'
            env={**os.environ,'AGENT_HERDER_HOME':str(home),'AGENT_HERDER_RELEASES_URL':f'file://{root}/releases',
                 'AGENT_HERDER_MESHD_SOCKET':'/tmp/mesh.sock',
                 'AGENT_HERDER_MESHD_SERVICE_SOCKET':str(receipt),
                 'AGENT_HERDER_MESHD_ALLOWED_PEERS':'a'*64,
                 'AGENT_HERDER_MAIL_HOME':'b'*64,
                 'AGENT_HERDER_LOCAL_PORT':str(port),'AGENT_HERDER_CODEX_EXECUTABLE':str(root/'fixture-codex'),
                 'HOME':str(root),'XDG_CONFIG_HOME':str(root/'config'),'XDG_RUNTIME_DIR':str(root/'runtime'),
                 'DBUS_SESSION_BUS_ADDRESS':f'unix:path={root}/fixture-bus'}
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
                    self.assertEqual(login,f'For first Codex sign-in: CODEX_HOME={shlex.quote(str(root/".codex"))} codex login')
                    self.assertEqual(shlex.split(login.split('For first Codex sign-in: ',1)[1]),
                                      [f'CODEX_HOME={root}/.codex','codex','login'])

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
            profile=json.loads((home/'local/herder-owner-home/authority/profile.json').read_text())
            self.assertEqual(profile['owner']['code_home'],str(root/'.codex'))
            self.assertFalse(profile['owner']['restrict_cwd'])
            self.assertTrue(profile['owner']['codex_metadata_inventory'])
            self.assertEqual(json.loads(receipt.read_text()), {
                'CODEX_HOME':str(root/'.codex'),
                'AGENT_HERDER_MESHD_SOCKET':'/tmp/mesh.sock',
                'AGENT_HERDER_MESHD_SERVICE_SOCKET':str(receipt),
                'AGENT_HERDER_MESHD_ALLOWED_PEERS':'a'*64,
                'AGENT_HERDER_MAIL_HOME':'b'*64,
            })
            # An unrelated listener must never be treated as our healthy
            # cabinet, restarted, or killed.
            with socket.socket() as other:
                other.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
                other.bind(('127.0.0.1',port));other.listen()
                blocked=subprocess.run(cmd,env=env,capture_output=True,text=True,timeout=10)
                self.assertNotEqual(blocked.returncode,0)
                self.assertNotIn('Healthy local cabinet:',blocked.stdout)
                self.assertEqual(other.getsockname()[1],port)

    def test_install_start_survives_umask_0002(self):
        # A fresh Ubuntu user runs with umask 0002 (user-private group). The
        # installer used to leave every directory it creates group-writable
        # (775), and start-local refused the whole trust chain, so the README
        # command never reached a healthy cabinet without a manual chmod.
        with tempfile.TemporaryDirectory(prefix='herder-install-umask-',dir=Path.home()) as tmp:
            root=Path(tmp)
            home,_,_,_=_fixture(root)
            sock=socket.socket();sock.bind(('127.0.0.1',0));port=sock.getsockname()[1];sock.close()
            env={**os.environ,'AGENT_HERDER_HOME':str(home),'AGENT_HERDER_RELEASES_URL':f'file://{root}/releases',
                 'AGENT_HERDER_MESHD_SOCKET':'/tmp/mesh.sock',
                 'AGENT_HERDER_MESHD_SERVICE_SOCKET':str(root/'herder-env.json'),
                 'AGENT_HERDER_MESHD_ALLOWED_PEERS':'a'*64,
                 'AGENT_HERDER_MAIL_HOME':'b'*64,
                 'AGENT_HERDER_LOCAL_PORT':str(port),'AGENT_HERDER_CODEX_EXECUTABLE':str(root/'fixture-codex'),
                 'HOME':str(root),'XDG_CONFIG_HOME':str(root/'config'),'XDG_RUNTIME_DIR':str(root/'runtime'),
                 'DBUS_SESSION_BUS_ADDRESS':f'unix:path={root}/fixture-bus'}
            cmd=['sh','-c','umask 0002; exec "$0" "$@"',str(ROOT/'scripts/install.sh'),'--channel','dev','--start-local']
            def start():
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
                finally:
                    proc.terminate()
                    try:proc.communicate(timeout=5)
                    except subprocess.TimeoutExpired:proc.kill();proc.communicate()
                return ''.join(lines)
            fresh=start()
            self.assertIn('Healthy local cabinet:',fresh)
            # Whatever the caller's umask, the installer leaves no group write.
            self.assertEqual(os.stat(home).st_mode & 0o022,0)
            self.assertEqual(os.stat(home/'releases').st_mode & 0o022,0)
            # A home left 775 by an older install still starts: start-local
            # tightens its own directories and says so. That covers the
            # directories of the binaries it executes, not home alone.
            release_dir=(home/'current').resolve()
            chain=(home,home/'releases',release_dir)
            for folder in chain:os.chmod(folder,0o775)
            old=start()
            self.assertIn('Healthy local cabinet:',old)
            for folder in chain:
                self.assertIn(f'Removed group write from {folder}.',old)
                self.assertEqual(os.stat(folder).st_mode & 0o020,0)
            # A world-writable chain directory is still refused, naming the
            # exact fix (a foreign-owned one fails the same way with g-w).
            for folder in (home/'releases',home):
                os.chmod(folder,0o777)
                refused=subprocess.run(cmd,env=env,capture_output=True,text=True,timeout=30)
                self.assertNotEqual(refused.returncode,0)
                self.assertNotIn('Healthy local cabinet:',refused.stdout+refused.stderr)
                self.assertIn(f'chmod go-w {shlex.quote(str(folder))}',refused.stdout+refused.stderr)
                os.chmod(folder,0o755)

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
        self.assertIn('not installed', start_local.harness_status('opencode', None))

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

    def test_profile_selection_keeps_core_and_configured_provider_separate(self):
        authority = Path('/local/authority')
        self.assertEqual(
            start_local.local_profile_path(authority, 'none', False),
            authority / 'core-profile.json',
        )
        self.assertEqual(
            start_local.local_profile_path(authority, 'codex', False),
            authority / 'profile.json',
        )
        self.assertEqual(
            start_local.local_profile_path(authority, 'none', True),
            authority / 'profile.json',
        )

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
  self.send_error(404)
server=http.server.HTTPServer(('127.0.0.1',int(addr.split(':')[1])),Handler)
print('herder-http: listening on '+addr,flush=True);server.serve_forever()
""")
            release.pack(binary,web,'dev-no-harness','c'*40,out)
            target=root/'releases/download/dev';target.parent.mkdir(parents=True);target.symlink_to(out)
            sock=socket.socket();sock.bind(('127.0.0.1',0));port=sock.getsockname()[1];sock.close()
            env={**os.environ,'PATH':'/usr/bin:/bin','AGENT_HERDER_HOME':str(home),
                 'AGENT_HERDER_RELEASES_URL':f'file://{root}/releases',
                 'AGENT_HERDER_LOCAL_PORT':str(port),
                 'HOME':str(root),'XDG_CONFIG_HOME':str(root/'config'),'XDG_RUNTIME_DIR':str(root/'runtime'),
                 'DBUS_SESSION_BUS_ADDRESS':f'unix:path={root}/fixture-bus'}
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
                    (home/'local/herder-owner-home/authority/core-profile.json').read_text())
                self.assertEqual(profile['owner']['kind'],'none')
            finally:
                proc.terminate()
                try: proc.communicate(timeout=5)
                except subprocess.TimeoutExpired: proc.kill();proc.communicate()

    def test_later_harness_gets_its_own_profile_on_existing_authority(self):
        with tempfile.TemporaryDirectory(prefix='herder-profile-transition-', dir=Path.home()) as tmp:
            root = Path(tmp)
            home, _, _, _ = _fixture(root)
            bundle = root
            previous_umask = os.umask(0o077)
            try:
                home.mkdir(mode=0o700)
                local = home / 'local'
                local.mkdir(mode=0o700)
                (bundle / 'bin' / 'ahap-owner-bootstrap').chmod(0o700)
                with patch.dict(os.environ, {'AGENT_HERDER_HARNESS': 'none'}, clear=False):
                    core_profile, _ = start_local.setup(bundle, local)
                self.assertEqual(core_profile.name, 'core-profile.json')
                core_bytes = core_profile.read_bytes()
                core = json.loads(core_bytes)
                authority = core_profile.parent
                state_before = {
                    name: (authority / name).read_bytes()
                    for name in ('seed.json', 'state.db', 'gate')
                }

                with patch.dict(os.environ, {
                    'AGENT_HERDER_HARNESS': 'codex',
                    'AGENT_HERDER_HARNESS_EXECUTABLE': str(root / 'fixture-codex'),
                }, clear=False):
                    provider_profile, _ = start_local.setup(bundle, local)

                self.assertEqual(provider_profile, authority / 'profile.json')
                self.assertEqual(core_profile.read_bytes(), core_bytes)
                provider = json.loads(provider_profile.read_text())
                self.assertEqual(provider['owner']['kind'], 'codex')
                self.assertEqual(
                    Path(provider['owner']['executable']).resolve(),
                    (root / 'fixture-codex').resolve(),
                )
                for key in ('database', 'gate', 'generation'):
                    self.assertEqual(provider[key], core[key])
                self.assertEqual(
                    state_before,
                    {name: (authority / name).read_bytes() for name in state_before},
                )

                provider_bytes = provider_profile.read_bytes()
                with patch.dict(os.environ, {'AGENT_HERDER_HARNESS': 'none'}, clear=False):
                    existing_profile, _ = start_local.setup(bundle, local)
                self.assertEqual(existing_profile, provider_profile)
                self.assertEqual(provider_profile.read_bytes(), provider_bytes)

                legacy_local = home / 'legacy-local'
                legacy_local.mkdir(mode=0o700)
                with patch.dict(os.environ, {'AGENT_HERDER_HARNESS': 'none'}, clear=False):
                    legacy_core_profile, _ = start_local.setup(bundle, legacy_local)
                legacy_authority = legacy_core_profile.parent
                legacy_core = json.loads(legacy_core_profile.read_text())
                legacy_state = {
                    name: (legacy_authority / name).read_bytes()
                    for name in ('seed.json', 'state.db', 'gate')
                }
                legacy_provider_path = legacy_authority / 'profile.json'
                os.replace(legacy_core_profile, legacy_provider_path)
                legacy_core_bytes = legacy_provider_path.read_bytes()

                with patch.dict(os.environ, {
                    'AGENT_HERDER_HARNESS': 'codex',
                    'AGENT_HERDER_HARNESS_EXECUTABLE': str(root / 'fixture-codex'),
                }, clear=False):
                    migrated_provider, _ = start_local.setup(bundle, legacy_local)

                self.assertEqual(migrated_provider, legacy_provider_path)
                self.assertEqual(
                    (legacy_authority / 'core-profile.json').read_bytes(),
                    legacy_core_bytes,
                )
                migrated = json.loads(migrated_provider.read_text())
                self.assertEqual(migrated['owner']['kind'], 'codex')
                for key in ('database', 'gate', 'generation'):
                    self.assertEqual(migrated[key], legacy_core[key])
                self.assertEqual(
                    legacy_state,
                    {name: (legacy_authority / name).read_bytes() for name in legacy_state},
                )
            finally:
                os.umask(previous_umask)
