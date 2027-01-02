"""Release channels: pure rules, then one pass of the real bundle through the real installer."""
import configparser
import hashlib
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import release_channel as m  # noqa: E402


class Rules(unittest.TestCase):
    def test_parse_version(self):
        final = float("inf")
        for tag, expected in {
            "v1.2.3": (1, 2, 3, final), "v0.3.0-rc.2": (0, 3, 0, 2),
            "1.2.3": None, "v1.2": None, "v01.2.3": None, "v1.2.3-beta": None,
            "v1.2.3-rc.0": None, "v1.2.3\n": None, "archive/x": None, "dev": None,
        }.items():
            with self.subTest(tag):
                self.assertEqual(m.parse_version(tag), expected)

    def test_check_release(self):
        published = ["dev", "v0.3.0-rc.1", "v0.3.0", "v0.10.0"]
        for tag, on_main, fragment in [
            ("v0.10.1", True, None), ("v0.11.0-rc.1", True, None),
            ("v0.10.1", False, "not in main"), ("0.11", True, "expected vX.Y.Z"),
            ("v0.10.0", True, "already released"), ("v0.9.0", True, "older than the released v0.10.0"),
            ("v0.10.0-rc.1", True, "older than the released v0.10.0"),
        ]:
            with self.subTest(tag=tag, on_main=on_main):
                error = m.check_release(tag, "a", "", on_main, published)
                self.assertIsNone(error) if fragment is None else self.assertIn(fragment, error)

    def test_existing_tag_must_be_the_released_commit(self):
        self.assertIsNone(m.check_release("v0.1.0", "a", "a", True, []))
        self.assertIn("already points to b", m.check_release("v0.1.0", "a", "b", True, []))

    def test_previous_release(self):
        published = ["dev", "v0.3.0-rc.1", "v0.3.0", "v0.4.0-rc.1"]
        for tag, expected in {
            "v0.3.0-rc.1": "", "v0.4.0": "v0.3.0", "v0.4.0-rc.2": "v0.4.0-rc.1", "v0.10.0": "v0.3.0",
        }.items():
            with self.subTest(tag):
                self.assertEqual(m.previous_release(tag, published), expected)

    def test_cap_notes(self):
        self.assertEqual(m.cap_notes("a\nb\n", 4), "a\nb\n")
        self.assertTrue(m.cap_notes("aaa\nbbb\n", 6).startswith("aaa\n\n(The list is cut"))

    def test_dev_decision(self):
        for new, published, descends, expected in [
            ("b", "", False, True), ("b", "a", True, True), ("a", "a", True, False), ("a", "b", False, False),
        ]:
            with self.subTest(new=new, published=published):
                self.assertEqual(m.dev_decision(new, published, descends), expected)


