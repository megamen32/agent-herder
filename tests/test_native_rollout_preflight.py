import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from types import SimpleNamespace
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location('rollout_native_preflight', ROOT / 'deploy/fleet/rollout-candidate.py')
rollout = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(rollout)


class NativeRolloutPreflightTests(unittest.TestCase):
    def test_owner_matching_archive_reaches_rollout(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sha = 'a' * 40
            candidate = root / 'releases' / sha
            (candidate / 'dist').mkdir(parents=True)
            (candidate / 'dist/index.js').write_text('tested')
            archive_path = root / 'release.tar'
            rollout.pack_release(candidate, archive_path)
            (root / 'node-config.json').write_text('{}')
            args = SimpleNamespace(authority_stdio=False, kind='owner', catalog=tmp,
                                   release_proof='/fixture-proof', unit='fixture.service',
                                   sha=sha, archive=str(archive_path), drop_in=str(root / 'dropin'))
            gate = Mock()
            lease = Mock()
            lease.__enter__ = Mock(return_value=gate)
            lease.__exit__ = Mock(return_value=False)
            with (patch.object(rollout, 'ReleaseGate', return_value=lease),
                  patch.object(rollout, '_leased_node_side_owner', return_value=0) as mutate):
                self.assertEqual(rollout.node_side(args), 0)
                mutate.assert_called_once_with(args, gate)
                gate.check.assert_called()

    def test_controller_reaches_authorized_remote(self):
        with tempfile.TemporaryDirectory() as tmp:
            catalog = Path(tmp)
            sha = 'a' * 40
            release = catalog / 'releases' / sha
            release.mkdir(parents=True)
            (release / 'build-manifest.json').write_text(json.dumps({
                'sourceSha': sha, 'bundleFingerprint': 'bundle',
                'payloadFingerprint': rollout.release_rules.payload_fingerprint({}), 'payloadFiles': 0,
            }))
            node = {'id': 'server-44', 'kind': 'fleet', 'address': 'example', 'restartCmd': 'restart',
                    'sshUser': 'fixture', 'fleetDir': '/fixture', 'unit': 'fixture.service', 'hostId': 'server-44',
                    'pythonBin': 'python3', 'webPort': 1234, 'stateDir': '/fixture/state'}
            gate = Mock()
            lease = Mock()
            lease.__enter__ = Mock(return_value=gate)
            lease.__exit__ = Mock(return_value=False)
            def pack(_, path):
                path.write_bytes(b'fixture')
                return path
            def run(command, **kwargs):
                if command[0] == 'ssh':
                    return subprocess.CompletedProcess(command, 0, stdout='/tmp/herder-release.ABC12345\n')
                return subprocess.CompletedProcess(command, 0)
            argv = ['rollout', '--sha', sha, '--catalog', str(catalog), '--node', 'server-44',
                    '--deployment-config', '/unused', '--release-proof', '/unused']
            with (patch.object(sys, 'argv', argv), patch.object(rollout, 'load_nodes', return_value={}),
                  patch.object(rollout, 'node_spec', return_value=node), patch.object(rollout, 'validate_node', return_value=node),
                  patch.object(rollout, 'descriptor_digest', return_value='descriptor'),
                  patch.object(rollout, 'remote_live_sha', return_value='b' * 40),
                  patch.object(rollout, 'pack_release', side_effect=pack),
                  patch.object(rollout, 'verify_descriptor', return_value=node),
                  patch.object(rollout, 'deployment_target', return_value={}),
                  patch.object(rollout, 'ReleaseGate', return_value=lease),
                  patch.object(rollout, 'verify_remote_python'),
                  patch.object(rollout.subprocess, 'run', side_effect=run),
                  patch.object(rollout, 'finish_staged_rollout', return_value=0) as finish):
                self.assertEqual(rollout.main(), 0)
                gate.check.assert_called()
                command = finish.call_args.args[0]
                self.assertIn('--authority-stdio', command[-1])
                self.assertIs(finish.call_args.args[1], gate)

    def test_owner_rejects_archive_other_than_tested_candidate(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            candidate = root / 'releases' / ('a' * 40)
            (candidate / 'dist').mkdir(parents=True)
            (candidate / 'dist/index.js').write_text('tested')
            archive_path = root / 'unrelated.tar'
            archive_path.write_bytes(b'other bytes')
            args = SimpleNamespace(authority_stdio=False, kind='owner', catalog=tmp,
                                   release_proof='/fixture-proof', unit='fixture.service',
                                   sha='a' * 40, archive=str(archive_path), drop_in='/fixture/dropin')
            lease = Mock()
            lease.__enter__ = Mock(return_value=Mock())
            lease.__exit__ = Mock(return_value=False)
            with (patch.object(rollout, 'ReleaseGate', return_value=lease),
                  patch.object(rollout, '_leased_node_side_owner') as mutate):
                with self.assertRaisesRegex(RuntimeError, 'archive differs'):
                    rollout.node_side(args)
                mutate.assert_not_called()

    def test_owner_rollout_does_not_mutate_after_lease_failure(self):
        gate = Mock()
        lease = Mock()
        lease.__enter__ = Mock(return_value=gate)
        lease.__exit__ = Mock(return_value=False)
        args = SimpleNamespace(authority_stdio=False, kind='owner', catalog='/fixture',
                               release_proof='/fixture-proof', unit='fixture.service',
                               sha='a' * 40, archive='/fixture/archive', drop_in='/fixture/dropin')
        with (patch.object(rollout, 'ReleaseGate', return_value=lease),
              patch.object(Path, 'read_bytes', return_value=b'{}'),
              patch.object(gate, 'check', side_effect=RuntimeError('lease expired')),
              patch.object(rollout, '_leased_node_side_owner', return_value=0) as mutate):
            with self.assertRaisesRegex(RuntimeError, 'lease expired'):
                rollout.node_side(args)
            mutate.assert_not_called()

    def test_direct_fleet_rollout_is_refused_without_controller(self):
        gate = Mock()
        lease = Mock()
        lease.__enter__ = Mock(return_value=gate)
        lease.__exit__ = Mock(return_value=False)
        args = SimpleNamespace(authority_stdio=False, kind='fleet', fleet_dir='/fixture',
                               release_proof='/fixture-proof', unit='fixture.service',
                               sha='a' * 40, archive='/fixture/archive')
        with (patch.object(rollout, 'ReleaseGate', return_value=lease),
              patch.object(rollout, '_leased_node_side_fleet') as mutate):
            with self.assertRaisesRegex(RuntimeError, 'candidate preflight'):
                rollout.node_side(args)
            mutate.assert_not_called()

    def test_controller_does_not_stage_remote_after_lease_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            catalog = Path(tmp)
            release = catalog / 'releases' / ('a' * 40)
            release.mkdir(parents=True)
            (release / 'build-manifest.json').write_text(json.dumps({
                'sourceSha': 'a' * 40, 'bundleFingerprint': 'bundle',
                'payloadFingerprint': rollout.release_rules.payload_fingerprint({}), 'payloadFiles': 0,
            }))
            node = {'id': 'server-44', 'kind': 'fleet', 'address': 'example', 'restartCmd': 'restart',
                    'sshUser': 'fixture', 'fleetDir': '/fixture', 'unit': 'fixture.service', 'hostId': 'server-44'}
            gate = Mock()
            lease = Mock()
            lease.__enter__ = Mock(return_value=gate)
            lease.__exit__ = Mock(return_value=False)
            def pack(_, path):
                path.write_bytes(b'fixture')
                return path
            argv = ['rollout', '--sha', 'a' * 40, '--catalog', str(catalog), '--node', 'server-44',
                    '--deployment-config', '/unused', '--release-proof', '/unused']
            with (patch.object(sys, 'argv', argv), patch.object(rollout, 'load_nodes', return_value={}),
                  patch.object(rollout, 'node_spec', return_value=node), patch.object(rollout, 'validate_node', return_value=node),
                  patch.object(rollout, 'descriptor_digest', return_value='descriptor'),
                  patch.object(rollout, 'remote_live_sha', return_value='b' * 40),
                  patch.object(rollout, 'pack_release', side_effect=pack),
                  patch.object(rollout, 'verify_descriptor', return_value=node),
                  patch.object(rollout, 'deployment_target', return_value={}),
                  patch.object(rollout, 'ReleaseGate', return_value=lease),
                  patch.object(gate, 'check', side_effect=RuntimeError('failed')),
                  patch.object(rollout, 'verify_remote_python') as remote):
                with self.assertRaisesRegex(RuntimeError, 'failed'):
                    rollout.main()
                remote.assert_not_called()

if __name__ == '__main__': unittest.main()
