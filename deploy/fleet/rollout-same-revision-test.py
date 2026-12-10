import importlib.util
import pathlib
import unittest
import tempfile
import json
import hashlib
import os
from unittest import mock
from types import SimpleNamespace

path = pathlib.Path(__file__).with_name('rollout-rust-http.py')
spec = importlib.util.spec_from_file_location('rollout_same_revision', path)
rollout = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rollout)


class SameRevisionValidation(unittest.TestCase):
    def test_requires_explicit_cas_and_operation_id(self):
        args = SimpleNamespace(sha='a' * 40, previous_sha='a' * 40,
                               operation_id='../unsafe', expected_config_sha256=None,
                               expected_dropin_sha256=None, expected_link_sha256=None,
                               expected_binary_sha256=None, expected_invocation=None,
                               rollback=False)
        with self.assertRaisesRegex(ValueError, 'same_revision_guard_invalid'):
            rollout.validate_same_revision(args)

    def test_rejects_other_revision_and_rollback(self):
        args = SimpleNamespace(sha='a' * 40, previous_sha='b' * 40,
                               operation_id='safe', expected_config_sha256='a' * 64,
                               expected_dropin_sha256='a' * 64, expected_link_sha256='a' * 64,
                               expected_binary_sha256='a' * 64, expected_invocation='abc',
                               rollback=False)
        with self.assertRaisesRegex(ValueError, 'same_revision_guard_invalid'):
            rollout.validate_same_revision(args)

    def test_rejects_emergency_override(self):
        args = SimpleNamespace(sha='a' * 40, previous_sha='a' * 40, rollback=False,
                               operation_id='safe', expected_config_sha256='a' * 64,
                               expected_dropin_sha256='a' * 64, expected_link_sha256='a' * 64,
                               expected_binary_sha256='a' * 64, expected_invocation='a' * 32)
        with mock.patch.dict(os.environ, {rollout.main_guard.EMERGENCY_ENV: 'override'}):
            with self.assertRaisesRegex(ValueError, 'same_revision_emergency_forbidden'):
                rollout.validate_same_revision(args)


