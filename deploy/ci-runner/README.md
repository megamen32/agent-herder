# Our own runner for the light jobs

Why: GitHub gives the owner's account 20 machines at once for all repositories together, and often hands them out slowly.
The owner, 29.12.2026: use our own runner in K3s instead of paying GitHub for more.

It takes `Architecture guard` and the routing checks. Not the Rust jobs: they write gigabytes, and the SSD of the machine
is its narrow place. Not the browser fixture: it compiles Rust, needs root and network namespaces.

## How strangers stay out

The repository is public, so a pull request from a fork may ask for this runner in its own workflow file.

1. GitHub starts no workflow of an outside contributor before a maintainer approves it (repository setting
   `fork-pr-contributor-approval` = `all_external_contributors`).
2. `guard.sh` is part of the image and runs before the first step of every job. It ends a job that comes from a fork,
   from another repository or from an event other than push, manual, nightly and pull request.
3. The pod has no secret, no right in the cluster, no docker socket, no root. It reaches the internet, not our network.
   It lives for one job, and what the job writes lives in memory.

## Switch

The jobs read the repository variable `LIGHT_RUNNER`. It holds `herder-ci`: our runner. It is absent: GitHub's machines.
So the way back is one command; jobs that already wait need a restart:

    gh api -X DELETE repos/megamen32/agent-herder/actions/variables/LIGHT_RUNNER

## Install

The node needs the label `serversadministartion/builds=true`; the cluster refuses build pods elsewhere.

    docker build -t docker.io/local/herder-ci:<sha> deploy/ci-runner
    docker save docker.io/local/herder-ci:<sha> | k3s ctr images import -     # on that node
    kubectl apply -f deploy/ci-runner/namespace.yaml
    # secret `github` with the key github_token in the namespace arc-herder
    helm install herder-ci oci://ghcr.io/actions/actions-runner-controller-charts/gha-runner-scale-set \
      --version 0.15.0 -n arc-herder -f deploy/ci-runner/values.yaml \
      --set template.spec.containers[0].image=docker.io/local/herder-ci:<sha>

Removal: delete the variable, then `helm uninstall herder-ci -n arc-herder`.
