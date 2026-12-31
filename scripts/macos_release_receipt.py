#!/usr/bin/env python3
"""Read and validate a native Mac Actions artifact before release publication."""
import hashlib
import json
from pathlib import Path
import re
import sys
import tarfile

import release_channel


def receipt(folder, expected_sha):
    if not re.fullmatch(r"[0-9a-f]{40}", expected_sha):
        raise ValueError("invalid expected build source")
    files=list(folder.glob("*.tar.gz"))
    if len(files)!=1:
        raise ValueError("expected exactly one native archive")
    archive=files[0]
    target=next((target for target in release_channel.MAC_TARGETS
                 if archive.name==release_channel.bundle_name(target,expected_sha)),None)
    if target is None:
        raise ValueError("archive filename does not bind source and native target")
    sha_file=archive.with_name(archive.name+".sha256")
    checksum=sha_file.read_text().split()
    if checksum!=[hashlib.sha256(archive.read_bytes()).hexdigest(),archive.name]:
        raise ValueError("archive checksum mismatch")
    with tarfile.open(archive,"r:gz") as package:
        def field(name):
            matches=[m for m in package.getmembers() if m.name=="agent-herder/"+name]
            if len(matches)!=1 or not matches[0].isfile() or not 0<matches[0].size<256:
                raise ValueError("invalid release identity field")
            return package.extractfile(matches[0]).read().decode().strip()
        sha,version,inner_target=field("SOURCE_SHA"),field("VERSION"),field("TARGET")
    if sha!=expected_sha or inner_target!=target:
        raise ValueError("inner source or target mismatch")
    if release_channel.parse_version(version):
        tag=version  # archives created before the SemVer stamp
    elif release_channel.parse_version("v"+version):
        tag="v"+version
    elif re.fullmatch(r"(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)-dev\.[1-9]\d*\+"+sha,version) or re.fullmatch(r"dev-\d{8}\.\d{4}-"+sha[:8],version):
        tag="dev"
    else:
        raise ValueError("invalid native release version")
    return {"sha":sha,"version":version,"target":target,"tag":tag,
            "archive":archive.name,"checksum":sha_file.name}


if __name__=="__main__":
    print(json.dumps(receipt(Path(sys.argv[1]),sys.argv[2])))
