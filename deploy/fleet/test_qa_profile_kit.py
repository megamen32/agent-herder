import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).with_name('qa_profile_kit.py')
BOOTSTRAP = Path(os.environ.get('QA_BOOTSTRAP', 'crates/herder/target/debug/ahap-owner-bootstrap')).resolve()


class KitTest(unittest.TestCase):
    def setUp(self):
        base = Path(os.environ.get('QA_TEST_PARENT', Path.home() / '.local/state'))
        base.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.tmp = tempfile.TemporaryDirectory(prefix='herder-kit-test-', dir=base)
        self.parent = Path(self.tmp.name)
        self.sentinel = self.parent / 'existing'
        self.sentinel.write_bytes(b'unchanged')

    def tearDown(self):
        self.tmp.cleanup()

    def call(self, *args, ok=True):
        p = subprocess.run(['python3', str(SCRIPT), *map(str, args)], text=True, capture_output=True)
        self.assertEqual(p.returncode == 0, ok, p.stderr)
        return json.loads(p.stdout) if ok else p.stderr

    def test_create_and_cleanup(self):
        result = self.call('create', '--bootstrap', BOOTSTRAP, '--principal', 'qa-owner', '--parent', self.parent)
        root = Path(result['root'])
        profiles = [Path(p) for p in result['profiles']]
        a, b = [json.loads(p.read_text()) for p in profiles]
        self.assertEqual([a['owner']['principal'], b['owner']['principal']], ['qa-owner'] * 2)
        self.assertNotEqual(a['owner']['instance'], b['owner']['instance'])
        for profile in (a, b):
            owner = profile['owner']
            self.assertTrue(owner['restrict_cwd'])
            self.assertEqual(owner['cwd'], owner['code_home'])
            self.assertTrue(Path(owner['cwd']).is_relative_to(root))
            self.assertEqual(Path(owner['cwd']).stat().st_mode & 0o777, 0o700)
            self.assertTrue(Path(profile['database']).is_file())
        self.assertNotIn('ahap_base_url', a['owner'])
        self.assertTrue(Path(a['owner']['ahap_env']['AHAP_CODEX_BIN']).is_file())
        self.assertTrue(Path(a['owner']['ahap_env']['CODEX_HOME'], 'config.toml').is_file())
        self.assertTrue(Path(b['owner']['ahap_script']).is_file())
        self.assertTrue(b['owner']['ahap_base_url'].startswith('http://127.0.0.1:'))
        for command, env in [([a['owner']['executable']], dict(os.environ, CODEX_HOME=a['owner']['ahap_env']['CODEX_HOME'])), ([b['owner']['executable'], b['owner']['ahap_script']], os.environ.copy())]:
            p = subprocess.run(command, input='{"id":1,"method":"initialize","params":{}}\n', text=True, capture_output=True, env=env, check=True)
            self.assertEqual(json.loads(p.stdout)['id'], 1)
        config = self.parent / 'node.json'
        config.write_text(json.dumps({'local_node_id':'local','nodes':[{'id':'local','endpoint':'local','authority':{'principal':'qa-owner','secret_ref':None},'instances':[]}]}))
        binary = os.environ.get('QA_HERDER_BINARY')
        if binary:
            env = os.environ.copy()
            env.pop('HERDER_PROCESS_CONFIG', None)
            request = {'jsonrpc':'2.0','id':1,'method':'initialize','params':{'protocolVersion':'2025-03-26','capabilities':{},'clientInfo':{'name':'qa','version':'1'}}}
            p = subprocess.run([binary, '--trusted-owner-profile', str(profiles[0]), '--trusted-owner-profile', str(profiles[1])], input=json.dumps(request)+'\n', text=True, capture_output=True, env=env, timeout=30)
            self.assertEqual(p.returncode, 0, p.stderr)
            self.assertIn('result', json.loads(p.stdout.splitlines()[0]))
            b['owner']['principal'] = 'different-owner'
            profiles[1].write_text(json.dumps(b))
            p = subprocess.run([binary, '--trusted-owner-profile', str(profiles[0]), '--trusted-owner-profile', str(profiles[1])], input='', text=True, capture_output=True, env=env, timeout=30)
            self.assertNotEqual(p.returncode, 0)
            self.assertIn('one principal', p.stderr)
            b['owner']['principal'] = 'qa-owner'
            profiles[1].write_text(json.dumps(b))
        config.write_text(json.dumps({'profiles': [str(profiles[0])]}))
        self.call('cleanup', '--manifest', result['manifest'], '--detached-proof', 'detached', '--active-config', config, ok=False)
        self.assertTrue(root.exists())
        config.write_text('{}')
        link = root / 'outside-link'
        link.symlink_to(self.sentinel)
        self.call('cleanup', '--manifest', result['manifest'], '--detached-proof', 'detached', '--active-config', config, ok=False)
        link.unlink()
        self.call('cleanup', '--manifest', result['manifest'], '--detached-proof', 'unknown', '--active-config', config, ok=False)
        config.write_text('{}')
        self.call('cleanup', '--manifest', result['manifest'], '--detached-proof', 'detached', '--active-config', config)
        self.assertFalse(root.exists())
        self.assertEqual(self.sentinel.read_bytes(), b'unchanged')

    def test_reject_unsafe(self):
        common = ['create', '--bootstrap', BOOTSTRAP, '--principal', 'qa-owner', '--parent']
        self.call(*common, '/tmp', ok=False)
        link = self.parent / 'link'
        link.symlink_to(self.parent, target_is_directory=True)
        self.call(*common, link, ok=False)
        unsafe = self.parent / 'unsafe'
        unsafe.mkdir(mode=0o777)
        unsafe.chmod(0o777)
        self.call(*common, unsafe, ok=False)
        self.call('create', '--bootstrap', BOOTSTRAP, '--principal', 'bad principal', '--parent', self.parent, ok=False)


if __name__ == '__main__':
    unittest.main()
