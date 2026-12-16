# Agent Herder web UI validation and resource budget

The shared agent workspace follows the supplied Codex reference: functional navigation rail, session sidebar, grey chat surface, readable messages and responsive composer. Keep existing session filters, grouping, history, automation controls and runtime APIs intact.

## Resource budget

On server-100, use the existing guarded SSH session and at most one heavy workload at a time across this project. Build with `NODE_OPTIONS=--max-old-space-size=1024 npm run build`; run focused Vitest checks with `--maxWorkers=1`. Avoid builds and broad suites under sustained host pressure. Accepted build heap ceiling is 1 GiB with one worker, no additional swap allowance or background process. Build output stays in `dist/`, diagnostics in ignored `.tmp/`. No GPU workload is involved.

Follow the current owner resource policy in `ServersAdministartion/templates/agent-browser-routing/README.md`: measure live load and available capacity. The owner removed the old artificial agent-stack CPU, RAM, process and I/O quotas on 2026-10-18; do not restore them from older runbooks.

## Verification

- TypeScript and Vite production build.
- Focused web-ui, web-ui-controls and launch-policy-settings tests.
- For `agent.bezrabotnyi.com`, the public `/` and `/assets/` locations are pinned to an immutable release under `/var/www/agent-herder-ui/<commit>`. The managed pin lives in `ServersAdministartion/nginx-dev/state/files/sites-available/agent.bezrabotnyi.com`; rebuilding `dist/web-static` or restarting `agent-herder.service` alone does not publish a new public UI. Stage only `dist/web-static`, update and apply that vhost through the nginx-dev workflow, then verify the active release header and the authenticated browser page. Keep the previous release intact for rollback.
- Normalize the staged public tree to root-owned directories `0755` and files `0644` before changing the pin. Build artifacts may contain private `0600` file modes; `cp -a` preserves those and nginx then returns 404 through `try_files`. Verify `sudo -u www-data test -r /var/www/agent-herder-ui/<commit>/index.html` and the staged asset files before publication.
- Real browser desktop and 390px mobile: open existing session messages, navigate rail sections, confirm Fast Agent and MiniMax in the new-chat form without launching work merely for a visual check.
- Mobile folder suggestions must scroll inside the form while model/Create and composer remain reachable.
- Automation keyboard navigation must reach visible controls and collapsed advanced summaries, never hidden fields.
- Capture final screenshots and real session consumer canary after all intentional backend restarts and deployment changes finish.

`npm run build` writes static output served by the running backend, so treat it as deployment-affecting. The public static pin is a separate deployment step described above. Finish source review and scoped commit/push before final deploy/build and acceptance canary.

## Personal dev UI: switch a staged build without reloading Nginx

This section is the migration procedure for **server-100 / agent.bezrabotnyi.com** only.
It does not publish to production and does not change the backend or its data.

1. Once the normal managed nginx-dev preflight is clean, install the reviewed
   switch script root-owned (0755) as /usr/local/sbin/bezharness-dev-ui-switch.
   Do not grant new sudo rights. Stage Web UI artifacts in
   /var/www/agent-herder-ui/<full-git-sha> (root:root, 0755 dirs, 0644 files).
2. Initialize the pointer with the **currently served** SHA:
   sudo /usr/local/sbin/bezharness-dev-ui-switch --initialize --sha <live-sha>.
   Do not change the active build yet.
3. In the managed dev vhost only, keep its existing auth include on all static
   locations, the /index.html try_files, and no-store for HTML. Replace the
   roots for / and /assets/ with /var/www/agent-herder-ui/current; set
   open_file_cache off in both locations. Remove the stale hard-coded
   X-Herder-UI-Source header. In /assets/ use try_files $uri @bezharness_dev_retained_asset.
   Add this sibling location (normally reached only by old versioned URLs):

       location @bezharness_dev_retained_asset {
           include /etc/nginx/snippets/gptadmin-cookie-auth-protect.conf;
           root /var/www/agent-herder-ui/retained;
           open_file_cache off;
           try_files $uri =404;
       }

   Refresh only the vhost, validate and deploy via the canonical nginx-dev Git
   workflow. Verify the served HTML still matches the old bundle. Until this
   one-time configuration lands, a pointer change does **not** make a build live.
4. To activate a tested staged build, run
   sudo /usr/local/sbin/bezharness-dev-ui-switch --sha <new-sha> --expect <live-sha>.
   Verify readlink /var/www/agent-herder-ui/current, then match the authenticated
   HTML and its versioned assets to the staged bundle and open the affected page.
   To roll back, run the same command with the two SHAs reversed.

The script checks main HTML asset references, release ownership, permissions and
hashed-name collisions. The pointer change is atomic, with a lock and expected
current SHA to avoid overwriting a concurrent deployment. Retained versioned assets
are hard links on the same filesystem; keep the releases immutable. Do not remove
retained assets blindly: an already-open browser can still request the older URLs.
