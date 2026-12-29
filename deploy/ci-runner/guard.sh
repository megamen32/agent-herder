#!/usr/bin/env bash
# The runner calls this before the first step of every job (ACTIONS_RUNNER_HOOK_JOB_STARTED, set in the image).
# The repository is public: a pull request can change `runs-on` and any `if` in the workflow files, but not this file.
# A failure here ends the job before any code of the pull request runs.
# The repository name is fixed here on purpose: a workflow could overwrite a variable of its own with `env:`.
set -euo pipefail
OURS=megamen32/agent-herder
deny() { echo "::error::This runner refuses the job: $1"; exit 1; }
[[ "${GITHUB_REPOSITORY:-}" == "$OURS" ]] || deny 'another repository'
case "${GITHUB_EVENT_NAME:-}" in
  push|workflow_dispatch|schedule) ;;
  pull_request)
    head=$(jq -r '.pull_request.head.repo.full_name // ""' "${GITHUB_EVENT_PATH:?}") || deny 'the event cannot be read'
    [[ "$head" == "$OURS" ]] || deny 'a pull request from a fork' ;;
  *) deny "event '${GITHUB_EVENT_NAME:-}'" ;;
esac
