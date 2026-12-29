#!/usr/bin/env python3
"""The host of a `@run` chat on the stand (AGENT_HERDER_TEXT_RUN_LOCAL_SHELL): runs herder's script with bash in a
session of its own, so a runner that is stopped meanwhile does not stop the block, as on a real host."""
import subprocess
import sys

sys.exit(subprocess.Popen(["bash", "-c", sys.argv[2]], start_new_session=True).wait())
