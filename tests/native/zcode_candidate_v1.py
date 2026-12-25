"""ZCode-only candidate gate for the pinned Rust V1 artifact.

Reuse the existing isolated V1 stand; never certify the legacy aggregate CLI
candidate or an installed release from this single lane. The validation
functions have no effects. The runner is explicit and never falls back to TS.
"""
import base64
import json
import os
from pathlib import Path
import re
import subprocess
import sys


def _require(condition, reason):
    if not condition:
        raise ValueError('native ZCode candidate: ' + reason)


def _object(value):
    return value if isinstance(value, dict) else {}


def _content(value):
    value = _object(value)
    _require(value.get('isError') is not True, 'native tool result is an error')
    return _object(value.get('structuredContent'))


def _nonempty(value):
    return isinstance(value, str) and bool(value)


def _complete_task(value, task_id):
    task = _object(value)
    _require(task.get('status') == 'completed' and task.get('taskId', task_id) == task_id,
             'task not completed or mismatched')
    return _content(task.get('result'))


def _read_both(value, first, second):
    rows = _object(_content(value).get('page')).get('messages')
    _require(isinstance(rows, list), 'native messages absent')
    pairs = [(row.get('role'), row.get('text')) for row in rows if isinstance(row, dict)]
    a, b = ('user', first), ('user', second)
    answer = ('assistant', 'HERDER_TEST_MODEL_OK')
    _require(pairs.count(a) == pairs.count(b) == 1, 'duplicate or absent fixture input')
    p, q = pairs.index(a), pairs.index(b)
    _require(p < q and answer in pairs[p + 1:q] and answer in pairs[q + 1:],
             'same-session replies not proven in order')


def validate_native_report(report, manifest_sha256):
    """Validate the actual V1 stand's safe stdout receipt, not a status label."""
    _require(isinstance(manifest_sha256, str) and re.fullmatch(r'[0-9a-f]{64}', manifest_sha256),
             'expected manifest identity missing')
    e = _object(_object(report).get('evidence'))
    _require(_object(report).get('status') == 'PASS' and e.get('phase') == 'complete'
             and e.get('result') == 'PASS' and e.get('manifest_sha256') == manifest_sha256,
             'manifest or completed stand evidence mismatch')
    session = e.get('session_ref')
    first, second, key = e.get('first_marker'), e.get('second_marker'), e.get('create_key')
    tag = re.fullmatch(r'HERDER_ZCODE_FIRST_([0-9a-f]{32})', first or '') if isinstance(first, str) else None
    _require(_nonempty(session) and tag is not None
             and second == 'HERDER_ZCODE_SECOND_' + tag.group(1)
             and key == 'zcode-v1-create-' + tag.group(1)
             and e.get('second_key') == 'zcode-v1-second-' + tag.group(1)
             and isinstance(e.get('instance'), str)
             and re.fullmatch(r'zcode-ci-[0-9a-f]{32}', e['instance']),
             'fixture session, instance or correlation keys missing')
    created, delivered = _object(e.get('create_response')), _object(e.get('second_response'))
    create_id, deliver_id = created.get('taskId'), delivered.get('taskId')
    _require(created.get('resultType') == delivered.get('resultType') == 'task'
             and _nonempty(create_id) and _nonempty(deliver_id) and create_id != deliver_id
             and e.get('create_task_id') == create_id, 'distinct task admissions missing')
    initial = _complete_task(e.get('create_task'), create_id)
    creation, prompt = _object(initial.get('create')), _object(initial.get('prompt'))
    outcome = _complete_task(e.get('second_task'), deliver_id)
    _require(creation.get('effect') == 'confirmed' and creation.get('session_ref') == session
             and (prompt.get('effect') or prompt.get('outcome')) == 'confirmed'
             and prompt == e.get('prompt_receipt') and outcome == e.get('second_outcome')
             and outcome.get('outcome') == 'confirmed'
             and _nonempty(prompt.get('native_receipt_id'))
             and _nonempty(outcome.get('native_receipt_id'))
             and prompt['native_receipt_id'] != outcome['native_receipt_id'],
             'create or distinct second native delivery unconfirmed')
    _read_both(e.get('messages'), first, second)
    _read_both(e.get('reopen'), first, second)
    _require(e.get('no_resend') is True, 'reopen without resend unconfirmed')
    exported = _content(e.get('export'))
    try:
        decoded = base64.b64decode(exported.get('bytes_base64', ''), validate=True).decode()
    except (TypeError, ValueError, UnicodeError):
        raise ValueError('native ZCode candidate: invalid native export') from None
    _require(exported.get('complete') is True and first in decoded and second in decoded,
             'native complete export missing fixture messages')
    search = _content(e.get('search'))
    hits = search.get('hits')
    _require(search.get('complete') is True and isinstance(hits, list)
             and any(_object(hit).get('session_ref') == session for hit in hits),
             'native search coverage or exact session missing')
    projects = _content(e.get('discover')).get('projects')
    _require(isinstance(projects, list) and any(
        _object(row).get('project_ref') == '/herder-owner-home/work'
        and _object(row).get('source') == 'authorized_native_session' for row in projects),
        'authorized project provenance missing')
    archived = _content(e.get('archive'))
    _require(e.get('archive_attempted') is True and e.get('archive_key') == key + '-archive'
             and archived.get('archived') is True and archived.get('effect') == 'confirmed'
             and archived.get('session_ref') == session, 'fixture archive unconfirmed')
    before = _object(e.get('model_before')).get('requests')
    after = _object(e.get('model_after')).get('requests')
    _require(type(before) is int and type(after) is int and before >= 0 and after - before >= 2,
             'fixture model requests missing')
    return {'scope': 'v1-zcode-native-candidate-only', 'session_ref': session,
            'model_requests': after - before}


