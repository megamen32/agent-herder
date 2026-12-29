import importlib.util
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("linux_driver", Path(__file__).with_name("rollout-recovery-linux.py"))
driver = importlib.util.module_from_spec(spec)
spec.loader.exec_module(driver)


class LinuxDriverTest(unittest.TestCase):
    def test_successor_preserves_profile_and_scope(self):
        before = {"core": "/old/herder_native_stdio", "coreSha256": "old"}
        raw = (b'AGENT_HERDER_LOCAL_RECOVERY_CORE="/old/herder_native_stdio"\n'
               b'AGENT_HERDER_LOCAL_RECOVERY_CORE_SHA256="old"\n'
               b'AGENT_HERDER_LOCAL_RECOVERY_PROFILE="/existing-owner.json"\n'
               b'AGENT_HERDER_LOCAL_RECOVERY_INSTANCE_WIDE=true\n')
        after = driver.successor_env(raw, before, Path("/new/herder_native_stdio"), "new")
        self.assertEqual(after, raw.replace(b'"/old/', b'"/new/').replace(b'"old"', b'"new"'))
        with self.assertRaisesRegex(RuntimeError, "owner_env_cas_mismatch"):
            driver.successor_env(raw + raw, before, Path("/new/herder_native_stdio"), "new")

    def test_dropin_cas_and_restore(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "dropin"
            path.write_bytes(b"old")
            with self.assertRaisesRegex(RuntimeError, "dropin_cas_mismatch"):
                driver.publish_dropin(path, driver.digest(b"drifted"), b"new")
            self.assertEqual(path.read_bytes(), b"old")
            driver.publish_dropin(path, driver.digest(b"old"), b"new")
            driver.publish_dropin(path, driver.digest(b"new"), b"old")
            self.assertEqual(path.read_bytes(), b"old")

    def test_dropin_scope(self):
        root = Path("/tmp/example")
        good = root / "versions" / ("a" * 40) / "owner.env"
        self.assertEqual(driver.parse_binding(f"[Service]\nEnvironmentFile={good}\n".encode(), root), good)
        with self.assertRaisesRegex(RuntimeError, "unexpected_owner_env"):
            driver.parse_binding(b"[Service]\nEnvironmentFile=/tmp/foreign/owner.env\n", root)


if __name__ == "__main__":
    unittest.main()
