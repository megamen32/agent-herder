#!/bin/bash
# Called by Actions after its post steps, with no concurrent job on this runner.
set -euo pipefail
root=/Users/herderci/intel-ci/_work
[[ -d "$root" && ! -L "$root" ]]
# Remove only this runner's disposable checkout/build directory, never
# the account's home, installed tools, or an active checkout on either Mac.
rm -rf -- "$root/agent-herder-intel-ci"
