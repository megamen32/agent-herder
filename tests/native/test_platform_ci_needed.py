"""Linux-first platform selector: exact Git endpoints, no runners or builds."""
import importlib.util
import pathlib
import subprocess
import tempfile
import unittest

ROOT=pathlib.Path(__file__).resolve().parents[2]
spec=importlib.util.spec_from_file_location('platform_ci_needed',ROOT/'scripts/platform-ci-needed.py')
m=importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)


class PlatformCI(unittest.TestCase):
    def test_batch_base_manifest_validation_without_io(self):
        sha = "a" * 40
        member = [1, sha]
        valid = {"base": sha, "group": [member], "rest": [], "probe": None}
        self.assertEqual(m.batch_base(m.BATCH_MARKER + __import__("json").dumps(valid)), sha)

        cases = (
            ("base", 7), ("base", "not-a-sha"),
            ("group", [[0, sha]]), ("group", [[1, "bad"]]),
            ("rest", ["not-a-member-list"]), ("rest", [[[1, "bad"]]]),
            ("probe", [0, sha]), ("probe", [1, "bad"]),
        )
        for field, value in cases:
            with self.subTest(field=field, value=value):
                invalid = dict(valid)
                invalid[field] = value
                with self.assertRaises(ValueError):
                    m.batch_base(m.BATCH_MARKER + __import__("json").dumps(invalid))
        with self.assertRaises(ValueError):
            m.batch_base("not a batch manifest")

    def test_normal_ui_docs_and_linux_native_stay_linux_only(self):
        for changed in (['src/web-ui/quota.tsx'], ['docs/release-channels.md'],
                        ['crates/herder/src/process/linux.rs'], ['crates/herder-http/src/lib.rs']):
            self.assertEqual(m.selection(changed), (False,False,False),changed)

    def test_darwin_scope_and_native_load_watch_target_only_affected_crate(self):
        self.assertEqual(m.selection(['crates/herder/src/process/darwin/launch.rs']), (True,True,False))
        self.assertEqual(m.selection(['crates/herder/tests/process_supervision/platform.rs']), (True,True,False))
        self.assertEqual(m.selection(['crates/load-watch/src/macos.rs']), (True,False,True))
        self.assertEqual(m.selection(['scripts/install.sh']), (True,False,False))

    def test_new_platform_code_in_shared_source_not_missed(self):
        self.assertEqual(m.selection(['src/new.ts'], platform_patch=True),(True,False,False))
        self.assertEqual(m.selection(['crates/herder/src/new.rs'], herder_patch=True),(True,True,False))
        self.assertEqual(m.selection(['crates/load-watch/src/new.rs'], watch_patch=True),(True,False,True))
        self.assertTrue(m.has_platform_patch('@@\n+#\u005bcfg(target_os = "macos")\u005d\n'))
        self.assertTrue(m.has_platform_patch('@@\n- if process.platform === "darwin"\n'))
        self.assertFalse(m.has_platform_patch('--- a/macos.rs\n+++ b/macos.rs\n@@\n+linux_only()\n'))

    def test_inputs_and_workflow_changes_fail_closed_full(self):
        for paths in (['.github/workflows/macos.yml'],['scripts/platform-ci-needed.py'],
                      ['Cargo.lock'],['.cargo/config.toml']):
            self.assertEqual(m.selection(paths),(True,True,True))
        self.assertEqual(m.selection(['package-lock.json']),(True,False,False))

    def test_full_ci_events_and_unavailable_diff(self):
        for event,ref,payload in [
            ('schedule','refs/heads/main',{}),
            ('workflow_dispatch','refs/heads/main',{}),
            ('push','refs/tags/v1.2.3',{}),
            ('pull_request','refs/pull/1/merge',{'pull_request':{'labels':[{'name':'full-ci'}]}}),
            ('push','refs/heads/main',{'before':'invalid','after':'invalid'}),
        ]:
            with self.subTest(event=event,ref=ref):
                self.assertEqual(m.decide(event,ref,payload),(True,True,True))

    def test_a_batch_asks_for_a_mac_only_by_its_files(self):
        label=[{'name':'full-ci'}]
        own={'full_name':'owner/project'}
        hand={'labels':label,'head':{'ref':'agent/thread','repo':own},
              'base':{'repo':own},'body':'Batch\n\nJoins: #12, #14'}
        for pr,wanted in [
            ({'labels':label},True),
            ({'labels':label,'head':{'ref':'x'}},True),
            ({'labels':[]},False),
            (hand,False),
            ({**hand,'head':{'ref':'agent/thread','repo':{'full_name':'fork/project'}}},True),
            ({**hand,'body':'Mentions Joins: #12 in prose'},True),
        ]:
            with self.subTest(pr=pr):
                self.assertEqual(m.forced(pr),wanted)
                self.assertEqual(m.archive_for('pull_request',{'pull_request':pr}),wanted)
        self.assertTrue(m.archive_for('push',{}))
        self.assertFalse(m.archive_for('push',{'ref':'refs/heads/integration'}))

    def test_architecture_policy(self):
        self.assertEqual(m.targets_for('push','refs/heads/main',{}),[m.ARM])
        self.assertEqual(m.targets_for('push','refs/heads/main',{},intel=True),[m.ARM,m.X86])
        self.assertEqual(m.targets_for('push','refs/tags/v1.2.3',{}),[m.ARM,m.X86])
        self.assertEqual(m.targets_for('schedule','refs/heads/main',{'schedule':'27 3 * * *'}),[m.ARM])
        self.assertEqual(m.targets_for('schedule','refs/heads/main',{'schedule':m.WEEKLY_INTEL}),[m.X86])
        self.assertEqual(m.targets_for('workflow_dispatch','refs/heads/main',{'inputs':{'architecture':'intel'}}),[m.X86])
        self.assertEqual(m.targets_for('pull_request','refs/pull/1/merge',{'pull_request':{'labels':[{'name':'full-ci'}]}}),[m.ARM,m.X86])

    def test_existing_workflow_gate_and_internal_artifact(self):
        mac=(ROOT/'.github/workflows/macos.yml').read_text()
        routing=(ROOT/'.github/workflows/routing.yml').read_text()
        self.assertIn("tags: ['v[0-9]*']",mac)
        self.assertIn("needs.select.outputs.macos == 'true'",mac)
        self.assertIn("fromJSON(needs.select.outputs.targets)",mac)
        self.assertIn("runs-on: ubuntu-latest",mac)
        self.assertIn("scripts/platform-ci-needed.py",mac)
        self.assertIn("native_herder:",routing)
        self.assertIn("python3 -m unittest discover -s tests/native -p test_macos_release_receipt.py",routing)
        native_script=(ROOT/'scripts/macos-native-check.sh').read_text()
        pack=routing.index("bash scripts/macos-native-check.sh build")
        native=routing.index("bash scripts/macos-native-check.sh test",pack)
        self.assertIn("python3 scripts/package_macos.py",native_script)
        self.assertIn('cargo test --profile "$PROFILE" --locked --target',native_script)
        upload=routing.index("uses: actions/upload-artifact@v4",native)
        self.assertLess(pack,native)
        verify = routing.index("name: Verify native macOS release tests",pack)
        self.assertLess(pack,verify)
        self.assertLess(verify,native)
        self.assertLess(native,upload)
        self.assertIn("inputs.macos_target == 'x86_64-apple-darwin' && 120 || inputs.macos_target != '' && 60 || 15",routing)
        self.assertIn('HERDER_RELEASE_VERSION="dev-$SOURCE_SHA"',native_script)
        self.assertIn('test "$SOURCE_SHA" = "$(git rev-parse "$EXPECTED_SHA^{commit}")"',native_script)
        self.assertIn('CARGO_TARGET_DIR: ${{ github.workspace }}/target-rust-core',routing[verify:upload])
        self.assertIn("if-no-files-found: error",routing[upload:])
        self.assertIn("inputs.macos_archive && 'release' || 'dev'",routing[verify:upload])
        self.assertIn("archive: ${{ steps.platform.outputs.archive }}",mac)
        self.assertIn("macos_archive: ${{ needs.select.outputs.archive == 'true' }}",mac)
        self.assertNotIn("continue-on-error:",routing)
        self.assertNotIn("gh release",routing)
        # Ordinary Linux caller supplies only os, so pack remains off.
        self.assertIn("macos_target:\n        type: string\n        default: ''",routing)

    def test_real_git_old_and_new_paths_and_content(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo=pathlib.Path(tmp)
            def git(*args):
                return subprocess.check_output(['git','-C',tmp,*args],text=True).strip()
            git('init','-q','-b','main')
            git('config','user.name','fixture');git('config','user.email','fixture@example.test')
            (repo/'src').mkdir()
            (repo/'src'/'ordinary.ts').write_text('const n = 1;\n')
            git('add','.');git('commit','-qm','base')
            base=git('rev-parse','HEAD')
            (repo/'src'/'ordinary.ts').write_text('const n = 2;\n')
            git('commit','-qam','ordinary')
            ordinary=git('rev-parse','HEAD')
            self.assertEqual(m.decide('push','refs/heads/main',{'before':base,'after':ordinary},cwd=repo),
                             (True,True,True))
            (repo/'src'/'ordinary.ts').write_text('const n = process.platform === "darwin";\n')
            git('commit','-qam','platform')
            affected=git('rev-parse','HEAD')
            pr={'pull_request':{'base':{'sha':ordinary},'head':{'sha':affected},'labels':[]}}
            self.assertEqual(m.decide('pull_request','refs/pull/1/merge',pr,cwd=repo),(True,False,False))
            (repo/'src'/'ordinary.ts').write_text('const n = process.platform === "darwin";\nconst body = 2;\n')
            git('commit','-qam','change in platform file')
            changed=git('rev-parse','HEAD')
            self.assertEqual(m.decide('push','refs/heads/main',{'before':affected,'after':changed},cwd=repo),
                             (True,True,True))
            affected=changed
            (repo/'src'/'ordinary.ts').write_text('const n = 2;\n')
            git('commit','-qam','remove platform code')
            self.assertEqual(m.decide('push','refs/heads/main',{'before':affected,'after':git('rev-parse','HEAD')},cwd=repo),
                             (True,True,True))


if __name__=='__main__':
    unittest.main()
