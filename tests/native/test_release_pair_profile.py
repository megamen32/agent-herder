#!/usr/bin/env python3
"""The compatibility stand must obey each release's own protected profile layout."""
from contextlib import ExitStack
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import release_pair


def executable(path, source):
    path.write_text("#!/usr/bin/python3\n" + source)
    path.chmod(0o700)


class ReleasedProfileFixture(unittest.TestCase):
    def test_each_bootstrap_supplies_the_profile_directory_for_its_binary(self):
        with tempfile.TemporaryDirectory() as scratch, ExitStack() as stack:
            root = Path(scratch)
            nodes = []
            for name, directory in [("release", "authority-v1"), ("candidate", "authority-v2")]:
                bins = root / (name + "-bin")
                bins.mkdir()
                executable(bins / "ahap-owner-bootstrap", f"""
import json, sys
from pathlib import Path
authority = Path(sys.argv[1]) / {directory!r}
authority.mkdir(mode=0o700)
seed = dict(database=str(authority / "state.db"), gate=str(authority / "gate"),
            generation="fixture", profile_seed=str(authority / "seed.json"))
for path in (seed["database"], seed["gate"]):
    Path(path).touch(mode=0o600)
Path(seed["profile_seed"]).write_text(json.dumps(seed))
print(json.dumps(seed))
""")
                executable(bins / "herder_zcode_ahap", "raise AssertionError('not a live adapter')\n")
                executable(bins / "herder-http", """
import json, sys
from pathlib import Path
config = Path(sys.argv[sys.argv.index("--trusted-owner-profile") + 1])
profile = json.loads(config.read_text())
assert config.parent == Path(profile["database"]).parent, "profile must be beside database"
assert config.parent == Path(profile["gate"]).parent, "profile must be beside gate"
assert config.parent.stat().st_mode & 0o077 == 0
assert config.stat().st_mode & 0o077 == 0
assert "profile_seed" not in profile
assert profile["generation"] == "fixture"
assert profile["owner"]["kind"] == "zcode"
Path("profile-receipt.json").write_text(json.dumps({"profile": str(config)}))
""")
                nodes.append(release_pair.Node(root / name, bins, name))

            # Real fake executables enforce the released trust boundary. They
            # terminate successfully instead of opening an HTTP listener.
            def wait_for_fake(_port, process):
                self.assertEqual(process.wait(timeout=10), 0)

            old, new = nodes
            with patch.object(release_pair, "wait_for_port", side_effect=wait_for_fake), \
                 patch.object(release_pair, "free_port", return_value=12345):
                old.start(stack, SimpleNamespace(base="http://fixture.invalid"), new)
                new.start(stack, SimpleNamespace(base="http://fixture.invalid"), old)
            for node, directory in [(old, "authority-v1"), (new, "authority-v2")]:
                receipt = json.loads((node.root / "profile-receipt.json").read_text())
                self.assertEqual(Path(receipt["profile"]).parent,
                                 node.root / "herder-owner-home" / directory)


if __name__ == "__main__":
    unittest.main()
