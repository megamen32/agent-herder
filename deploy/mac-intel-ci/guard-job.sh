#!/bin/bash
# The job-started hook of the runner: what it decides is in guard.py next to this file.
exec /usr/bin/python3 "$(dirname "$0")/guard.py"