def parse_native_stdout(stdout, retain_root=None):
    """Accept the existing launch banner+preflight+one final evidence record."""
    _require(isinstance(stdout, str) and len(stdout.encode()) <= 4 * 1024 * 1024,
             'unbounded stand output')
    lines = [line for line in stdout.splitlines() if line.strip()]
    if retain_root is not None:
        _require(bool(lines) and lines.pop(0) == 'ISOLATED_RETAINED_ROOT ' + str(retain_root),
                 'missing exact isolated launch banner')
    _require(len(lines) == 2, 'ambiguous or missing stand output')

    def unique(pairs):
        result = {}
        for key, value in pairs:
            _require(key not in result, 'duplicate stand output key')
            result[key] = value
        return result
    try:
        first, second = (json.loads(line, object_pairs_hook=unique) for line in lines)
    except (ValueError, UnicodeError, RecursionError):
        raise ValueError('native ZCode candidate: malformed stand output') from None
    _require(isinstance(first, dict) and set(first) == {'models', 'projects'}
             and _object(second).get('status') == 'PASS', 'preflight-only or unsuccessful stand')
    return second


def manifest_identity(path, expected_digest, source):
    """Verify the V1 manifest and exact executable family, not legacy JS."""
    from v1_zcode_stand import validate_manifest
    _require(isinstance(source, str) and re.fullmatch(r'(?:[0-9a-f]{40}|[0-9a-f]{64})', source),
             'exact source revision required')
    path = Path(path)
    _require(path.is_absolute() and path.resolve(strict=True) == path and path.is_file()
             and path.stat().st_size <= 1024 * 1024, 'invalid V1 candidate manifest path')
    value = validate_manifest(path, expected_digest)
    root = Path(value['artifact_root'])
    _require(root.is_absolute() and root.resolve(strict=True) == root
             and path == root / 'manifest.json' and value.get('source_commit') == source
             and value.get('source_sha') == source, 'V1 candidate source or root mismatch')
    core = root / 'fixture/herder_native_stdio'
    zcode = root / 'fixture/herder_zcode_ahap'
    _require(value.get('core') == str(core) and _object(value.get('adapters')).get('zcode') == str(zcode),
             'expected pinned Rust core and ZCode adapter, not legacy TS')
    for binary in (core, zcode):
        _require(binary.resolve(strict=True) == binary and binary.is_file() and os.access(binary, os.X_OK),
                 'Rust candidate executable missing')
        with binary.open('rb') as stream:
            _require(stream.read(4) == b'\x7fELF', 'Linux native candidate executable required')
    return {'source_sha': source, 'artifact_sha256': expected_digest,
            'core_sha256': value['sha256']['core'], 'zcode_sha256': value['sha256']['adapters']['zcode']}


def run_native_candidate(config, source):
    """Run exactly one reviewed loopback-only V1 stand and recheck pinned bytes."""
    from v1_zcode_stand import config_argv
    from zcode_candidate_local import runtime_identity
    _require(isinstance(config, dict), 'native config must be an object')
    base = Path(__file__).resolve().parent
    expected_scripts = {'python': Path(sys.executable).resolve(), 'launcher': base / 'launch.py',
                        'stand': base / 'v1_zcode_stand.py'}
    for key, expected in expected_scripts.items():
        _require(_nonempty(config.get(key)) and Path(config[key]).resolve(strict=True) == expected,
                 'runner is not the reviewed source: ' + key)
    digest = config.get('manifest_sha256')
    identity = manifest_identity(config['manifest'], digest, source)
    runtime_pin = config.get('zcode_runtime_sha256')
    _require(isinstance(runtime_pin, str) and re.fullmatch(r'[0-9a-f]{64}', runtime_pin),
             'explicit ZCode runtime digest required')
    runtime_before = runtime_identity(config['zcode_runtime'])
    _require(runtime_before['sha256'] == runtime_pin, 'ZCode runtime digest mismatch')
    plan = config_argv(config)
    _require(plan.get('manifest_sha256') == digest and plan.get('source_commit') == source,
             'stand launch source identity mismatch')
    result = subprocess.run(plan['argv'], stdin=subprocess.DEVNULL, capture_output=True,
                            text=True, timeout=420, check=False)
    _require(result.returncode == 0, 'isolated V1 stand failed (no retry)')
    raw = parse_native_stdout(result.stdout, config['retain_root'])
    proof = validate_native_report(raw, digest)
    _require(identity == manifest_identity(config['manifest'], digest, source)
             and runtime_before == runtime_identity(config['zcode_runtime']),
             'candidate or official runtime changed during native stand')
    return {**identity, **proof, 'runtime_sha256': runtime_pin, 'status': 'PASS', 'report': raw}
