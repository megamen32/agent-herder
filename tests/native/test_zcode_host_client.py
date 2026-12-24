import json
import tempfile
import unittest
from pathlib import Path

import v1_zcode_stand as stand
import zcode_host_client as wire
from zcode_host_fake import ZcodeHost


class Wire(unittest.TestCase):
    def test_values_round_trip(self):
        for value in (None, '', 'Проект', 0, 127, 128, 70000, [1, ['a']], {'a': [1, None]}, True, 'x' * 70000):
            with self.subTest(value=str(value)[:20]):
                raw = wire.encode_value(value)
                self.assertEqual(wire.decode_value(raw), (value, len(raw)))

    def test_request_layout_is_the_official_one(self):
        self.assertEqual(wire.encode_request(1, 'project', 'readTree', []),
                         b'\x01' + bytes(8) + b'\x00\x00\x00\x1b'
                         b'\x04\x04\x06\x64\x06\x01\x01\x07project\x01\x08readTree\x04\x00')

    def test_truncated_and_unknown_values_are_errors(self):
        for raw in (b'', b'\x01', b'\x01\x05ab', b'\x04\x01', b'\x09\x00', b'\x06' + b'\xff' * 9):
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                wire.decode_value(raw)

    def test_outcome_matches_only_its_own_request(self):
        self.assertEqual(wire.outcome(None, 1), (False, None))
        self.assertEqual(wire.outcome(([201, 2], 'other'), 1), (False, None))
        self.assertEqual(wire.outcome(([201, 1], 'mine'), 1), (True, 'mine'))
        with self.assertRaisesRegex(RuntimeError, 'cwd-not-in-roots'):
            wire.outcome(([202, 1], {'code': 'project.cwd-not-in-roots'}), 1)

    def test_only_a_ready_loopback_server_has_a_port(self):
        good = {'state': 'ready', 'host': '127.0.0.1', 'port': 4096}
        self.assertEqual(wire.ready_port(good), 4096)
        for change in ({'state': 'starting'}, {'host': '0.0.0.0'}, {'port': 0}, {'port': True}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                wire.ready_port({**good, **change})


class ProjectSetup(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name)
        self.project = self.home / 'work'

    def evidence(self):
        return json.loads((self.home / 'zcode-v1-project-setup.json').read_text())

    def test_registers_the_project_once_and_proves_it(self):
        with ZcodeHost(self.home, padding=70000) as host:
            record = stand.setup_official_project(self.home, self.project, self.home)
        self.assertEqual([call[:2] for call in host.calls],
                         [('project', 'readTree'), ('project', 'saveProject'), ('project', 'readTree')])
        self.assertEqual(host.calls[1][2], [{'name': 'Herder CI', 'roots': [str(self.project)],
                                             'primaryRoot': str(self.project)}])
        self.assertEqual(record['project_id'], ZcodeHost.project(str(self.project))['id'])
        self.assertEqual(self.evidence()['result'], 'CONFIRMED')
        self.assertTrue(host.pongs)

    def test_registered_root_is_never_saved_again(self):
        with ZcodeHost(self.home, roots=[str(self.project)]) as host:
            with self.assertRaisesRegex(ValueError, 'already registered'):
                stand.setup_official_project(self.home, self.project, self.home)
        self.assertEqual([call[1] for call in host.calls], ['readTree'])
        self.assertEqual(self.evidence()['result'], 'UNKNOWN')

    def test_refused_token_leaves_evidence_without_the_secret(self):
        with ZcodeHost(self.home):
            (self.home / '.zcode/server/run/ingress-token').write_text('wrong-secret')
            with self.assertRaisesRegex(RuntimeError, 'HTTP 401'):
                stand.setup_official_project(self.home, self.project, self.home)
        self.assertNotIn('wrong-secret', json.dumps(self.evidence()))


class OwnerProfile(unittest.TestCase):
    def test_owner_runs_the_rust_adapter_directly(self):
        owner = stand.owner_profile({'node': '/r/node', 'adapters': {'zcode': '/r/herder_zcode_ahap'}},
                                    'zcode-ci-1', '/home', '/home/work')
        self.assertEqual(owner['executable'], '/r/herder_zcode_ahap')
        self.assertNotIn('ahap_script', owner)
        self.assertEqual(owner['ahap_env']['AHAP_ZCODE_CWD'], '/home/work')


if __name__ == '__main__':
    unittest.main()
