# Our own runner for the Rust jobs

Why: GitHub gives the owner's account 20 machines at once, for all repositories together. The Rust jobs are what fills
them. The owner, 29.12.2026: use our own runner in K3s instead of paying GitHub for more.

## How strangers stay out

The repository is public, so a pull request from a fork may ask for this runner in its own workflow file.

1. GitHub starts no workflow of an outside contributor before a maintainer approves it (repository setting
   `fork-pr-contributor-approval` = `all_external_contributors`).
2. `guard.sh` is part of the image and runs before the first step of every job. It ends a job that comes from a fork,
   from another repository or from an event other than push, manual, nightly and pull request.
3. The pod has no secret, no right in the cluster, no docker socket, no root. It reaches the internet, not our network.
   It lives for one job.

## Switch

The jobs read the repository variable `RUST_RUNNER`. It holds `herder-ci`: our runner. It is absent: GitHub's machines,
as before. So the way back is one command, and jobs that already wait need a restart:

    gh variable delete RUST_RUNNER -R megamen32/agent-herder

One run on our runner without the switch, to compare times (branch as in docs/dev-release.md):

    gh workflow run fleet-session.yml -R megamen32/agent-herder --ref build-<sha> -f runner=herder-ci

## Install

    docker build -t <registry>/herder-ci:<sha> deploy/ci-runner && docker push <registry>/herder-ci:<sha>
    kubectl apply -f deploy/ci-runner/namespace.yaml
    # secret `github` with the key github_token in the namespace arc-herder
    helm install herder-ci oci://ghcr.io/actions/actions-runner-controller-charts/gha-runner-scale-set \
      --version 0.15.0 -n arc-herder -f deploy/ci-runner/values.yaml \
      --set template.spec.containers[0].image=<registry>/herder-ci:<sha>

Removal: `helm uninstall herder-ci -n arc-herder`, after the switch is back.
