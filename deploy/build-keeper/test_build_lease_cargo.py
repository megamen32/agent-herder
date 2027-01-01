import json
import os
from pathlib import Path
import selectors
import shutil
import subprocess
import sys
import tempfile
import unittest

import build_lease_cargo as cargo

HERE = Path(__file__).parent


class Policy(unittest.TestCase):
    def test_explicit_and_persistent_commands_are_not_redirected(self):
        for name, cmd, args, env, host, expected in (
            ("cargo", "check", [], {}, "linux", True),
            ("cargo", "test", [], {}, "linux", True),
            ("cargo", "clippy", [], {}, "linux", True),
            ("cargo", "test", [], {}, "darwin", False),
            ("go", "test", [], {}, "linux", False),
            ("cargo", "run", [], {}, "linux", False),
            ("cargo", "build", [], {}, "linux", False),
            ("cargo", "test", ["--no-run"], {}, "linux", False),
            ("cargo", "test", ["--release"], {}, "linux", False),
            ("cargo", "check", ["--profile=release"], {}, "linux", False),
            ("cargo", "check", ["--target-dir", "/real"], {}, "linux", False),
            ("cargo", "check", ["--config=build.target-dir='foo'"], {}, "linux", False),
            ("cargo", "check", ["-Zunstable-options"], {}, "linux", False),
            ("cargo", "test", [], {"CARGO_BUILD_BUILD_DIR": "/real"}, "linux", False),
            ("cargo", "test", [], {"RUSTC_WRAPPER": "/real"}, "linux", False),
        ):
            with self.subTest(name=name, cmd=cmd, args=args, env=env, host=host):
                self.assertEqual(cargo.eligible(name, cmd, args, env, host), expected)

    def test_stable_bounded_cache_and_distinct_cargo_paths(self):
        root = Path("/owned")
        self.assertEqual(cargo.cache_settings(root)["SCCACHE_CACHE_SIZE"], "20G")
        self.assertEqual(cargo.cache_settings(root)["SCCACHE_DIR"], "/owned/sccache")
        self.assertEqual(cargo.cache_settings(root)["SCCACHE_CLIENT_SIDE"], "1")
        self.assertEqual(cargo.scratch_settings(root / "cargo-foo"), {
            "CARGO_TARGET_DIR": "/owned/cargo-foo/target", "CARGO_BUILD_BUILD_DIR": "/owned/cargo-foo/build",
            "CARGO_INCREMENTAL": "0", "TMPDIR": "/owned/cargo-foo/tmp",
        })

    def test_same_device_bind_mount_and_escaped_paths(self):
        scratch = Path("/owned space/cargo-x")
        for encoded, protected in ((r"/owned\040space/cargo-x", True),
                                   (r"/owned\040space/cargo-x/sub", True),
                                   (r"/owned\040space/cargo-xy", False),
                                   (r"/owned\040space", False)):
            self.assertEqual(cargo.mounts_below(scratch, f"20 19 8:1 / {encoded} rw - ext4 /dev/x rw"), protected)


FIXTURE = r"""
import json, os, sys
from pathlib import Path
import subprocess

target, build = (Path(os.environ[key]) for key in ("CARGO_TARGET_DIR", "CARGO_BUILD_BUILD_DIR"))
target.mkdir()
build.mkdir()
(build / "intermediate").touch()
subprocess.run([os.environ["RUSTC_WRAPPER"], "cc", "-c", "lib.c", "-o", str(target / "lib.o")], check=True)

# Report only after the actual command leader exits and this detached child is
# reparented. The test gates its exit through stdin, not an elapsed delay.
parent = os.getpid()
if os.fork() == 0:
    os.setsid()
    while os.getppid() == parent:
        os.sched_yield()
    print(json.dumps({"path": str(target.parent), "build": str(build), "cache": os.environ["SCCACHE_DIR"],
                      "incremental": os.environ["CARGO_INCREMENTAL"]}), flush=True)
    sys.exit(0 if sys.stdin.readline() == "exit\n" else 1)
"""


@unittest.skipUnless(sys.platform == "linux" and shutil.which("sccache") and shutil.which("cc"),
                     "needs Linux, sccache >= 0.23 and cc; does not compile Rust")
