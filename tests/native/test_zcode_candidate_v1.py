"""Synthetic coverage of the native candidate gate; never starts a provider."""
import base64
import contextlib
import copy
import hashlib
import io
import os
import json
from pathlib import Path
import sys
import tempfile
import unittest
from types import SimpleNamespace
from unittest.mock import Mock, patch

import candidate_release_gate as gate
import zcode_candidate_v1 as native

SOURCE = 'a' * 40
MANIFEST = 'b' * 64
RUNTIME = 'c' * 64


def report(manifest=MANIFEST):
    tag = 'd' * 32
    session = 'session:fixture'
    first, second = 'HERDER_ZCODE_FIRST_' + tag, 'HERDER_ZCODE_SECOND_' + tag
    key = 'zcode-v1-create-' + tag
    prompt = {'effect': 'confirmed', 'native_receipt_id': 'msg:one'}
    outcome = {'outcome': 'confirmed', 'native_receipt_id': 'msg:two'}
    messages = {'structuredContent': {'page': {'messages': [
        {'role': 'user', 'text': first}, {'role': 'assistant', 'text': 'HERDER_TEST_MODEL_OK'},
        {'role': 'user', 'text': second}, {'role': 'assistant', 'text': 'HERDER_TEST_MODEL_OK'},
    ]}}}
    return {'status': 'PASS', 'evidence': {
        'phase': 'complete', 'result': 'PASS', 'manifest_sha256': manifest,
        'instance': 'zcode-ci-' + tag, 'session_ref': session,
        'create_key': key, 'first_marker': first, 'second_marker': second,
        'second_key': 'zcode-v1-second-' + tag,
        'create_response': {'resultType': 'task', 'taskId': 'task:first'},
        'create_task_id': 'task:first',
        'create_task': {'status': 'completed', 'result': {'structuredContent': {
            'create': {'effect': 'confirmed', 'session_ref': session}, 'prompt': prompt}}},
        'prompt_receipt': prompt,
        'second_response': {'resultType': 'task', 'taskId': 'task:second'},
        'second_task': {'status': 'completed', 'result': {'structuredContent': outcome}},
        'second_outcome': outcome,
        'messages': messages, 'reopen': copy.deepcopy(messages), 'no_resend': True,
        'model_before': {'requests': 0}, 'model_after': {'requests': 2},
        'export': {'structuredContent': {'complete': True, 'bytes_base64':
            base64.b64encode(json.dumps(messages).encode()).decode()}},
        'search': {'structuredContent': {'complete': True, 'hits': [{'session_ref': session}]}},
        'discover': {'structuredContent': {'projects': [
            {'project_ref': '/herder-owner-home/work', 'source': 'authorized_native_session'}]}},
        'archive_attempted': True, 'archive_key': key + '-archive',
        'archive': {'isError': False, 'structuredContent': {
            'effect': 'confirmed', 'archived': True, 'session_ref': session}},
    }}


