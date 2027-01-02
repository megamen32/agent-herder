#!/usr/bin/env python3
"""Decide whether the existing optional Intel Mac checks need a runner.

Pure selection, Git diff edge and conservative full fallback on missing facts.
Linux fleet and required browser checks are independent of this decision.
"""
import json
import os
import re
import subprocess
import sys

FULL = (True, True, True)
INFRA = {
    '.github/workflows/macos.yml', '.github/workflows/routing.yml',
    'scripts/platform-ci-needed.py', 'tests/native/test_platform_ci_needed.py',
    'Cargo.toml', 'Cargo.lock',
}
NATIVE_SETUP = {
    'scripts/install.sh', 'scripts/release_channel.py', 'scripts/release_reliability.py',
    'tests/native/runner_config.py', 'tests/native/test_runner_config.py',
    'tests/native/test_install_local.py', 'tests/native/test_release_channel.py',
    'tests/native/test_release_reliability.py',
    'package.json', 'package-lock.json',
}
HERDER_SHARED = {
    'crates/herder/src/application/process_evidence.rs',
    'crates/herder/src/application/project_release_bridge/helpers.rs',
    'crates/herder/src/adapters/browser/drafts/foreign.rs',
    'crates/herder/Cargo.toml', 'crates/herder/Cargo.lock',
}
PLATFORM = re.compile(r'(?<![A-Za-z0-9])(?:darwin|macos|mac-os|osx|launchctl|launchd|apple-darwin)(?![A-Za-z0-9])', re.I)
SHA = re.compile(r'[0-9a-f]{40}')
BATCH_MARKER = "Herder integration CI v1\n"


INTEL = re.compile(r'(?<![A-Za-z0-9])(?:x86_64|x64|amd64|intel)(?![A-Za-z0-9])', re.I)
ARM = {"os":"macos-15","target":"aarch64-apple-darwin"}
X86 = {"os":"macos-15-intel","target":"x86_64-apple-darwin"}
WEEKLY_INTEL = "47 3 * * 0"


def changed_lines(patch):
    return [line[1:] for line in patch.splitlines()
            if line.startswith(('+','-')) and not line.startswith(('+++','---'))]


def has_platform_patch(patch):
    """Include added AND removed platform-specific lines, not diff filenames."""
    return any(PLATFORM.search(line) for line in changed_lines(patch))


def forced(pr):
    """Full CI on a batch asks for full Linux tests, not speculative Mac archives."""
    if not any(row.get('name')=='full-ci' for row in pr.get('labels',())):
        return False
    head = pr.get('head') or {}
    # Match the hand-built batch marker from merge-green on same-repo branches.
    # A fork cannot opt out by editing its PR body.
    head_repo = (head.get('repo') or {}).get('full_name')
    base_repo = ((pr.get('base') or {}).get('repo') or {}).get('full_name')
    joined = re.search(r'^Joins:[^\r\n]*#[0-9]+', pr.get('body') or '', re.I | re.M)
    return not bool(head_repo and head_repo == base_repo and joined)


def archive_for(event, payload):
    return ((event != 'pull_request' and payload.get('ref') != 'refs/heads/integration')
            or forced(payload.get('pull_request',{})))


def targets_for(event,ref,payload,*,intel=False):
    if ref.startswith('refs/tags/') or (event=='pull_request' and forced(payload.get('pull_request',{}))):
        return [ARM,X86]
    if event=='schedule':
        return [X86] if payload.get('schedule')==WEEKLY_INTEL else [ARM]
    if event=='workflow_dispatch':
        arch=(payload.get('inputs') or {}).get('architecture','arm64')
        return {'arm64':[ARM],'intel':[X86],'both':[ARM,X86]}.get(arch,[ARM,X86])
    # Explicit Intel-specific changes deserve both the affected Intel check
    # and the default arm64 outcome; no dual runner for ordinary changes.
    return [ARM,X86] if intel else [ARM]


def selection(paths, *, platform_patch=False, herder_patch=False, watch_patch=False):
    if any(path in INFRA or path.startswith('.cargo/') for path in paths):
        return FULL
    herder = herder_patch or any(
        path in HERDER_SHARED
        or (path.startswith('crates/herder/src/process/') and path != 'crates/herder/src/process/linux.rs')
        or path.startswith('crates/herder/tests/process_supervision/')
        for path in paths)
    watch = watch_patch or any(
        path.startswith('crates/load-watch/') and path != 'crates/load-watch/src/linux.rs'
        and not path.endswith('.md') for path in paths)
    mac = herder or watch or platform_patch or any(
        path in NATIVE_SETUP
        or (not path.endswith(('.md','.txt')) and PLATFORM.search(path))
        for path in paths)
    return bool(mac), bool(herder), bool(watch)


def git(*args, cwd=None):
    return subprocess.check_output(['git', *args], cwd=cwd)


def batch_base(message):
    """The publisher's immutable base, not the moving main tracking ref."""
    if not message.startswith(BATCH_MARKER):
        raise ValueError("missing integration manifest")
    manifest = json.loads(message[len(BATCH_MARKER):])
    base = manifest["base"]
    group, rest, probe = manifest["group"], manifest["rest"], manifest["probe"]
    def member(row):
        return (isinstance(row, list) and len(row) == 2
                and type(row[0]) is int and row[0] > 0
                and isinstance(row[1], str) and SHA.fullmatch(row[1]))
    if (not isinstance(base, str) or not SHA.fullmatch(base)
            or not isinstance(group, list) or not all(member(row) for row in group)
            or not isinstance(rest, list) or not all(isinstance(part, list)
                and all(member(row) for row in part) for part in rest)
            or (probe is not None and not member(probe))
            or (not group and probe is None)):
        raise ValueError("invalid integration manifest")
    return base