class BuildLeasePath(unittest.TestCase):
    def test_two_worktrees_share_cache_and_release_outputs_after_detached_child(self):
        with tempfile.TemporaryDirectory(prefix="lease-") as temp:
            top = Path(temp)
            commands, root, one, two = (top / name for name in ("commands", "cache", "one", "two"))
            for folder in (commands, root, one):
                folder.mkdir(mode=0o700)
            front = top / ".local/bin"
            fixture = commands / "cargo"
            fixture.write_text(f"#!{sys.executable}\n" + FIXTURE)
            fixture.chmod(0o700)
            (one / "lib.c").write_text("int lease_fixture(void) { return 1; }\n")
            for args in (["init", "-q"], ["config", "--local", "buildlease.cargoscratch", str(root)],
                         ["add", "lib.c"], ["-c", "user.name=Fixture",
                         "-c", "user.email=fixture@example.invalid", "-c", "core.hooksPath=/dev/null",
                         "commit", "-qm", "fixture"], ["worktree", "add", "-q", "--detach", str(two)]):
                subprocess.run(["git", *args], cwd=one, check=True, timeout=15)

            env = {key: value for key, value in os.environ.items()
                   if key not in cargo.OUTPUT_ENV | {"BUILD_LEASE_HELD", "BUILD_LEASE_CARGO_SCRATCH"}
                   and not key.startswith("SCCACHE_")}
            env.update(HOME=str(top), PATH=f"{front}:{commands}:{env['PATH']}",
                       BUILD_LEASE_HOST="server-100", BUILD_LEASE_SETTINGS=str(top / "herder.env"),
                       BUILD_LEASE_BOOK=str(top / "book"), BUILD_LEASE_IO="0",
                       BUILD_LEASE_HERDER="/nowhere", BUILD_LEASE_MEMORY="1000", BUILD_LEASE_WAIT="5")
            subprocess.run(["bash", str(HERE / "install.sh"), "deploy", "a" * 40],
                           env=env, check=True, timeout=15)
            self.assertTrue((front / "cargo").is_symlink())
            self.assertIsNone(cargo.configured_root(top, env))
            self.assertEqual(cargo.configured_root(two, {**env, "BUILD_LEASE_CARGO_SCRATCH": ""}), "")
            cache_env = {**env, **cargo.cache_settings(root)}

            def stats(*args):
                return subprocess.run(["sccache", *args], env=cache_env, capture_output=True, check=True, timeout=15).stdout

            receipts = []
            try:
                for cwd in (one, two):
                    with subprocess.Popen(["cargo", "check"], cwd=cwd, env=env, stdin=subprocess.PIPE,
                                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as proc:
                        try:
                            with selectors.DefaultSelector() as ready:
                                ready.register(proc.stdout, selectors.EVENT_READ)
                                self.assertTrue(ready.select(20), "fixture did not publish its receipt")
                                line = proc.stdout.readline()
                            if not line:
                                self.fail(proc.communicate(timeout=10)[1])
                            receipt = json.loads(line)
                            scratch = Path(receipt["path"])
                            self.assertIsNone(proc.poll())
                            self.assertTrue((scratch / "target/lib.o").is_file())
                            self.assertTrue((Path(receipt["build"]) / "intermediate").is_file())
                            self.assertEqual(receipt["incremental"], "0")
                        finally:
                            if not proc.stdin.closed:
                                proc.stdin.write("exit\n")
                                proc.stdin.flush()
                        _, err = proc.communicate(timeout=30)
                        self.assertEqual(proc.returncode, 0, err)
                    self.assertFalse(scratch.exists())
                    self.assertFalse((cwd / "target").exists())
                    receipts.append(receipt)
                self.assertNotEqual(receipts[0]["path"], receipts[1]["path"])
                self.assertEqual({receipt["cache"] for receipt in receipts}, {str(root / "sccache")})
                result = json.loads(stats("--show-stats", "--stats-format=json"))
                self.assertGreaterEqual(sum(result["stats"]["cache_hits"]["counts"].values()), 1, result)
                print("build-lease: 2 worktrees, shared 20G sccache with a hit, both Cargo outputs removed after child exit")
            finally:
                if (root / "cache.sock").exists():
                    stats("--stop-server")


if __name__ == "__main__":
    unittest.main()