@unittest.skipUnless(sys.platform == "linux" and os.uname().machine == "x86_64", "the installer serves Linux x86_64")
class Installer(unittest.TestCase):
    def test_channels_update_and_rollback(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            home = tmp / "home"

            def publish(place, version):
                binaries, web, out = (tmp / version / name for name in ("bin", "web", "out"))
                for folder in (binaries, web, out):
                    folder.mkdir(parents=True)
                (binaries / "herder-http").write_text(f"#!/bin/sh\necho {version}\n")
                (binaries / "SHA256SUMS").write_text("internal")
                (web / "index.html").write_text(version)
                m.pack(binaries, web, version, "a" * 40, out)
                target = tmp / "releases" / place
                target.parent.mkdir(parents=True, exist_ok=True)
                target.unlink(missing_ok=True)
                target.symlink_to(out)

            def install(*args, ok=True):
                done = subprocess.run(
                    ["sh", str(ROOT / "scripts/install.sh"), *args], capture_output=True, text=True,
                    env={"PATH": os.environ["PATH"], "HOME": str(tmp), "AGENT_HERDER_HOME": str(home),
                         "XDG_CONFIG_HOME": str(home / ".config"),
                         "AGENT_HERDER_RELEASES_URL": f"file://{tmp}/releases"})
                self.assertEqual(done.returncode == 0, ok, done.stdout + done.stderr)
                return done.stdout + done.stderr

            def running():
                return subprocess.run([home / "current/bin/herder-http"], capture_output=True, text=True).stdout.strip()

            publish("latest/download", "v0.3.0")
            publish("download/dev", "dev-1")
            install()
            self.assertEqual(running(), "v0.3.0")
            self.assertEqual((home / "current/web-static/index.html").read_text(), "v0.3.0")
            self.assertFalse((home / "current/bin/SHA256SUMS").exists())
            self.assertTrue((home / "current/start-local.py").is_file())
            self.assertTrue((home / "current/platform_service.py").is_file())
            self.assertEqual(
                (home / "current/build-keeper/build_lease.py").read_bytes(),
                (ROOT / "deploy/build-keeper/build_lease.py").read_bytes(),
            )
            helper_units = home / ".config/systemd/user"
            expected_helpers = {
                "herder-helper-account-guard-copy.service",
                "herder-helper-agent-session-copy.service",
                "herder-helper-account-guard-copy.timer",
                "herder-helper-build-keeper.service",
                "herder-helper-cargo-target-sweep.service",
                "herder-helper-fleet-agent-rules-sync.service",
                "herder-helper-limit-readings.service",
                "herder-helper-limit-watch.service",
                "herder-helper-main-compiles-mail.service",
                "herder-helper-own-links-watch.service",
                "herder-helper-release-reliability.service",
                "herder-helper-agent-session-copy.timer",
                "herder-helper-cargo-target-sweep.timer",
                "herder-helper-fleet-agent-rules-sync.timer",
                "herder-helper-limit-readings.timer",
                "herder-helper-main-compiles-mail.timer",
                "herder-helper-release-reliability.timer",
            }
            self.assertEqual({path.name for path in helper_units.iterdir()}, expected_helpers)
            self.assertTrue((home / "current/helpers/units").is_dir())
            self.assertTrue(all("# Managed by Agent Herder: helper unit" in path.read_text()
                                for path in helper_units.iterdir()))
            self.assertFalse(any("/tmp" in path.read_text() for path in helper_units.iterdir()))
            # systemd 255 supports %h and %E, but not the newer %D.
            # Exercise the installed command with a fictional watcher in
            # both the default and custom user data directories.
            watcher = configparser.ConfigParser(interpolation=None)
            watcher_unit = helper_units / "herder-helper-own-links-watch.service"
            self.assertNotIn("%D", watcher_unit.read_text())
            watcher.read(watcher_unit)
            command = [arg.replace("%h", str(tmp)).replace("%E", str(home / ".config"))
                       for arg in shlex.split(watcher["Service"]["ExecStart"])]
            for data_home in (None, tmp / "custom data"):
                data = (data_home or tmp / ".local/share") / "agent-herder/helpers/own-links-watch"
                data.mkdir(parents=True)
                (data / "watch.py").write_text(
                    "import pathlib, sys\nprint(pathlib.Path.cwd())\n"
                    "print('fixture stderr', file=sys.stderr)\n")
                watcher_env = {"PATH": os.environ["PATH"], "HOME": str(tmp)}
                if data_home is not None:
                    watcher_env["XDG_DATA_HOME"] = str(data_home)
                subprocess.run(command, cwd=tmp, env=watcher_env, check=True, capture_output=True, text=True)
                self.assertCountEqual((data / "watch.log").read_text().splitlines(),
                                      [str(data), "fixture stderr"])
            self.assertIn("already installed", install())

            install("--channel", "dev")
            self.assertEqual(running(), "dev-1")
            publish("download/dev", "dev-2")
            install()  # the channel is remembered
            self.assertEqual(running(), "dev-2")
            install("--rollback")
            self.assertEqual(running(), "dev-1")

            bundle = tmp / "releases/download/dev" / m.bundle_name()
            bundle.write_bytes(bundle.read_bytes() + b"x")
            self.assertIn("checksum mismatch", install(ok=False))
            self.assertEqual(running(), "dev-1")
            self.assertIn("unknown channel", install("--channel", "beta", ok=False))
            self.assertEqual([p.name for p in home.glob(".*")], [".config"])

            recorded = (tmp / "releases/latest/download" / (m.bundle_name() + ".sha256")).read_text().split()[0]
            stable = (tmp / "releases/latest/download" / m.bundle_name()).read_bytes()
            self.assertEqual(recorded, hashlib.sha256(stable).hexdigest())


class MacReleaseInstaller(unittest.TestCase):
    def test_rollback_refuses_missing_or_incomplete_previous_release(self):
        # No remote downloads or harnesses: the two symlinks model a retained
        # release and a previously installed version that was cleaned up.
        with tempfile.TemporaryDirectory() as directory:
            tmp=Path(directory)
            home=tmp/"home"
            current=home/"releases/dev-current"
            previous=home/"releases/dev-previous"
            current.mkdir(parents=True)
            (current/"VERSION").write_text("dev-current\n")
            (home/"current").symlink_to("releases/dev-current")
            (home/"previous").symlink_to("releases/dev-previous")
            fake=tmp/"tools";fake.mkdir()
            uname=fake/"uname"
            uname.write_text('#!/bin/sh\ncase "$1" in -s) echo Darwin;; -m) echo arm64;; *) exit 1;; esac\n')
            uname.chmod(0o755)
            env={"PATH":str(fake)+":"+os.environ["PATH"],"HOME":str(tmp),
                 "AGENT_HERDER_HOME":str(home)}
            def rollback():
                return subprocess.run(["sh",str(ROOT/"scripts/install.sh"),"--rollback"],
                    capture_output=True,text=True,env=env)
            def assert_preserved():
                result=rollback()
                self.assertNotEqual(result.returncode,0,result.stdout+result.stderr)
                self.assertIn("previous version",result.stderr)
                self.assertEqual(os.readlink(home/"current"),"releases/dev-current")
                self.assertEqual(os.readlink(home/"previous"),"releases/dev-previous")
                self.assertEqual((home/"current/VERSION").read_text().strip(),"dev-current")
            assert_preserved()
            previous.mkdir()
            assert_preserved()  # Directory alone is not a completed release.
            (previous/"VERSION").write_text("different-version\n")
            assert_preserved()
            (previous/"VERSION").write_text("dev-previous\n")
            result=rollback()
            self.assertEqual(result.returncode,0,result.stdout+result.stderr)
            self.assertEqual((home/"current/VERSION").read_text().strip(),"dev-previous")
            self.assertEqual(os.readlink(home/"previous"),"releases/dev-current")

    def test_exact_source_mac_bundle_and_stale_release_preservation(self):
        target="aarch64-apple-darwin"
        sha="a"*40
        newer="b"*40
        with tempfile.TemporaryDirectory() as directory:
            tmp=Path(directory)
            home=tmp/"home"
            out=tmp/"releases/download/dev"
            out.mkdir(parents=True)
            fake=tmp/"tools"
            fake.mkdir()
            uname=fake/"uname"
            uname.write_text("#!/bin/sh\ncase \"$1\" in -s) echo Darwin;; -m) echo arm64;; *) exit 1;; esac\n")
            uname.chmod(0o755)
            binaries=tmp/"bin"; binaries.mkdir()
            (binaries/"herder-http").write_text("#!/bin/sh\necho fixture\n")
            web=tmp/"web";web.mkdir()
            (web/"index.html").write_text("fixture")
            m.pack(binaries,web,"dev-a",sha,out)  # Linux release publishes canonical source marker.
            m.pack(binaries,web,"dev-a",sha,out,target=target)
            self.assertTrue((out/m.bundle_name(target,sha)).is_file())
            self.assertEqual((out/"SOURCE_SHA").read_text().strip(),sha)

            def install(*args,ok=True):
                result=subprocess.run(["sh",str(ROOT/"scripts/install.sh"),*args],
                    capture_output=True,text=True,env={"PATH":str(fake)+":"+os.environ["PATH"],
                    "HOME":str(tmp),"AGENT_HERDER_HOME":str(home),
                    "AGENT_HERDER_RELEASES_URL":f"file://{tmp}/releases"})
                self.assertEqual(result.returncode==0,ok,result.stdout+result.stderr)
                return result.stdout+result.stderr
            install("--channel","dev")
            self.assertEqual((home/"current/SOURCE_SHA").read_text().strip(),sha)
            # New Linux release, only the old Mac asset exists: no stale install.
            m.pack(binaries,web,"dev-b",newer,out)
            self.assertIn("cannot download",install(ok=False))
            self.assertEqual((home/"current/SOURCE_SHA").read_text().strip(),sha)
            m.pack(binaries,web,"dev-b",newer,out,target=target)
            # A misbound checksum can verify another downloaded file rather
            # than the archive. Do not advance current on that partial proof.
            checksum=out/(m.bundle_name(target,newer)+".sha256")
            valid_checksum=checksum.read_bytes()
            marker_digest=hashlib.sha256((out/"SOURCE_SHA").read_bytes()).hexdigest()
            for invalid_checksum in (
                f"{marker_digest}  SOURCE_SHA\n".encode(),
                valid_checksum + f"{marker_digest}  SOURCE_SHA\n".encode(),
                f"{'0'*64}  {m.bundle_name(target,newer)}\n".encode(),
            ):
                checksum.write_bytes(invalid_checksum)
                self.assertIn("checksum",install(ok=False))
                self.assertEqual((home/"current/SOURCE_SHA").read_text().strip(),sha)
                self.assertEqual([p.name for p in home.glob(".*")],[])
            checksum.write_bytes(valid_checksum)
            install()
            self.assertEqual((home/"current/SOURCE_SHA").read_text().strip(),newer)
            install("--rollback")
            self.assertEqual((home/"current/SOURCE_SHA").read_text().strip(),sha)
            self.assertEqual([p.name for p in home.glob(".*")],[])


if __name__ == "__main__":
    unittest.main()
