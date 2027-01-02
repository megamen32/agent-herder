import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


HERE = Path(__file__).parent
SHA = "a" * 40
ROLLOUT = HERE.parent / "fleet/rollout-rust-http.py"


@unittest.skipUnless(sys.platform == "linux", "the rollout installs Linux build wrappers only")
class RolloutInstall(unittest.TestCase):
    def test_rollout_sets_links_leaves_foreign_files_and_switch_removes_own_links(self):
        with tempfile.TemporaryDirectory() as folder:
            home = Path(folder)
            bin_dir = home / ".local/bin"
            bin_dir.mkdir(parents=True)
            (home / ".config/agent-herder").mkdir(parents=True)
            foreign = bin_dir / "go"
            foreign.symlink_to(home / "other/deploy/build-keeper/build_lease.py")
            regular = bin_dir / "npm"
            regular.write_text("not herder")
            cargo = bin_dir / "cargo"
            old = home / "agents-projects/build-keeper/build_lease.py"
            cargo.symlink_to(old)  # migrate even when the previous checkout is gone
            env = {**os.environ, "HOME": str(home), "BUILD_LEASE_HOST": "roomhacker-server-100"}
            env.pop("BUILD_LEASE_SETTINGS", None)

            def run(script, *args):
                subprocess.run(["bash", str(script), *args], env=env, check=True, capture_output=True, text=True)

            # Test the actual post-rollout hook with a checkout that has changed
            # since CI built the new release.
            repo = home / "repo"
            payload = repo / "deploy/build-keeper"
            payload.mkdir(parents=True)
            for name in ("install.sh", "build_lease.py", "build_lease_disk.py",
                         "build_lease_cargo.py", "build_lease_remote.py", "machines.json"):
                shutil.copyfile(HERE / name, payload / name)

            def git(*args):
                return subprocess.check_output(["git", "-C", str(repo), *args], env=env, text=True).strip()

            git("init", "-q")
            git("add", "deploy")
            git("-c", "user.name=Rollout", "-c", "user.email=rollout@example.invalid", "commit", "-qm", "Release")
            release_sha = git("rev-parse", "HEAD")
            (payload / "build_lease.py").write_text("different worktree contents")
            subprocess.run(
                [sys.executable, "-c",
                 "import pathlib, runpy, sys; sync = runpy.run_path(sys.argv[1])['sync_build_lease']; "
                 "sys.exit(sync(pathlib.Path(sys.argv[2]), sys.argv[3]))",
                 str(ROLLOUT), str(repo), release_sha],
                env=env, check=True, capture_output=True, text=True,
            )
            installed = home / ".local/share/agent-herder/build-lease/active"
            target = installed / "build_lease.py"
            self.assertEqual(cargo.resolve(), target.resolve())
            self.assertEqual(target.read_bytes(), (HERE / "build_lease.py").read_bytes())
            for helper in ("build_lease_cargo.py", "build_lease_remote.py"):
                self.assertEqual((installed / helper).read_bytes(), (HERE / helper).read_bytes())
            self.assertEqual(installed.readlink(), Path("releases") / release_sha)
            self.assertEqual((bin_dir / "pytest").resolve(), target.resolve())
            self.assertEqual(foreign.readlink(), home / "other/deploy/build-keeper/build_lease.py")
            self.assertEqual(regular.read_text(), "not herder")
            # The installed wrapper must start: everything it imports is installed beside it.
            started = subprocess.run([sys.executable, str(target)], env=env, capture_output=True, text=True, timeout=30)
            self.assertNotIn("ModuleNotFoundError", started.stderr)

            settings = home / ".config/agent-herder/herder.env"
            settings.write_text("BUILD_LEASE_ENABLED=0\n")
            run(installed / "install.sh", "sync")
            self.assertFalse(cargo.is_symlink())
            self.assertFalse((bin_dir / "pytest").is_symlink())
            self.assertTrue(foreign.is_symlink())
            self.assertEqual(regular.read_text(), "not herder")

            # Server-100 also has a user-installed pytest, with ~/bin available
            # for the wrapper. Turning the switch back on must not replace it.
            pytest = bin_dir / "pytest"
            pytest.write_text("#!/bin/sh\nprintf 'real pytest\\n'\n")
            pytest.chmod(0o755)
            legacy_pytest = home / "bin/pytest"
            env["PATH"] = os.pathsep.join((str(legacy_pytest.parent), str(bin_dir), env["PATH"]))
            settings.write_text("BUILD_LEASE_ENABLED=1\n")
            run(installed / "install.sh", "sync")
            self.assertEqual(cargo.resolve(), target.resolve())
            self.assertEqual(legacy_pytest.resolve(), target.resolve())
            self.assertFalse(pytest.is_symlink())

            settings.write_text("BUILD_LEASE_ENABLED=0\n")
            run(installed / "install.sh", "sync")
            self.assertFalse(legacy_pytest.is_symlink())
            self.assertEqual(subprocess.check_output(["pytest"], env=env, text=True), "real pytest\n")

    def test_machine_data_keeps_k3s_and_unknown_hosts_off(self):
        for host in ("roomhacker-server-88", "server-44", "unlisted"):
            with self.subTest(host=host), tempfile.TemporaryDirectory() as folder:
                home = Path(folder)
                settings = home / ".config/agent-herder/herder.env"
                settings.parent.mkdir(parents=True)
                settings.write_text("BUILD_LEASE_ENABLED=1\n")
                legacy = home / ".local/bin/cargo"
                legacy.parent.mkdir(parents=True)
                legacy.symlink_to(home / "agents-projects/build-keeper/build_lease.py")
                env = {**os.environ, "HOME": str(home), "BUILD_LEASE_HOST": host}
                env.pop("BUILD_LEASE_SETTINGS", None)
                subprocess.run(["bash", str(HERE / "install.sh"), "deploy", SHA], env=env, check=True, capture_output=True, text=True)
                self.assertFalse(legacy.is_symlink())


if __name__ == "__main__":
    unittest.main()
