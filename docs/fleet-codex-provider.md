# Fleet Codex provider

Use `https://ocx.bezrabotnyi.com/v1` as the canonical OpenCodex Responses endpoint. Nikita must approve each existing credential's use at a new destination before the executor activates the profile. Changing a relay's upstream can change who receives that credential even when its URL stays the same.

## Model policy for codex-88

Use `gpt-6.1-terra` for research and investigation, `gpt-6.2-sol` for simple edits, and `gpt-6.2-astra` for complex work. Terra is the default for 88.

On 30 November the protected wrapper on 100 was restored to its Terra pin. The wrapper loader emitted `AHAP_CODEX_MODEL=gpt-6.1-terra` for the next SSH runner launch. The executing account on 88 still selects the approved OCX provider and its local catalog lists all three models.

Today the pin enforces Terra on both session creation and message delivery. The TypeScript `create_session` accepts a model argument; the installed central Herder's `create` and `deliver` schemas expose no model argument for this route. Even if a different model reaches the AHAP runner, it rejects the request with `model conflicts with protected instance route`.

Per-session selection would require an approved change to the protected binding and runner to express a three-model allow-list with Terra as the default. The branch forwards the requested model on create. A protected single-model binding still rejects another selection. Enabling all three on the installed route requires a reviewed binding and runner policy that preserves the chosen model through delivery. The restoration changed only the existing binding's model field.

## Node enrollment design

1. Bind the node ID to its executor user, Codex binary or socket, data home and supported models in the existing owner instance manifest. Resolve and validate the requested working directory on that executor.
2. Distribute only the reviewed provider fields and model catalog. Set the top-level `model_provider` to `opencodex`, and set `base_url`, `wire_api = "responses"` and `requires_openai_auth = true` in `[model_providers.opencodex]`. The local credential binding supplies the approved environment variable name. Set `model_catalog_json` to the installed catalog path for this user. Verify the catalog digest and compare its model IDs against the instance's model restrictions.
3. Merge only the managed fields, preserving unrelated TOML and permissions. Stage the catalog first under a versioned filename, validate the complete candidate, then atomically replace the config. Serialize with the existing config owner, including the OpenCodex injector, and retain the previous revision locally for rollback. Record node, user, profile revision, catalog digest and approved destination. Credentials, config dumps and environment dumps stay out of receipts.
4. Resolve the binding on the node using its existing credential mechanism. GPTAdmin secret_request can request an authorized node-local binding when available. The shared workload launcher filters its environment. A variable visible in an SSH login can be absent from the actual child. Provision through the sanctioned executor mechanism. Granting an arbitrary key named by TOML access to the Herder process environment would break this isolation.
5. Run preflight as the executor, followed by an explicitly authorized native create, delivery and readback. Record the effective model, node, native thread, working directory and assistant reply.

## TypeScript peer path

Call `fleet_node_info({"harness":"codex"})` on the selected peer, or the consolidated `list_sessions` tool with `scope:"node"` and `harness:"codex"`. The response includes the peer identity and `health.can_run`, `health.reasons`, and `health.fixes`. Ordinary inventory calls omit the probe. A version probe invokes the configured executable locally. An unauthenticated GET probes OpenCodex's data-plane readiness endpoint `/readyz` (other providers use `/health`). The probe discards the response body. OpenCodex returned 200 on GET /readyz and 404 on HEAD /readyz. The probe never follows redirects. A redirect, unreadable configuration or probe error yields inconclusive readiness (`can_run: null`) and allows native admission to proceed. A missing executable, an absent configured credential or a provider 5xx yields `can_run: false`. Each probe has a 2.5-second deadline. A successful readiness response establishes reachability. Authentication and requested model availability still require native evidence.

On configured fleet nodes the ordinary app-server adapter checks readiness before starting a thread or submitting a turn. The create journal preserves prior receipts and classifies a typed refusal as retryable before submission. Project-scoped adapters retain their independent readiness contract. The ordinary probe observes the local launch profile. An independently managed socket needs evidence from its owning process.

## Rust owner and socket design

Add a read-only harness-health capability to the existing AHAP executor contract. In `crates/herder`, route discovery and pre-admission checks by the same protected node and instance references used for create and deliver. The executor should report sanitized observations from the binary it launches or the process owning the selected socket, including effective configuration, credential presence, catalog revision, allowed model and working-directory access. For sockets, bind evidence to the socket owner and process generation. A central shell's environment cannot establish these facts.

Consult the existing receipt before probing a replay. On a fresh mutation, validate identity, profile revision, model and health before native submission. Return a structured pre-admission failure with code, node, provider host, HTTP status and fix. An executor connection failure names the protected instance and its transport. Preserve post-submission reconciliation for failures with possible side effects. Keep the central owner as the sole journal writer.

