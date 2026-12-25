#!/usr/bin/env python3
"""Run candidate-only gates, never attest an installed release.

Positional invocation is the historical TS aggregate candidate. A fresh
Rust ZCode V1 artifact has its own lane: --zcode-native-v1 CONFIG SOURCE_SHA
RECEIPT. This lane never satisfies the aggregate CLI or V1 release gate.
"""
import argparse
import json
import os
import re
from pathlib import Path
import subprocess
import sys
import tempfile
import time


def run_zcode_candidate(*args, **kwargs):
    # The installed browser mode ships this same gate without the unrelated
    # isolated-candidate remote driver. Preserve that driver for its own mode.
    from zcode_candidate_remote import run_zcode_candidate as run
    return run(*args, **kwargs)


def select_zcode_mode(release, runtime=None, expected=None):
    from zcode_candidate_local import local_configuration
    requested = local_configuration(runtime, expected)
    path = Path(release) / 'build-manifest.json'
    pinned = json.loads(path.read_text()).get('nativeCandidateGate') if path.is_file() else None
    if pinned != requested:
        raise ValueError('candidate local ZCode mode must match the explicit pinned runtime')
    return requested


def write_receipt(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile('w', dir=path.parent, prefix='.ci-', delete=False) as stream:
        temporary = Path(stream.name)
        json.dump(value, stream)
    os.replace(temporary, path)


def invalidate_receipt(path):
    write_receipt(path, {'cli_candidate': 'INCOMPLETE', 'release': 'INCOMPLETE'})


def validate_zcode_candidate(report, payload_digest):
    if (not isinstance(report, dict) or report.get('scope') != 'isolated-candidate-only'
            or report.get('status') != 'PASS' or report.get('artifact_consistent') is not True
            or report.get('artifact_sha256') != payload_digest):
        raise ValueError('ZCode candidate payload or scoped result invalid')
    rows = [x for x in report.get('reports', []) if isinstance(x, dict) and x.get('scope') == 'zcode-official-project']
    if len(rows) != 1:
        raise ValueError('ZCode native scenario missing or duplicated')
    row = rows[0]
    sessions, pages = row.get('sessions'), row.get('transcriptPages')
    if (not isinstance(row.get('version'), str) or not row['version']
            or type(row.get('fixtureRequests')) is not int or row['fixtureRequests'] < 2
            or not isinstance(sessions, list) or len(sessions) != 2
            or any(not isinstance(s, str) or not s for s in sessions) or sessions[0] == sessions[1]
            or not isinstance(pages, list) or len(pages) != 2
            or any(type(n) is not int or n < 2 for n in pages)
            or any(row.get(key) is not True for key in ('sessionsCreated', 'sessionsListed',
                   'sessionsSearched', 'projectListed', 'answer', 'transcriptComplete'))):
        raise ValueError('ZCode native journey incomplete')
    return row


def validate_cli_candidate(report, sha, returncode):
    if returncode != 2 or not isinstance(report, dict):
        raise ValueError('candidate runner failed or did not return INCOMPLETE')
    if report.get('scope') != 'isolated-candidate' or report.get('status') != 'INCOMPLETE':
        raise ValueError('candidate scope or status invalid')
    if (report.get('candidate_bundle') or {}).get('source_sha') != sha:
        raise ValueError('candidate source identity mismatch')
    if not {'installed-process', 'other-required-environments'}.issubset(set(report.get('missing', []))):
        raise ValueError('full release limitations missing')
    rows = report.get('journeys')
    if not isinstance(rows, list) or len(rows) != 2 or {r.get('harness') for r in rows if isinstance(r, dict)} != {'codex', 'opencode'}:
        raise ValueError('required CLI journey missing or duplicated')
    versions = report.get('cli_versions') or {}
    for row in rows:
        h = row['harness']
        sessions = row.get('sessions')
        if (row.get('status') != 'INCOMPLETE' or row.get('searchProven') is not True
                or type(row.get('fixtureRequests')) is not int or row['fixtureRequests'] < 2
                or not isinstance(versions.get(h), str) or not versions[h]
                or not isinstance(sessions, list) or len(sessions) != 2):
            raise ValueError(f'{h} CLI scenario incomplete')
        if (any(not isinstance(s, dict) or not isinstance(s.get('id'), str) or not s['id']
                or type(s.get('pages')) is not int or s['pages'] < 2 for s in sessions)
                or sessions[0]['id'] == sessions[1]['id']):
            raise ValueError(f'{h} sessions or transcript incomplete')
    return {'cli_candidate': 'PASS', 'release': 'INCOMPLETE', 'report': report}


V1_HARNESSES = ('chatgpt', 'zai', 'opencode', 'codex', 'zcode')
V1_CHECKS = ('create', 'second_deliver_same_session', 'read_both', 'export_native_complete',
             'search_with_coverage', 'projects_with_provenance', 'reopen_without_resend',
             'vibe_session_visibility')
V1_NEGATIVE_CHECKS = ('wrong_instance_or_principal', 'same_key_no_replay',
                      'same_key_payload_conflict', 'unknown_after_restart_no_replay',
                      'human_stop_before_send')
V1_STATUSES = frozenset(('PASS', 'FAIL', 'BLOCKED', 'UNSUPPORTED', 'UNKNOWN'))



def validate_vibe_browser_evidence(evidence, harness, run_id):
    """Bind visible canary and owner-native active catalog before any cleanup."""
    if not isinstance(evidence, dict):
        raise ValueError(f'V1 {harness} browser evidence missing or invalid')
    if evidence.get('transport') != 'vibe-mcp':
        raise ValueError(f'V1 {harness} browser evidence is not from Vibe')
    if evidence.get('run_id') != run_id or evidence.get('harness') != harness:
        raise ValueError(f'V1 {harness} browser evidence identity mismatch')
    for field, expected in (
            ('control_scope', 'authorized_registered_sessions'),
            ('native_catalog_scope', 'authorized_owner_active_sessions'),
            ('observation_phase', 'before_cleanup'),
            ('native_state_contract', 'AgentSession.status')):
        if evidence.get(field) != expected:
            raise ValueError(f'V1 {harness} browser evidence {field} missing or invalid')
    for field in ('instance_ref', 'core_session_ref', 'native_session_id',
                  'ui_native_session_id', 'native_receipt_ref', 'browser_snapshot_ref',
                  'native_catalog_ref', 'native_raw_state_ref'):
        value = evidence.get(field)
        if (not isinstance(value, str) or not 1 <= len(value) <= 2048
                or value != value.strip() or any(ord(char) < 32 for char in value)):
            raise ValueError(f'V1 {harness} browser evidence {field} missing or invalid')
    core = evidence['core_session_ref']
    native = evidence['native_session_id']
    if (not core.startswith('session:') or core == 'session:'
            or native.startswith('session:') or native != evidence['ui_native_session_id']):
        raise ValueError(f'V1 {harness} native/UI session identity mismatch')
    # Canonical AgentSession.status comes from the existing adapter. Keep the
    # provider's raw record in native_raw_state_ref; never infer status here.
    native_state, ui_state = evidence.get('native_state'), evidence.get('ui_state')
    if native_state not in ('idle', 'running', 'stopped') or ui_state != native_state:
        raise ValueError(f'V1 {harness} native/UI state missing, unknown or inconsistent')
    # Exact canary readback, not aggregate coverage of archived registry rows.
    if evidence.get('native_coverage_complete') is not True:
        raise ValueError(f'V1 {harness} native coverage is incomplete')
    if evidence.get('native_catalog_complete') is not True:
        raise ValueError(f'V1 {harness} owner native active catalog is incomplete')
    visible_sets = {}
    for field in ('native_active_session_ids', 'ui_visible_session_ids'):
        values = evidence.get(field)
        if (not isinstance(values, list)
                or any(not isinstance(value, str) or not value.strip()
                       or value != value.strip() or any(ord(char) < 32 for char in value)
                       for value in values)
                or len(values) != len(set(values))):
            raise ValueError(f'V1 {harness} browser evidence {field} missing or invalid')
        visible_sets[field] = set(values)
    active = visible_sets['native_active_session_ids']
    visible = visible_sets['ui_visible_session_ids']
    # Read authority includes native active sessions absent from the control
    # registry. They must be visible; no registration or import is required.
    if native not in visible or not active.issubset(visible):
        raise ValueError(f'V1 {harness} exact native sessions are not visible in UI')
    native_states = evidence.get('native_active_states')
    ui_states = evidence.get('ui_session_states')
    if (not isinstance(native_states, dict) or set(native_states) != active
            or any(state not in ('running', 'needs_input') for state in native_states.values())
            or not isinstance(ui_states, dict)
            or ui_states.get(native) != ui_state
            or any(ui_states.get(session) != state for session, state in native_states.items())
            or (native in active and native_states[native] != native_state)):
        raise ValueError(f'V1 {harness} active native/UI states missing, unknown or inconsistent')


def validate_report_identity(report, expected):
    if not isinstance(expected, dict) or not isinstance(report, dict):
        raise ValueError('V1 report and expected identity must be objects')
    run_id = expected.get('run_id')
    if (not isinstance(run_id, str) or not 1 <= len(run_id) <= 128
            or any(ord(char) < 32 for char in run_id)):
        raise ValueError('V1 expected run_id invalid')
    for key, pattern in (('source_sha', r'(?:[0-9a-f]{40}|[0-9a-f]{64})'),
                         ('artifact_sha256', r'[0-9a-f]{64}')):
        value = expected.get(key)
        if not isinstance(value, str) or not re.fullmatch(pattern, value):
            raise ValueError(f'V1 expected {key} invalid')
    if expected.get('stage') not in ('candidate', 'installed'):
        raise ValueError('V1 expected stage invalid')
    for key in ('run_id', 'source_sha', 'artifact_sha256', 'stage'):
        if report.get(key) != expected[key]:
            raise ValueError(f'V1 {key} mismatch')
    return run_id


def validate_v1_report(report, expected):
    """Validate a stage report against caller-supplied run and artifact identities.

    Each lane is {"checks": {check_name: status}}. Only exact PASS for every
    required check permits the named stage; this never upgrades candidate to installed.
    """
    run_id = validate_report_identity(report, expected)
    lanes = report.get('lanes')
    if not isinstance(lanes, dict):
        raise ValueError('V1 lanes missing or invalid')
    for harness in V1_HARNESSES:
        lane = lanes.get(harness)
        checks = lane.get('checks') if isinstance(lane, dict) else None
        if not isinstance(checks, dict):
            raise ValueError(f'V1 {harness} checks missing or invalid')
        for check in V1_CHECKS:
            state = checks.get(check)
            if not isinstance(state, str) or state not in V1_STATUSES:
                raise ValueError(f'V1 {harness}.{check} missing or invalid')
            if state != 'PASS':
                raise ValueError(f'V1 {harness}.{check} is {state}')
        validate_vibe_browser_evidence(lane.get('browser_evidence'), harness, run_id)
    negative = report.get('negative_checks')
    if not isinstance(negative, dict):
        raise ValueError('V1 negative_checks missing or invalid')
    for check in V1_NEGATIVE_CHECKS:
        state = negative.get(check)
        if not isinstance(state, str) or state not in V1_STATUSES:
            raise ValueError(f'V1 negative_checks.{check} missing or invalid')
        if state != 'PASS':
            raise ValueError(f'V1 negative_checks.{check} is {state}')
    return {'status': 'PASS', 'stage': expected['stage']}


def _v1_json(path):
    def unique(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError('duplicate key')
            result[key] = value
        return result
    try:
        with open(path, 'rb') as stream:
            data = stream.read(1024 * 1024 + 1)
        if len(data) > 1024 * 1024:
            raise ValueError('too large')
        return json.loads(data, object_pairs_hook=unique)
    except (OSError, ValueError, UnicodeError, RecursionError):
        raise ValueError('V1 input is unreadable or invalid JSON') from None


def _validate_v1_cli(args):
    try:
        if len(args) != 2:
            raise ValueError('V1 requires report and expected identity files')
        result = validate_v1_report(_v1_json(args[0]), _v1_json(args[1]))
    except ValueError as error:
        print(str(error), file=sys.stderr)
        return 2
    print(json.dumps(result, sort_keys=True))
    return 0


def _zcode_native_cli(args):
    """A single Rust ZCode candidate lane is never a release acceptance."""
    if len(args) != 3:
        print('native ZCode requires config, exact source SHA and receipt', file=sys.stderr)
        return 2
    config, sha, receipt = args
    write_receipt(receipt, {'cli_candidate': 'INCOMPLETE', 'zcode_candidate': 'INCOMPLETE',
                            'release': 'INCOMPLETE'})
    from zcode_candidate_v1 import run_native_candidate, validate_native_report
    try:
        parsed = _v1_json(config)
        result = run_native_candidate(parsed, sha)
        if (result.get('scope') != 'v1-zcode-native-candidate-only' or result.get('status') != 'PASS'
                or result.get('source_sha') != sha or result.get('artifact_sha256') != parsed.get('manifest_sha256')
                or result.get('runtime_sha256') != parsed.get('zcode_runtime_sha256')):
            raise ValueError('native candidate scope or identity invalid')
        validate_native_report(result.get('report'), result['artifact_sha256'])
    except subprocess.TimeoutExpired:
        print('native ZCode candidate timed out; do not replay, inspect retained fixture evidence', file=sys.stderr)
        return 2
    except (ValueError, RuntimeError, OSError, KeyError, TypeError, AttributeError) as error:
        print(f'native ZCode candidate failed: {error}', file=sys.stderr)
        return 2
    write_receipt(receipt, {'cli_candidate': 'INCOMPLETE', 'zcode_candidate': 'PASS',
                            'release': 'INCOMPLETE', 'native_zcode_report': result})
    print('Rust V1 ZCode candidate lane PASS; aggregate CLI and release INCOMPLETE')
    return 0


def main():
    if len(sys.argv) > 1 and sys.argv[1] == '--validate-v1':
        return _validate_v1_cli(sys.argv[2:])
    if len(sys.argv) > 1 and sys.argv[1] == '--zcode-native-v1':
        return _zcode_native_cli(sys.argv[2:])
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('release', 'sha', 'codex', 'opencode', 'receipt'):
        parser.add_argument(name)
    parser.add_argument('--zcode-local-runtime')
    parser.add_argument('--zcode-local-runtime-sha256')
    parser.add_argument('--skip-zcode', action='store_true')
    args = parser.parse_args()
    release, sha, codex, opencode, receipt = (getattr(args, key) for key in ('release', 'sha', 'codex', 'opencode', 'receipt'))
    invalidate_receipt(receipt)
    root = Path(release)
    if (root / 'manifest.json').is_file() and (
            not (root / 'build-manifest.json').is_file() or (root / 'fixture/herder_native_stdio').exists()):
        raise ValueError('native V1 artifact is not a legacy aggregate CLI candidate; use --zcode-native-v1')
    mode = select_zcode_mode(release, args.zcode_local_runtime, args.zcode_local_runtime_sha256)
    if mode:
        from zcode_candidate_local import check_runtime
        check_runtime(mode)
    base = Path(__file__).resolve().parent
    command = [sys.executable, str(base / 'launch.py'), '--candidate', release, '--',
               sys.executable, str(base / 'candidate_stand.py'), release, codex, opencode]
    start = time.monotonic()
    result = subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=180, check=False)
    try:
        report = json.loads(result.stdout)
        output = validate_cli_candidate(report, sha, result.returncode)
        if mode:
            from zcode_candidate_local import run_zcode_candidate as run_local_zcode_candidate
            evidence = Path(receipt).resolve().with_name(Path(receipt).name + '.zcode-' + str(time.time_ns()))
            zcode_report, digest = run_local_zcode_candidate(release, sha, mode, evidence_directory=evidence)
        elif args.skip_zcode:
            zcode_report = {'status': 'SKIPPED', 'reason': 'component excluded from this release'}
        else:
            zcode_report, digest = run_zcode_candidate(release, sha)
        if not args.skip_zcode:
            validate_zcode_candidate(zcode_report, digest)
    except (ValueError, TypeError) as error:
        raise ValueError(f'CLI candidate gate failed: {error}; {result.stderr[-1200:]}') from error
    output['zcode_candidate'] = 'SKIPPED' if args.skip_zcode else 'PASS'
    output['zcode_report'] = zcode_report
    output['native_candidate_gate'] = mode or {'mode': 'remote'}
    output['elapsed_seconds'] = round(time.monotonic() - start, 3)
    path = Path(receipt)
    write_receipt(path, output)
    zcode_status = output['zcode_candidate']
    print(f"Codex/OpenCode candidate PASS; ZCode {zcode_status}; full release INCOMPLETE; receipt {path}")
    return 0


if __name__ == '__main__':
    sys.exit(main())
