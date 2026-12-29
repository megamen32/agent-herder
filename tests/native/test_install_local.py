"""One-command native startup over fake release and local HTTP, never a real harness."""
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

ROOT=Path(__file__).resolve().parents[2]
sys.path.insert(0,str(ROOT/'scripts'))
import release_channel as release


class WindowsLauncherSourceContract(unittest.TestCase):
    """Source-order guard only; actual Windows ACL behavior is tested by the PowerShell fixture."""
    def test_native_owner_metadata_is_created_protected(self):
        source=(ROOT/'scripts/start-local.ps1').read_text()
        writer=source.split('function Write-PrivateJsonOnce',1)[1].split('function ',1)[0]
        self.assertIn('SetAccessRuleProtection($true,$false)',writer)
        self.assertIn('[IO.FileMode]::CreateNew',writer)
        self.assertIn('[IO.FileSystemAclExtensions]::Create',writer)
        self.assertIn('[IO.FileStream]::new',writer)
        self.assertNotIn('[IO.File]::Open(',writer)
        self.assertNotIn('Set-Acl',writer)
        reader=source.split('function Read-SmallJson',1)[1].split('function ',1)[0]
        self.assertIn('AreAccessRulesProtected',reader)
        self.assertIn('IsInherited',reader)

    def test_native_gate_precedes_profile_creation_and_profile_is_revalidated(self):
        source=(ROOT/'scripts/start-local.ps1').read_text()
        body=source.split('function Local-OwnerProfile',1)[1].split('function ',1)[0]
        self.assertLess(body.index('Assert-NativeAuthorityBinding'),body.index('Write-PrivateJsonOnce'))
        self.assertLess(body.index('Read-SmallJson $profilePath'),body.index('Assert-LocalProfileBinding'))
        self.assertIn('--check-windows-authority',source)
        self.assertIn('authority_binding_verified',source)
        self.assertIn('gate_lock_verified',source)

    def test_direct_launcher_rechecks_os_profile_before_side_effects(self):
        source=(ROOT/'scripts/start-local.ps1').read_text()
        main=source.split('function Start-LocalMain',1)[1]
        self.assertLess(main.index('Assert-InstallRootPath $InstallRoot'),main.index('New-PrivateDir'))


@unittest.skipUnless(sys.platform=='linux' and os.uname().machine=='x86_64','Linux package')
class LocalInstall(unittest.TestCase):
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
