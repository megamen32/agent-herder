# Shared automatic rollback

Build the single Linux binary on a build host (`cargo build --locked --release`
in this directory) and install it outside app releases. The project's deploy
command still builds/stages the candidate. Replace its switch with one line:

```sh
shared-rollout "$state" 120 compose "$PWD/docker-compose.yml" app "$new_image_id" -- /ops/app-public-canary
shared-rollout "$state" 120 k3s /ops/kubeconfig my-context my-namespace web app "$new_registry_digest" -- /ops/public-browser-canary
shared-rollout "$state" 120 folder /opt/app/current /opt/app/releases/new app.service -- /ops/app-public-canary
```

- Use a stable, private (0700) state directory per deployment, outside the
  checkout and releases; create its parent first. All deploy commands for that
  target must use it. The previous release must be running on the first use;
  there is no implicit bootstrap or adoption of a stopped service.
- Use a lingering systemd **user** manager (`loginctl enable-linger` with normal
  operator authorization), GNU `timeout`, and the relevant local CLI. The
  watcher is a separate transient user service and executable copy; it does not
  depend on the terminal, application unit/container, or app checkout's binary.
  On an abnormal watcher exit it uses the recorded state to restore, not to
  retry the candidate. Keep the probe, inputs and credentials available to the
  manager independently of the replaced service and calling session.
- The executable after `--` is the project's bounded synthetic transaction
  through its real user route. If there's a public edge, probe through that
  edge, not through a pod, container, or startup-log check. Return zero only
  after verifying the response. Do not pass secrets on the command line or
  reuse a live customer's data. The watcher suppresses all child output. It
  waits for release identity and readiness, then runs the check once; the
  specified timeout covers readiness plus the check, separately for each
  release. Switch/restart commands have separate bounded execution windows.
- **Compose**: single running replica, local default Docker socket, image
  changes with compatible Compose/env/proxy configuration and data. The
  project selects the live Compose project as usual, before rendering. Staged
  inputs are private; referenced env files and mounts must remain in place.
  The watcher reads the running Docker image ID, tags both IDs locally, and
  recreates only the named service with `--no-build --pull never --no-deps`.
  On interrupted recreate it removes only a never-started replacement marked
  as part of this rollout and the same replica, without removing volumes.
  Retain the `shared-rollout-hold` tags; don't prune during a rollout. An old
  image cannot undo changed proxy files, environment, or database migrations.
- **k3s**: one named container in an existing Deployment, pinned by registry
  digest before and after. Keep both images pullable. Use the cluster's
  `kubectl` client and stable credentials. The JSON patch is guarded by
  Deployment UID, container name and current image. This is not a Helm,
  Ingress, CRD, StatefulSet or systemd-to-k3s migration transaction.
- **Folder**: sibling immutable release directories, a `current` symlink, and
  an installed user unit that starts from it. The watcher swaps the symlink
  by rename and restarts only that unit. During recovery it resets the unit's
  start-rate limit before restart. Keep both folders usable and keep
  unit configuration and data compatible. Do not use the watcher unit as the
  application unit.

The command prints its run directory before submitting. Read it later with
`shared-rollout status RUN_DIRECTORY`: `0` accepted, `1` previous release
restored and checked, `2` no switch, `3` restoration unverified, `4` no terminal
receipt yet. `snapshot.json` records both release identities and `report`
records candidate and previous observations. Before another deploy, resolve
unverified restoration with `shared-rollout recover RUN_DIRECTORY` on the
active receipt; this can only retry restoration, never the candidate. If a
third release took over, resolve ownership by the normal operator path first.
Reports are safe summaries; the private state may include environment values
from Compose interpolation, so do not publish it. Keep it out of the source
tree and keep the installation and state on storage outside the service.

**Isolated broken-release drill.** Use a disposable Linux VM with Docker,
a lingering user manager and no live service, or the **Shared rollout drill**
GitHub workflow. Run `cargo test --locked --test compose_drill --test
folder_drill -- --ignored --nocapture`. The Compose drill ships a broken
HTTP release on a random loopback port, kills the calling session and checks
the prior response, image ID and receipt. It also reproduces an interrupted
recreate with two containers; recovery restores one container with the old
image and verifies HTTP. The folder drill uses a runtime-linked unit to exhaust
the start-rate limit and checks that the old release becomes active again.
The drills never read project secrets or target a live deploy.