class NativeProof(unittest.TestCase):
    def test_valid_rust_stand_evidence_is_candidate_lane_only(self):
        proof = native.validate_native_report(report(), MANIFEST)
        self.assertEqual(proof['scope'], 'v1-zcode-native-candidate-only')
        self.assertEqual(proof['model_requests'], 2)
        self.assertEqual(proof['session_ref'], 'session:fixture')

    def test_reject_incomplete_or_cross_artifact_evidence(self):
        for field, wrong in (
            ('phase', 'before_archive'), ('result', 'PARTIAL'), ('manifest_sha256', 'e'*64),
            ('session_ref', 'session:other'), ('no_resend', False), ('model_after', {'requests': 1}),
            ('archive_attempted', False), ('archive_key', 'other'), ('archive', {}),
            ('search', {'structuredContent': {'complete': False, 'hits': []}}), ('discover', {}),
            ('export', {'structuredContent': {'complete': True, 'bytes_base64': '!'}}),
            ('create_task', {'status': 'working'}), ('second_task', {'status': 'failed'}),
            ('prompt_receipt', {'effect': 'confirmed', 'native_receipt_id': 'different'}),
            ('messages', {}), ('reopen', {}), ('second_response', {'taskId': 'task:first'}),
        ):
            with self.subTest(field=field):
                value = report()
                value['evidence'][field] = wrong
                with self.assertRaises(ValueError):
                    native.validate_native_report(value, MANIFEST)

    def test_replay_duplicate_user_or_receipt_never_passes(self):
        value = report()
        rows = value['evidence']['messages']['structuredContent']['page']['messages']
        rows.append(dict(rows[0]))
        with self.assertRaises(ValueError):
            native.validate_native_report(value, MANIFEST)
        value = report()
        value['evidence']['second_outcome']['native_receipt_id'] = 'msg:one'
        with self.assertRaises(ValueError):
            native.validate_native_report(value, MANIFEST)

    def test_preflight_or_ambiguous_stdout_never_passes(self):
        success = json.dumps(report())
        preflight = json.dumps({'models': {}, 'projects': {}})
        self.assertEqual(native.parse_native_stdout(preflight + '\n' + success), report())
        for text in ('', json.dumps({'status': 'PREFLIGHT_ONLY'}), success + '\n' + success,
                     success + '\n' + preflight, 'not-json\n' + success):
            with self.subTest(text=text[:30]), self.assertRaises(ValueError):
                native.parse_native_stdout(text)