## Server 88 investigation, 29 November 2026

Root's profile points at `https://server100.tailbb5a62.ts.net:8443/v1`. Tailscale Serve on 100 proxies to loopback port 10110, where the socat unit connects to the tailnet address on port 10100. That address has no listener. The loopback port 10100 service returned 404 on GET /v1/models. The live public nginx configuration sends /v1/ and /readyz to server 88 on port 10100. GET /v1/models there through the public origin returned 401 without authentication. The public /health endpoint returned HTML.

The installed central owner discovers codex-88 and uses a protected SSH wrapper to roomhacker's existing Codex socket. Its model is pinned to gpt-6.1-terra. The requested gpt-6.2-astra conflicts with that binding. The TS legacy peer route uses the GPTAdmin HerderFleet child where bound, otherwise SSH to a node-local MCP listener. The listener on 88:18791 was absent. The Airlock directory resolves to /srv/storage/projects/roomhacker/Airlock. Root's broken proxy and the installed socket belong to different users.

The catalog on 100 contained 517 entries including Astra. On 88 the root catalog contained 15 entries and omitted Astra. The roomhacker catalog contained 310 entries including Astra. Presence in the catalog cannot override the protected instance model. Server 100's interactive environment had the configured variable, while the ordinary TS launcher's filtered environment lacked it during candidate verification. The proposed profile distribution and node-local credential binding have not been deployed.

## Approved changes on 88

Nikita approved the OCX destination and Astra binding at 21:44 UTC on 29 November 2026. The account used by the SSH wrapper is roomhacker. Its existing Codex socket already held the credential used by that account's OpenCodex launcher. The account profile now selects opencodex at https://ocx.bezrabotnyi.com/v1, references that existing environment binding, and disables OpenAI account authentication for this provider. At that point the protected SSH wrapper pinned gpt-6.2-astra. No credential, proxy route, or launcher filter was changed.

The native socket's config/read for /srv/storage/projects/roomhacker/Airlock confirmed the selected provider and approved destination. The branch's probe ran on 88 against the socket owner's executable and environment presence flags. It reported Codex 0.172.0, HTTP 200, authPresent true, can_run true, and empty reasons and fixes.

The installed Herder create action on codex-88 rejected the Airlock project reference with project_unsupported and effect none. Request key was codex88-airlock-ocx-astra-low-20261129-decision-2144z-v1. The create interface also lacks an explicit reasoning-effort field. There was no native session, delivery or PONG readback. Server 44 and Macs were not tested.

Backups taken before editing:

- Server 88 account profile — /home/roomhacker/.codex/config.toml.before-ocx-astra-20261129T2144Z
- Server 100 protected wrapper binding — /home/roomhacker/.herder-central-88-px3yalgu/remote-codex88.mjs.json.before-ocx-astra-20261129T2144Z
- Server 100 prior documentation — /tmp/hx-fleet-codex-provider.before-88-approved-20261129T2144Z.md (also in Git at 12ccc676)

## Candidate verification on 30 November

The owner can supply a canonical absolute directory in `project_ref` (or `cwd`) on the Codex create action. The authenticated owner must hold the existing instance write grant. The executor checks the directory on the target node before starting the thread. Set `restrict_cwd: true` on the owner profile to require its configured directory. Delegated clients continue to create only at the configured directory.

Select the task model with the create action's `model` argument. The candidate forwards it, `reasoningEffort` and `serviceTier` through the remote Codex runner. The installed codex-88 binding still pins Terra. Sol acceptance used a throwaway Sol binding, the branch runner and the existing roomhacker socket on 88.

The isolated Herder created session `session:8e9e71a2ac402c591ed3a60c5a9b2ae8` on Sol with low effort and normal service tier. Its native thread was `01a229cf-c004-7a82-af97-40885df4a026`. Delivery and readback returned:

```text
PONG
/srv/storage/projects/roomhacker/Airlock
```

For passive model evidence, call `fleet_node_info({"harness":"codex","model":"gpt-6.2-sol"})` on the selected TS executor. The probe reads bounded tails of up to four recently updated native threads for the configured provider and model. `health.modelAvailability.lastObserved` gives the latest correlated completion it found, or null when the bounded read yielded none. The observation on 88 for Sol was `answered` at 00:17:42.821 UTC. Earlier worker turns on Terra, Sol and Astra returned HTTP 503 from OpenCodex. A provider can return a healthy readiness response during a model outage. Historical model observations do not block new sessions and incur no generation charge.

The production release needs the central create action and a capability-compatible runner on the executing node. The server 100 backup immediately before the earlier Terra restoration is `/home/roomhacker/.herder-central-88-px3yalgu/remote-codex88.mjs.json.before-terra-restore-20261130T000050Z`.