class SameRevisionTransaction(unittest.TestCase):
    def check_cleanup_refuses_new_owner(self, lost_lease, before_restart=False):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            sha = 'a' * 40
            release = root / 'releases' / sha
            release.mkdir(parents=True)
            binary = release / 'herder-http'
            binary.write_bytes(b'binary')
            binary_hash = rollout.digest(binary)
            (release / 'rust-runtime.json').write_text(json.dumps({'runtime': 'rust-http', 'source_sha': sha,
                                                                  'binary_sha256': binary_hash, 'catalog': 'flat'}))
            config, dropin, current = root / 'node-config.json', root / 'runtime.conf', root / 'current'
            current.symlink_to(release)
            config.write_text(json.dumps({'sourceSha': sha, 'runtime': 'rust-http', 'unit': 'test.service',
                                          'binary': str(binary), 'binarySha256': binary_hash, 'port': 1234}))
            dropin.write_bytes(rollout.render_service_command(binary, 1234, ['/old'], pathlib.Path('/web'),
                                                               'http://localhost', pathlib.Path('/auth')))
            before = (config.read_bytes(), dropin.read_bytes(), os.readlink(current).encode())
            hashes = [rollout.bytes_digest(value) for value in before]
            generation = [1, '1' * 32]
            args = SimpleNamespace(sha=sha, previous_sha=sha, rollback=False, operation_id='failure',
                                   expected_config_sha256=hashes[0], expected_dropin_sha256=hashes[1],
                                   expected_link_sha256=hashes[2], expected_binary_sha256=binary_hash,
                                   expected_invocation=generation[1], fleet_dir=root, unit='test.service',
                                   restore_config=False, owner_profiles=['/new'], public_origin='http://localhost',
                                   auth_config=pathlib.Path('/auth'), port=1234, web_root=pathlib.Path('/web'),
                                   restart_cmd='restart')
            failed = [False]
            def renew(action):
                self.assertEqual(action, 'renew')
                if failed[0] and lost_lease:
                    raise RuntimeError('lease lost')
            lease = SimpleNamespace(assert_healthy=lambda: None, _call=renew)
            calls = []
            def run(command, **kwargs):
                calls.append(command)
                if before_restart and command == ['systemctl', '--user', 'daemon-reload']:
                    generation[:] = [2, '2' * 32]
                if command == ['restart']:
                    failed[0] = True
                    if not lost_lease:
                        generation[:] = [2, '2' * 32]
                    raise RuntimeError('restart failed')
            state = {'config': config, 'dropin': dropin, 'current': current}
            with mock.patch.object(rollout, 'paths', return_value=state), \
                 mock.patch.object(rollout, 'active_generation', side_effect=lambda *a: tuple(generation)), \
                 mock.patch.object(rollout, 'process_digest', return_value=binary_hash), \
                 mock.patch.object(rollout.subprocess, 'run', side_effect=run):
                with self.assertRaisesRegex(RuntimeError, 'same_revision_cleanup_incomplete'):
                    rollout.same_revision(args, lease)
            self.assertEqual(calls.count(['restart']), 0 if before_restart else 1)
            self.assertIn(b'/new', dropin.read_bytes())
            receipt = json.loads((root / 'rollback/config-failure/cleanup-receipt.json').read_text())
            self.assertEqual(receipt['state'], 'cleanup_incomplete')
            self.assertEqual(receipt['observedHashes'], [rollout.bytes_digest(value) for value in
                             (config.read_bytes(), dropin.read_bytes(), os.readlink(current).encode())])

    def test_cleanup_fails_closed_when_lease_lost(self):
        self.check_cleanup_refuses_new_owner(True)

    def test_cleanup_fails_closed_when_generation_changed(self):
        self.check_cleanup_refuses_new_owner(False)

    def test_restart_fails_closed_when_generation_changed(self):
        self.check_cleanup_refuses_new_owner(False, before_restart=True)

    def test_apply_restore_and_restart_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            sha = 'a' * 40
            release = root / 'releases' / sha
            release.mkdir(parents=True)
            binary = release / 'herder-http'
            binary.write_bytes(b'binary')
            binary_hash = rollout.digest(binary)
            (release / 'rust-runtime.json').write_text(json.dumps({'runtime': 'rust-http', 'source_sha': sha,
                                                                  'binary_sha256': binary_hash, 'catalog': 'flat'}))
            config = root / 'node-config.json'
            dropin = root / 'runtime.conf'
            current = root / 'current'
            current.symlink_to(release)
            config.write_text(json.dumps({'sourceSha': sha, 'runtime': 'rust-http', 'unit': 'test.service',
                                          'binary': str(binary), 'binarySha256': binary_hash, 'port': 1234}))
            dropin.write_bytes(rollout.render_service_command(binary, 1234, ['/old'], pathlib.Path('/web'),
                                                               'http://localhost', pathlib.Path('/auth')))
            original = (config.read_bytes(), dropin.read_bytes(), os.readlink(current).encode())
            hashes = lambda values: [hashlib.sha256(value).hexdigest() for value in values]
            generation = [1, '1' * 32]
            args = SimpleNamespace(sha=sha, previous_sha=sha, rollback=False, operation_id='test',
                                   expected_config_sha256=hashes(original)[0], expected_dropin_sha256=hashes(original)[1],
                                   expected_link_sha256=hashes(original)[2], expected_binary_sha256=binary_hash,
                                   expected_invocation=generation[1], fleet_dir=root, unit='test.service',
                                   restore_config=False, owner_profiles=['/new'], public_origin='http://localhost',
                                   auth_config=pathlib.Path('/auth'), port=1234, web_root=pathlib.Path('/web'),
                                   restart_cmd='restart')
            lease = SimpleNamespace(assert_healthy=lambda: None, _call=lambda action: None)
            def run(command, **kwargs):
                if command == ['restart']:
                    generation[0] += 1
                    generation[1] = format(generation[0], '032x')
            state = {'config': config, 'dropin': dropin, 'current': current}
            with mock.patch.object(rollout, 'paths', return_value=state), \
                 mock.patch.object(rollout, 'active_generation', side_effect=lambda *a: tuple(generation)), \
                 mock.patch.object(rollout, 'process_digest', return_value=binary_hash), \
                 mock.patch.object(rollout, 'mcp_ready', return_value=True), \
                 mock.patch.object(rollout.subprocess, 'run', side_effect=run):
                result = rollout.same_revision(args, lease)
                self.assertEqual(result['state'], 'completed')
                self.assertIn(b'/new', dropin.read_bytes())
                args.restore_config = True
                args.expected_config_sha256, args.expected_dropin_sha256, args.expected_link_sha256 = result['afterHashes']
                args.expected_invocation = generation[1]
                restored = rollout.same_revision(args, lease)
                self.assertEqual(restored['state'], 'restored')
                self.assertEqual((config.read_bytes(), dropin.read_bytes(), os.readlink(current).encode()), original)
                args.restore_config = False
                args.operation_id = 'failure'
                args.expected_config_sha256, args.expected_dropin_sha256, args.expected_link_sha256 = hashes(original)
                args.expected_invocation = generation[1]
                calls = [0]
                def fail_once(command, **kwargs):
                    if command == ['restart']:
                        calls[0] += 1
                        if calls[0] == 1:
                            raise RuntimeError('restart failed')
                    run(command, **kwargs)
                with mock.patch.object(rollout.subprocess, 'run', side_effect=fail_once):
                    with self.assertRaisesRegex(RuntimeError, 'restart failed'):
                        rollout.same_revision(args, lease)
                self.assertEqual(calls[0], 2)
                self.assertEqual((config.read_bytes(), dropin.read_bytes(), os.readlink(current).encode()), original)
                args.operation_id = 'cas'
                args.expected_invocation = 'f' * 32
                with self.assertRaisesRegex(ValueError, 'same_revision_cas_changed'):
                    rollout.same_revision(args, lease)
                self.assertFalse((root / 'rollback' / 'config-cas').exists())


if __name__ == '__main__':
    unittest.main()