class NativeGate(unittest.TestCase):
    def test_candidate_only_success_no_legacy_runner(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            config, receipt = root / 'config.json', root / 'receipt.json'
            parsed = {'manifest_sha256': MANIFEST, 'zcode_runtime_sha256': RUNTIME}
            config.write_text(json.dumps(parsed))
            value = report()
            with patch.object(sys, 'argv', ['gate', '--zcode-native-v1', str(config), SOURCE, str(receipt)]), \
                    patch.object(native, 'run_native_candidate', return_value={
                        'source_sha': SOURCE, 'artifact_sha256': MANIFEST, 'runtime_sha256': RUNTIME,
                        'scope': 'v1-zcode-native-candidate-only', 'status': 'PASS', 'report': value,
                    }) as runner, patch.object(gate, 'run_zcode_candidate') as legacy:
                self.assertEqual(gate.main(), 0)
                runner.assert_called_once_with(parsed, SOURCE)
                legacy.assert_not_called()
            output = json.loads(receipt.read_text())
            self.assertEqual(output['zcode_candidate'], 'PASS')
            self.assertEqual(output['cli_candidate'], 'INCOMPLETE')
            self.assertEqual(output['release'], 'INCOMPLETE')

    def test_failed_native_runner_invalidates_stale_success_no_replay(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            config, receipt = root / 'config.json', root / 'receipt.json'
            config.write_text('{}')
            receipt.write_text('{"cli_candidate":"PASS","release":"PASS"}')
            with patch.object(sys, 'argv', ['gate', '--zcode-native-v1', str(config), SOURCE, str(receipt)]), \
                    patch.object(native, 'run_native_candidate', side_effect=RuntimeError('unknown')) as runner, \
                    patch.object(gate, 'run_zcode_candidate') as legacy:
                self.assertNotEqual(gate.main(), 0)
                self.assertEqual(runner.call_count, 1)
                legacy.assert_not_called()
            output = json.loads(receipt.read_text())
            self.assertEqual(output['cli_candidate'], 'INCOMPLETE')
            self.assertEqual(output['release'], 'INCOMPLETE')

    def test_native_layout_never_dispatches_legacy_aggregate(self):
        for mixed in (False, True):
            with self.subTest(mixed=mixed), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                (root / 'manifest.json').write_text('{"source_commit":"synthetic"}')
                if mixed:
                    (root / 'build-manifest.json').write_text('{}')
                    (root / 'fixture').mkdir()
                    (root / 'fixture/herder_native_stdio').write_bytes(b'fixture')
                receipt = root / 'receipt.json'
                with patch.object(sys, 'argv', ['gate', str(root), SOURCE, '/codex', '/opencode', str(receipt)]), \
                        patch.object(gate.subprocess, 'run') as child:
                    with self.assertRaisesRegex(ValueError, 'native'):
                        gate.main()
                    child.assert_not_called()
                self.assertEqual(json.loads(receipt.read_text())['release'], 'INCOMPLETE')


def native_artifacts(root):
    from zcode_candidate_local import REQUIRED_RUNTIME, runtime_identity
    fixture = root / 'artifact' / 'fixture'
    fixture.mkdir(parents=True)
    root = fixture.parent
    binaries = {'core': fixture / 'herder_native_stdio', 'zcode': fixture / 'herder_zcode_ahap',
                'node': fixture / 'node', 'bootstrap': fixture / 'ahap-owner-bootstrap'}
    def digest(path):
        return hashlib.sha256(path.read_bytes()).hexdigest()
    for key, path in binaries.items():
        path.write_bytes(b'\x7fELF' + key.encode())
        path.chmod(0o500)
    manifest = root / 'manifest.json'
    data = {'artifact_root': str(root), 'source_commit': SOURCE, 'source_sha': SOURCE,
            'core': str(binaries['core']), 'bootstrap': str(binaries['bootstrap']), 'node': str(binaries['node']),
            'adapters': {'zcode': str(binaries['zcode'])}, 'sha256': {
                'core': digest(binaries['core']), 'node': digest(binaries['node']),
                'bootstrap': digest(binaries['bootstrap']), 'adapters': {'zcode': digest(binaries['zcode'])}}}
    manifest.write_text(json.dumps(data))
    runtime = root.parent / 'official-runtime'
    runtime.mkdir(mode=0o700)
    for name in REQUIRED_RUNTIME:
        file = runtime / name
        file.write_bytes(name.encode())
        file.chmod(0o500 if name == 'node' else 0o400)
    base = Path(native.__file__).resolve().parent
    config = {'manifest': str(manifest), 'manifest_sha256': digest(manifest), 'zcode_runtime': str(runtime),
              'zcode_runtime_sha256': runtime_identity(runtime)['sha256'],
              'python': str(Path(sys.executable).resolve()), 'launcher': str(base / 'launch.py'),
              'stand': str(base / 'v1_zcode_stand.py'), 'retain_root': str(root.parent / 'retained')}
    return config, data, binaries, runtime


class NativeArtifactIdentity(unittest.TestCase):
    def test_real_manifest_hash_and_exact_rust_executables(self):
        with tempfile.TemporaryDirectory() as tmp:
            config, _, _, _ = native_artifacts(Path(tmp).resolve())
            identity = native.manifest_identity(config['manifest'], config['manifest_sha256'], SOURCE)
            self.assertEqual(identity['source_sha'], SOURCE)
            self.assertEqual(identity['artifact_sha256'], config['manifest_sha256'])

    def test_changed_bytes_wrong_source_or_legacy_artifact_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            config, data, binaries, _ = native_artifacts(Path(tmp).resolve())
            with self.assertRaises(ValueError):
                native.manifest_identity(config['manifest'], config['manifest_sha256'], 'e' * 40)
            binaries['zcode'].chmod(0o700)
            binaries['zcode'].write_bytes(b'changed')
            with self.assertRaises(ValueError):
                native.manifest_identity(config['manifest'], config['manifest_sha256'], SOURCE)

        with tempfile.TemporaryDirectory() as tmp:
            config, data, _, _ = native_artifacts(Path(tmp).resolve())
            # A legacy JS file with a consistent digest still cannot stand in for the Rust adapter.
            script = Path(data['artifact_root']) / 'legacy.mjs'
            script.write_text('export {}')
            data['adapters']['zcode'] = str(script)
            data['sha256']['adapters']['zcode'] = hashlib.sha256(script.read_bytes()).hexdigest()
            path = Path(config['manifest'])
            path.write_text(json.dumps(data))
            with self.assertRaisesRegex(ValueError, 'Rust core'):
                native.manifest_identity(path, hashlib.sha256(path.read_bytes()).hexdigest(), SOURCE)

    def test_real_pin_gate_launches_once_and_refuses_failed_or_changed_runtime(self):
        import v1_zcode_stand as stand
        for mode in ('success', 'failed', 'changed-runtime', 'wrong-runtime-pin'):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as tmp:
                config, _, _, runtime = native_artifacts(Path(tmp).resolve())
                artifact_digest = config['manifest_sha256']
                stdout = 'ISOLATED_RETAINED_ROOT ' + config['retain_root'] + '\n' + json.dumps(
                    {'models': {}, 'projects': {}}) + '\n' + json.dumps(report(artifact_digest))

                def child(*args, **kwargs):
                    if mode == 'changed-runtime':
                        item = runtime / 'zcode.cjs'
                        item.chmod(0o600)
                        item.write_bytes(b'changed')
                    return SimpleNamespace(returncode=1 if mode == 'failed' else 0, stdout=stdout, stderr='')

                if mode == 'wrong-runtime-pin':
                    config['zcode_runtime_sha256'] = 'e' * 64
                with patch.object(stand, 'config_argv', return_value={
                    'argv': ['synthetic-isolated-launch'], 'manifest_sha256': artifact_digest,
                    'source_commit': SOURCE,
                }), patch.object(native.subprocess, 'run', side_effect=child) as run:
                    if mode == 'success':
                        result = native.run_native_candidate(config, SOURCE)
                        self.assertEqual(result['artifact_sha256'], artifact_digest)
                        self.assertEqual(result['status'], 'PASS')
                    else:
                        with self.assertRaises(ValueError):
                            native.run_native_candidate(config, SOURCE)
                    self.assertEqual(run.call_count, 0 if mode == 'wrong-runtime-pin' else 1)


class ActualStandShape(unittest.TestCase):
    def test_native_gate_consumes_existing_stand_safe_stdout(self):
        import v1_zcode_stand as stand
        data = report()['evidence']
        tag = data['create_key'].removeprefix('zcode-v1-create-')
        session = data['session_ref']
        tasks = [data['create_task'], data['second_task']]
        observations = []

        def rpc(client, name, args):
            observations.append((name, args))
            if name == 'session_create':
                return data['create_response']
            if name == 'deliver_message':
                return data['second_response']
            if name == 'session_messages':
                return data['messages']
            if name in ('session_export', 'search_sessions', 'discover_projects', 'session_archive'):
                return data[{'session_export': 'export', 'search_sessions': 'search',
                             'discover_projects': 'discover', 'session_archive': 'archive'}[name]]
            self.fail(name)

        stats = iter([0, 1, 1, 2])
        def fixture_stats(*args, **kwargs):
            return io.StringIO(json.dumps({'requests': next(stats, 2)}))

        with tempfile.TemporaryDirectory() as tmp, \
                patch.dict(os.environ, {'HERDER_TEST_MODEL_BASE_URL': 'http://127.0.0.1:1/v1'}), \
                patch.object(stand.uuid, 'uuid4', return_value=Mock(hex=tag)), \
                patch.object(stand.urllib.request, 'urlopen', side_effect=fixture_stats), \
                patch.object(stand, 'rpc_tool', side_effect=rpc), \
                patch.object(stand, 'wait_task', side_effect=tasks), \
                patch.object(stand, 'RpcProcess', return_value=Mock()), contextlib.redirect_stdout(io.StringIO()) as out:
            stand.exercise(Mock(), Path(tmp), {}, [], data['instance'], Path(tmp), MANIFEST, 'core', 'profile')
        value = json.loads(out.getvalue())
        proof = native.validate_native_report(value, MANIFEST)
        self.assertEqual(proof['session_ref'], session)
        self.assertEqual(proof['model_requests'], 2)
        self.assertEqual([name for name, _ in observations].count('deliver_message'), 1)
