import os, subprocess, tempfile, unittest
from pathlib import Path


HERE = Path(__file__).parent


class RolloutInstall(unittest.TestCase):
    def test_rollout_sets_own_links_leaves_foreign_files_and_switch_removes_own_links(self):
        with tempfile.TemporaryDirectory() as folder:
            home = Path(folder)
            (home / ".local/bin").mkdir(parents=True)
            (home / "bin").mkdir()
            (home / ".config/agent-herder").mkdir(parents=True)
            foreign = home / ".local/bin/go"
            foreign.symlink_to("/bin/true")
            legacy = home / ".local/bin/cargo"
            old = home / "agents-projects/build-keeper/build_lease.py"
            old.parent.mkdir(parents=True)
            old.write_text("legacy")
            legacy.symlink_to(old)
            env = {**os.environ, "HOME": str(home), "BUILD_LEASE_HOST": "roomhacker-server-100"}
            script = HERE / "install.sh"
            subprocess.run(["bash", str(script), "sync"], env=env, check=True, capture_output=True, text=True)
            self.assertTrue((home / ".local/bin/cargo").is_symlink())
            self.assertNotEqual(os.path.realpath(legacy), str(old))
            self.assertEqual(foreign.resolve(), Path(os.path.realpath("/bin/true")))
            (home / ".config/agent-herder/herder.env").write_text("BUILD_LEASE_ENABLED=0\n")
            subprocess.run(["bash", str(script), "sync"], env=env, check=True, capture_output=True, text=True)
            self.assertFalse((home / ".local/bin/cargo").exists())
            self.assertEqual(foreign.resolve(), Path(os.path.realpath("/bin/true")))

    def test_machine_data_keeps_k3s_build_hosts_off(self):
        for host in ("roomhacker-server-88", "server-44"):
            with self.subTest(host=host), tempfile.TemporaryDirectory() as folder:
                home = Path(folder)
                (home / ".local/bin").mkdir(parents=True)
                env = {**os.environ, "HOME": str(home), "BUILD_LEASE_HOST": host}
                subprocess.run(["bash", str(HERE / "install.sh"), "sync"], env=env, check=True, capture_output=True, text=True)
                self.assertFalse((home / ".local/bin/cargo").exists())


if __name__ == "__main__":
    unittest.main()
