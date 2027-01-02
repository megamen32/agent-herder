"""Synthetic release artifact selection and promotion, no GitHub access."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT=Path(__file__).resolve().parents[2]
sys.path.insert(0,str(ROOT/"scripts"))
import release_channel
import macos_release_receipt
import package_macos

SHA="a"*40
TARGET="aarch64-apple-darwin"
VERSION="0.3.0-dev.3472+aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

class ReceiptTests(unittest.TestCase):
    def stage(self,tmp):
        binaries=tmp/"bin";binaries.mkdir()
        (binaries/"herder-http").write_text("fixture")
        web=tmp/"web";web.mkdir()
        (web/"index.html").write_text("fixture")
        artifact=tmp/"artifact";artifact.mkdir()
        release_channel.pack(binaries,web,VERSION,SHA,artifact,target=TARGET)
        return artifact

    def test_artifact_binds_target_source_and_checksum(self):
        with tempfile.TemporaryDirectory() as directory:
            tmp=Path(directory);artifact=self.stage(tmp)
            result=macos_release_receipt.receipt(artifact,SHA)
            self.assertEqual((result["tag"],result["version"],result["target"]),("dev",VERSION,TARGET))
            with self.assertRaises(ValueError):
                macos_release_receipt.receipt(artifact,"b"*40)
            archive=artifact/result["archive"]
            archive.write_bytes(archive.read_bytes()+b"x")
            with self.assertRaises(ValueError):
                macos_release_receipt.receipt(artifact,SHA)
        self.assertEqual(package_macos.native_target("Darwin","arm64"),TARGET)
        self.assertEqual(package_macos.native_target("Darwin","x86_64"),"x86_64-apple-darwin")
        self.assertIsNone(package_macos.native_target("Linux","x86_64"))

    def test_a_pull_request_checks_the_same_binaries_without_a_release_build(self):
        build,check=(package_macos.cargo_commands(TARGET,only) for only in (False,True))
        self.assertEqual({tuple(args[:3]) for args in build},{("cargo","build","--release")})
        self.assertEqual({tuple(args[:3]) for args in check},{("cargo","check","--locked")})
        self.assertEqual([args[3:] for args in build],[args[2:] for args in check])

    def test_promotion_refuses_pr_and_stale_release_then_uploads_only_exact_pair(self):
        with tempfile.TemporaryDirectory() as directory:
            tmp=Path(directory);artifact=self.stage(tmp)
            tool=tmp/"tools";tool.mkdir()
            fake=tool/"gh"
            fake.write_text("""#!/usr/bin/env python3
import json,os,sys,shutil
from pathlib import Path
a=sys.argv[1:];root=Path(os.environ['FAKE_ROOT'])
sha=os.environ['FAKE_SHA'];target='aarch64-apple-darwin'
if a[:1]==['api'] and a[1].endswith('/artifacts'):
 print('macos-release-'+target)
elif a[:1]==['api']:
 print(json.dumps({'name':'macOS checks','conclusion':'success',
   'head_repository':{'full_name':'owner/project'},
   'event':os.environ['FAKE_EVENT'],'head_sha':sha}))
elif a[:2]==['run','download']:
 dest=Path(a[a.index('-D')+1])
 for p in (root/'artifact').iterdir(): shutil.copy(p,dest/p.name)
elif a[:2]==['release','download']:
 dest=Path(a[a.index('-D')+1])
 (dest/'SOURCE_SHA').write_text(os.environ['FAKE_RELEASE_SHA']+'\\n')
 (dest/'VERSION').write_text('0.3.0-dev.3472+aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\\n')
elif a[:2]==['release','view']:
 if 'name' in a: print('dev '+os.environ['FAKE_RELEASE_SHA'])
elif a[:2]==['release','upload']:
 (root/'uploaded').write_text(json.dumps(a))
else: raise SystemExit('unexpected synthetic gh call: '+str(a))
""")
            fake.chmod(0o755)
            def run(event,release_sha):
                return subprocess.run(["bash",str(ROOT/"scripts/promote_macos_release.sh")],
                    cwd=ROOT,env={**os.environ,"PATH":str(tool)+":"+os.environ["PATH"],
                    "FAKE_ROOT":str(tmp),"FAKE_SHA":SHA,"FAKE_EVENT":event,
                    "FAKE_RELEASE_SHA":release_sha,"GH_REPO":"owner/project",
                    "TRIGGER_WORKFLOW":"","MANUAL_RUN":"123"},capture_output=True,text=True)
            for event,release_sha in (("pull_request",SHA),("push","b"*40)):
                result=run(event,release_sha)
                self.assertEqual(result.returncode,0,result.stdout+result.stderr)
                self.assertFalse((tmp/"uploaded").exists())
            result=run("push",SHA)
            self.assertEqual(result.returncode,0,result.stdout+result.stderr)
            args=json.loads((tmp/"uploaded").read_text())
            self.assertEqual(args[:3],["release","upload","dev"])
            self.assertEqual(Path(args[3]).name,release_channel.bundle_name(TARGET,SHA))
            self.assertEqual(Path(args[4]).name,release_channel.bundle_name(TARGET,SHA)+".sha256")
            self.assertNotIn("--clobber",args)

if __name__=="__main__":
    unittest.main()