def integration_endpoints(payload, *, cwd=None):
    """Only a verified integration checkout can use the narrow platform selector."""
    head = payload["after"]
    if (payload["ref"] != "refs/heads/integration"
            or not isinstance(head, str) or not SHA.fullmatch(head)
            or head != git("rev-parse", "--verify", "HEAD^{commit}", cwd=cwd).decode().strip()):
        raise ValueError("integration event does not name this checkout")
    base = batch_base(git("show", "-s", "--format=%B", head, cwd=cwd).decode())
    # Both the checked candidate and current main must contain the recorded base;
    # if either history is unavailable, take both architectures as before.
    git("merge-base", "--is-ancestor", base, head, cwd=cwd)
    git("merge-base", "--is-ancestor", base, "refs/remotes/origin/main", cwd=cwd)
    return base, head


def plan(event, ref, payload, *, cwd=None):
    if event in ('schedule','workflow_dispatch') or ref.startswith('refs/tags/'):
        return FULL,targets_for(event,ref,payload)
    # Every dev release must have an exact-source arm64 archive. The dev
    # publisher follows every successful main build, so platform selection
    # cannot skip ordinary main pushes.
    if event == 'push' and ref == 'refs/heads/main':
        return FULL,[ARM]
    try:
        if event == 'pull_request':
            pr = payload['pull_request']
            if forced(pr):
                return FULL,targets_for(event,ref,payload)
            base, head = pr['base']['sha'], pr['head']['sha']
        elif event == 'push' and ref == 'refs/heads/integration':
            base, head = integration_endpoints(payload, cwd=cwd)
        elif event == 'push':
            base, head = payload['before'], payload['after']
        else:
            return FULL,[ARM,X86]
        if not all(isinstance(value,str) and SHA.fullmatch(value) for value in (base,head)):
            return FULL,[ARM,X86]
        if event == 'pull_request':
            base=git('merge-base',base,head,cwd=cwd).decode().strip()
        paths=[os.fsdecode(p) for p in git('diff','--name-only','--no-renames','-z',base,head,cwd=cwd).split(b'\0') if p]
        if not paths:
            return FULL,[ARM,X86]
        def patch_for(*roots):
            selected=[p for p in paths if p.startswith(roots) and not p.endswith(('.md','.txt'))]
            if not selected:
                return ''
            return git('diff','--unified=0','--no-color','--no-ext-diff',base,head,
                       '--',*selected,cwd=cwd).decode('utf-8','replace')
        # A change inside an existing platform branch may not change the
        # nearest cfg/platform token. Check only affected source files in both
        # snapshots (including deleted files), rather than scanning the repo.
        def platform_context(*roots):
            selected=[p for p in paths if p.startswith(roots)
                      and p.endswith(('.rs','.ts','.tsx','.js','.mjs','.cjs','.py','.sh','.toml'))]
            if not selected:
                return False
            pattern=r'(^|[^[:alnum:]])(darwin|macos|mac-os|osx|launchctl|launchd|apple-darwin)([^[:alnum:]]|$)'
            for sha in (base,head):
                result=subprocess.run(['git','grep','-IilE',pattern,sha,'--',*selected],
                                      cwd=cwd,capture_output=True,check=False)
                if result.returncode==0:
                    return True
                if result.returncode!=1:
                    raise subprocess.CalledProcessError(result.returncode,result.args)
            return False
        shared=patch_for('src/','packages/','scripts/','deploy/','tests/')
        herder=patch_for('crates/herder/')
        watch=patch_for('crates/load-watch/')
        result=selection(paths,
                         platform_patch=has_platform_patch(shared) or platform_context('src/','packages/','scripts/','deploy/','tests/'),
                         herder_patch=has_platform_patch(herder) or platform_context('crates/herder/'),
                         watch_patch=has_platform_patch(watch) or platform_context('crates/load-watch/'))
        # x86_64 conditional code under a platform path also matters even if
        # changed lines do not repeat the Darwin marker.
        intel=any(INTEL.search(line) for patch in (shared,herder,watch) for line in changed_lines(patch)) or any(
            PLATFORM.search(path) and INTEL.search(path) for path in paths)
        return result,targets_for(event,ref,payload,intel=intel)
    except (OSError,ValueError,TypeError,KeyError,subprocess.CalledProcessError) as error:
        print(f'Platform selection unavailable ({type(error).__name__}); running full checks.',file=sys.stderr)
        return FULL,[ARM,X86]


def decide(event,ref,payload,*,cwd=None):
    return plan(event,ref,payload,cwd=cwd)[0]


def main():
    try:
        with open(os.environ['GITHUB_EVENT_PATH'],encoding='utf-8') as file:
            payload=json.load(file)
        event=os.environ['GITHUB_EVENT_NAME']
        (mac,herder,watch),targets=plan(event,os.environ['GITHUB_REF'],payload)
        archive=archive_for(event,payload)
    except (OSError,ValueError,KeyError,TypeError):
        mac,herder,watch=FULL
        targets=[ARM,X86]
        archive=os.environ.get('GITHUB_EVENT_NAME') != 'pull_request'
    for name,value in [('macos',mac),('herder',herder),('watch',watch),('archive',archive)]:
        print(f'{name}={str(value).lower()}')
    print('targets='+json.dumps(targets,separators=(',',':')))


if __name__=='__main__':
    main()
