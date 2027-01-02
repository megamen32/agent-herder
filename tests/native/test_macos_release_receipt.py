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
VERSION="dev-20261229.0100-aaaaaaaa"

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
import hashlib,json,os,sys,shutil
from pathlib import Path
a=sys.argv[1:];root=Path(os.environ['FAKE_ROOT'])
sha=os.environ['FAKE_SHA'];target='aarch64-apple-darwin'
archive='agent-herder-'+target+'-'+sha+'.tar.gz'
with (root/'calls').open('a') as log: log.write(json.dumps(a)+'\\n')
if a[:1]==['api'] and a[1].endswith('/artifacts'):
 if not os.environ.get('FAKE_NO_ARTIFACT'): print('macos-release-'+target)
elif a[:1]==['api']:
 print(json.dumps({'name':os.environ.get('FAKE_RUN_NAME','macOS checks'),
   'conclusion':os.environ.get('FAKE_CONCLUSION','success'),
   'head_repository':{'full_name':os.environ.get('FAKE_RUN_REPO','owner/project')},
   'event':os.environ['FAKE_EVENT'],'head_sha':sha}))
elif a[:2]==['run','download']:
 dest=Path(a[a.index('-D')+1])
 for p in (root/'artifact').iterdir(): shutil.copy(p,dest/p.name)
 if os.environ.get('FAKE_CORRUPT'):
  with (dest/archive).open('ab') as corrupted: corrupted.write(b'corrupt')
elif a[:2]==['release','download']:
 dest=Path(a[a.index('-D')+1])
 marker=root/'proof-count'
 count=int(marker.read_text())+1 if marker.exists() else 1
 marker.write_text(str(count))
 release_sha='b'*40 if count>1 and os.environ.get('FAKE_DRIFT') else os.environ['FAKE_RELEASE_SHA']
 (dest/'SOURCE_SHA').write_text(release_sha+'\\n')
 (dest/'VERSION').write_text('dev-20261229.0100-aaaaaaaa\\n')
elif a[:2]==['release','view']:
 if 'name' in a: print('dev '+os.environ['FAKE_RELEASE_SHA'])
 elif 'assets' in a:
  if os.environ.get('FAKE_EXISTING_PAIR') in ('partial','complete'): print(archive)
  if os.environ.get('FAKE_EXISTING_PAIR')=='complete': print(archive+'.sha256')
elif a[:2]==['release','upload']:
 first,second=map(Path,a[3:5])
 (root/'uploaded').write_text(json.dumps({'args':a,'archive_sha':hashlib.sha256(first.read_bytes()).hexdigest(),
   'checksum_text':second.read_text()}))
else: raise SystemExit('unexpected synthetic gh call: '+str(a))
""")
            fake.chmod(0o755)
            def run(event,release_sha,**options):
                for name in ("calls","uploaded","proof-count"):
                    (tmp/name).unlink(missing_ok=True)
                # The fake shadows gh; retain the host's PATH for installed
                # Python/jq on both Linux and macOS. No inherited token or home.
                return subprocess.run(["bash",str(ROOT/"scripts/promote_macos_release.sh")],
                    cwd=ROOT,env={"PATH":str(tool)+":"+os.environ["PATH"],"HOME":str(tmp),
                    "FAKE_ROOT":str(tmp),"FAKE_SHA":SHA,"FAKE_EVENT":event,
                    "FAKE_RELEASE_SHA":release_sha,"GH_REPO":"owner/project",
                    "TRIGGER_WORKFLOW":"","MANUAL_RUN":"123",**options},
                    capture_output=True,text=True,timeout=10)
            def calls():
                return [json.loads(line) for line in (tmp/"calls").read_text().splitlines()]

            for event,options in (("pull_request",{}),
                    ("push",{"FAKE_RUN_REPO":"other/project"}),
                    ("push",{"FAKE_RUN_NAME":"some other workflow"}),
                    ("push",{"FAKE_CONCLUSION":"failure"})):
                with self.subTest(event=event,options=options):
                    result=run(event,SHA,**options)
                    self.assertEqual(result.returncode,0,result.stdout+result.stderr)
                    self.assertFalse((tmp/"uploaded").exists())
                    self.assertFalse(any(call[:2]==["run","download"] for call in calls()))

            for release_sha,options in (("b"*40,{}),(SHA,{"FAKE_NO_ARTIFACT":"1"}),
                    (SHA,{"FAKE_DRIFT":"1"}),(SHA,{"FAKE_EXISTING_PAIR":"complete"})):
                with self.subTest(release_sha=release_sha,options=options):
                    result=run("push",release_sha,**options)
                    self.assertEqual(result.returncode,0,result.stdout+result.stderr)
                    self.assertFalse((tmp/"uploaded").exists())

            for options,reason in (({"FAKE_CORRUPT":"1"},"archive checksum mismatch"),
                    ({"FAKE_EXISTING_PAIR":"partial"},"Incomplete existing native artifact pair")):
                with self.subTest(options=options):
                    result=run("push",SHA,**options)
                    self.assertNotEqual(result.returncode,0)
                    self.assertIn(reason,result.stdout+result.stderr)
                    self.assertFalse((tmp/"uploaded").exists())

            result=run("push",SHA)
            self.assertEqual(result.returncode,0,result.stdout+result.stderr)
            upload=json.loads((tmp/"uploaded").read_text())
            args=upload["args"]
            self.assertEqual(args[:3],["release","upload","dev"])
            self.assertEqual(Path(args[3]).name,release_channel.bundle_name(TARGET,SHA))
            self.assertEqual(Path(args[4]).name,release_channel.bundle_name(TARGET,SHA)+".sha256")
            self.assertNotIn("--clobber",args)
            self.assertEqual(args[-2:],["--repo","owner/project"])
            self.assertEqual(len([call for call in calls() if call[:2]==["release","download"]]),2)
            downloads=[call for call in calls() if call[:2]==["run","download"]]
            self.assertEqual(len(downloads),1)
            self.assertEqual(downloads[0][downloads[0].index("-n")+1],"macos-release-"+TARGET)
            # Verify the exact bytes handed to publication, not only names.
            bundle=artifact/release_channel.bundle_name(TARGET,SHA)
            digest=hashlib.sha256(bundle.read_bytes()).hexdigest()
            self.assertEqual(upload["archive_sha"],digest)
            self.assertEqual(upload["checksum_text"],f"{digest}  {bundle.name}\n")

if __name__=="__main__":
    unittest.main()
