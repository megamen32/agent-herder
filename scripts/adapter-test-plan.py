#!/usr/bin/env python3
"""Observed adapter/test seams, shadow-only until covered by hosted parity.

Input: NUL-separated changed repository paths (git diff --name-only -z).
Output: JSON candidate test plan. Existing affected-crates, required browser,
shared compatibility/authorization and full release checks remain authoritative.
"""
import json
import os
import sys

ROOT='crates/herder/'
SHARED_CONTRACT_FILTERS=(
    'connector_contract::quota_transport_error_and_timeout_allow_create_and_deliver',
    'connector_contract::claude_stdio_connector_contract',
    'connector_contract::transcript_digest_over_stdio',
    'connector_contract::export_resolves_peer_before_writing',
    'connector_contract::watchlist_stdio_owner_lifecycle_and_offline_peer',
    'connector_contract::watch_automatically_tracks_children_of_the_trusted_caller',
)

# Only actual named test targets. An ignored installed-CLI test is not a
# hermetic routine fixture and is deliberately absent from the fast mapping.
FAMILIES={
    'fast-agent':{
        'prefixes':('src/adapters/fast_agent/','src/adapters/fast_agent_port/'),
        'files':('src/bin/herder_fast_agent_ahap.rs','tests/fast_agent_ahap.rs'),
        'filters':('adapters::fast_agent_port',),
        'tests':('fast_agent_ahap',),'isolated_candidate':True,
    },
    'minimax-code':{
        'prefixes':('src/adapters/minimax_code/',),
        'files':('src/bin/herder_ahap_minimax.rs','tests/other_adapters_minimax.rs'),
        'filters':('adapters::minimax_code',),
        'tests':('other_adapters_minimax',),'isolated_candidate':True,
    },
    'qoder-claude-codex':{
        'prefixes':('src/adapters/qoder/','src/adapters/qoder_port/',
                    'src/adapters/claude/','src/adapters/codex/'),
        'files':('src/bin/herder_qoder_ahap.rs','tests/qoder_ahap.rs','tests/other_adapters_qoder.rs'),
        'filters':('adapters::qoder_port',),
        'tests':('qoder_ahap','other_adapters_qoder'),'isolated_candidate':False,
    },
    'opencode':{
        'prefixes':('src/adapters/ahap_opencode/','src/adapters/opencode/'),
        'files':('src/adapters/ahap_opencode.rs','tests/ahap_opencode_lifecycle.rs',
                 'tests/ahap_opencode_identity.rs','tests/ahap_opencode_delivery.rs',
                 'tests/ahap_opencode_v1_api.rs'),
        'filters':('adapters::ahap_opencode',),
        'tests':('ahap_opencode_lifecycle','ahap_opencode_identity',
                 'ahap_opencode_delivery','ahap_opencode_v1_api'),'isolated_candidate':False,
    },
    'zcode':{
        'prefixes':('src/adapters/zcode/',),
        'files':('tests/zcode_ahap.rs','tests/zcode_create_stdio.rs','tests/zcode_ts_parity.rs',
                 'tests/zcode_owner_first_message.rs','tests/zcode_app_server_protocol.rs'),
        'filters':('adapters::zcode',),
        'tests':('zcode_ahap','zcode_create_stdio','zcode_ts_parity',
                 'zcode_owner_first_message','zcode_app_server_protocol'),'isolated_candidate':False,
    },
}


def family_for(path):
    if not path.startswith(ROOT):
        return None
    local=path[len(ROOT):]
    for name,family in FAMILIES.items():
        if local in family['files'] or local.startswith(family['prefixes']):
            return name
    return None


def docs(path):
    return path.startswith('docs/') and path.endswith('.md')


def plan(paths, *, force_full=False):
    selected=set()
    unknown=[]
    for path in paths:
        name=family_for(path)
        if name is not None:
            selected.add(name)
        elif not docs(path):
            unknown.append(path)
    isolated=(bool(selected) and not unknown and not force_full
              and all(FAMILIES[name]['isolated_candidate'] for name in selected))
    return {
        'mode':'shadow-focus' if isolated else 'full',
        'modules':sorted(selected),
        'unmapped_paths':sorted(set(unknown)),
        'library_filters':sorted({value for name in selected for value in FAMILIES[name]['filters']}),
        'integration_tests':sorted({value for name in selected for value in FAMILIES[name]['tests']}),
        'shared_contract_target':'launcher_scoped_profile',
        'shared_contract_filters':list(SHARED_CONTRACT_FILTERS),
        'keep_crate_dependency_closure':True,
        'keep_required_browser_check':True,
        'shadow_only':True,
    }


def main():
    raw=sys.stdin.buffer.read()
    paths=[os.fsdecode(value) for value in raw.split(b'\0') if value]
    print(json.dumps(plan(paths,force_full='--full' in sys.argv),indent=2))


if __name__=='__main__':
    main()
