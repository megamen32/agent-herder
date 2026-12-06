> Исследование codex → MCP HTTP, 06.12.2026 (исполнитель codex terra, только чтение). Вывод: codex не передаёт идентификатор потока MCP-серверам; заголовки x-codex-* и session_id относятся к запросам к провайдеру модели.

Codex CLI → Streamable HTTP MCP (read-only research)

1. Source versions: `/home/roomhacker/src/codex/codex-rs` = `be33f80bc6` (`codex-zsh-v0.1.0-81-gbe33f80bc6`, 2026-07-04); `/home/roomhacker/source_codes/codex/codex-rs` = `4ef836f883` (`rusty-v8-v150.4.0-477-g4ef836f883`, 2026-08-12). Installed CLI: `/home/roomhacker/.npm-global/bin/codex`, reported as codex-cli 0.170.0.
2. The MCP client is present in `rmcp-client/src/rmcp_client.rs`; it builds Streamable HTTP transports with configured default headers only (src tree: lines 776-873).
3. Configurable keys are `http_headers` (literal map) and `env_http_headers` (header-name → environment-variable-name map); values are inserted as HTTP headers (rmcp-client/src/utils.rs:60-115).
4. Exact TOML shape: `[mcp_servers.NAME.http_headers]` / `Header-Name = "value"`; `[mcp_servers.NAME.env_http_headers]` / `Header-Name = "ENV_VAR"` (config/src/mcp_types.rs:448-460; config/src/config_tests.rs:6445-6451).
5. `bearer_token_env_var = "ENV_VAR"` is the exact key; its value becomes `Authorization: Bearer <environment value>` (config/src/mcp_types.rs:448-454).
6. No Codex core code found that adds `x-codex-turn-state`, `x-codex-image-turn-id`, `session_id`, or `session_id_context` to MCP HTTP requests; those hits belong to the Responses/image/provider paths (core/src/client.rs:138-142; ext/image-generation/src/backend.rs:14).
7. `x-codex-turn-state` is explicitly a Responses API sticky-routing token, captured from a response and replayed on Responses requests, not an MCP header (core/src/client.rs:260-273, 1821-1844).
8. Codex’s provider request headers include `x-codex-beta-features` (comma-separated enabled beta keys) and may include `originator`; originator is omitted for the default value and otherwise equals the thread originator (core/src/client.rs:1821-1858).
9. The provider path also forms session/thread headers from `responses_metadata.session_id` and `thread_id` (core/src/client.rs:589-596); these are provider requests, not MCP transport requests.
10. MCP tool calls can carry JSON-RPC `params._meta`, but Codex only forwards the caller-supplied object; it does not populate it with the Codex thread ID (rmcp-client/src/rmcp_client.rs:603-640).
11. The source has a bridge-private optional `_meta.codex_bridge_mcp_call_id`, but that is a per-MCP-call trace ID, not the Codex thread ID (rollout-trace/src/mcp.rs:10, 36-57).
12. MCP `initialize.clientInfo` is the client implementation identity used by the RMCP handler, not a per-thread identity; the handler stores and returns the supplied static `ClientInfo` (rmcp-client/src/logging_client_handler.rs:24-32, 38-93).
13. Therefore the headers above go to the model provider only; MCP receives standard transport headers plus configured auth/custom headers. The installed binary’s strings corroborate provider-only names (`x-codex-turn-state`, `x-codex-image-turn-id`, `session_id_context`), but are not MCP evidence.
14. Verdict for Herder: it cannot learn the calling Codex thread from an automatically supplied MCP HTTP header, `_meta`, or `clientInfo`; Herder would need an explicit configured sender/header or a Codex-side change that propagates the thread ID.
