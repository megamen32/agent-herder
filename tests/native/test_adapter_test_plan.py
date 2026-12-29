"""Conservative source-only adapter test map: no invented target or skipped gate."""
import importlib.util
import pathlib
import unittest

ROOT=pathlib.Path(__file__).resolve().parents[2]
spec=importlib.util.spec_from_file_location('adapter_test_plan',ROOT/'scripts/adapter-test-plan.py')
m=importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)

class AdapterTestPlan(unittest.TestCase):
    def test_isolated_fast_agent_and_minimax_have_existing_targets(self):
        plan=m.plan(['crates/herder/src/adapters/fast_agent_port/runtime.rs'])
        self.assertEqual(plan['mode'],'shadow-focus')
        self.assertEqual(plan['modules'],['fast-agent'])
        self.assertEqual(plan['integration_tests'],['fast_agent_ahap'])
        self.assertEqual(plan['library_filters'],['adapters::fast_agent_port'])
        minimax=m.plan(['crates/herder/src/adapters/minimax_code/read/port.rs'])
        self.assertEqual(minimax['mode'],'shadow-focus')
        self.assertEqual(minimax['integration_tests'],['other_adapters_minimax'])
        self.assertTrue(minimax['keep_crate_dependency_closure'])
        self.assertEqual(minimax['shared_contract_target'],'launcher_scoped_profile')

    def test_known_interdependent_families_require_full_impacted_crate(self):
        for path,group in [
            ('crates/herder/src/adapters/qoder_port/runtime.rs','qoder-claude-codex'),
            ('crates/herder/src/adapters/claude/native.rs','qoder-claude-codex'),
            ('crates/herder/src/adapters/codex/ahap_projection/cli.rs','qoder-claude-codex'),
            ('crates/herder/src/adapters/zcode/create.rs','zcode'),
            ('crates/herder/src/adapters/ahap_opencode/chatgpt_callback.rs','opencode'),
        ]:
            result=m.plan([path])
            self.assertEqual(result['mode'],'full',path)
            self.assertIn(group,result['modules'])
            self.assertTrue(result['keep_crate_dependency_closure'])

    def test_shared_contract_unknown_and_mixed_always_full(self):
        leaf='crates/herder/src/adapters/fast_agent/mod.rs'
        for shared in ('crates/herder/src/adapters/ahap_contract.rs',
                       'crates/herder/src/adapters/ahap_dispatch/mod.rs',
                       'crates/herder/src/bin/herder_native_stdio/owner_extra_harnesses/ports.rs',
                       'crates/herder/src/application/scoped_stop/target.rs',
                       'crates/herder/Cargo.lock','crates/herder-http/src/lib.rs',
                       'src/unknown_adapter.ts'):
            result=m.plan([leaf,shared])
            self.assertEqual(result['mode'],'full',shared)
            self.assertTrue(result['keep_crate_dependency_closure'])
        self.assertEqual(m.plan([])['mode'],'full')
        self.assertEqual(m.plan([leaf],force_full=True)['mode'],'full')

    def test_all_named_targets_exist_and_ignored_installed_cli_not_claimed(self):
        directory=ROOT/'crates/herder/tests'
        for family in m.FAMILIES.values():
            for target in family['tests']:
                self.assertTrue((directory/f'{target}.rs').is_file() or
                                (directory/target/'main.rs').is_file(),target)
        self.assertNotIn('other_adapters_fast_agent',m.FAMILIES['fast-agent']['tests'])
        self.assertTrue((directory/'launcher_scoped_profile/main.rs').is_file())
        self.assertTrue((directory/'connector/contract.rs').is_file())
        existing=(ROOT/'.github/workflows/fleet-session.yml').read_text()
        for name in m.SHARED_CONTRACT_FILTERS:
            self.assertIn(name,existing)
        self.assertIn('herder = { path = "../herder" }',(ROOT/'crates/herder-http/Cargo.toml').read_text())
        self.assertIn('herder = { path = "../herder" }',(ROOT/'crates/herder-compat/Cargo.toml').read_text())


if __name__=='__main__':
    unittest.main()
