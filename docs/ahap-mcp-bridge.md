# AHAP MCP bridge

`herder_ahap_mcp` is a standalone stdio MCP bridge to configured AHAP adapters.
It does not connect to the herder service. Build with
`cargo build --manifest-path crates/herder/Cargo.toml --bin herder_ahap_mcp`.

For the [portable AHAP schemas](external-adapter-protocol.md#portable-dto-schemas),
run `herder_ahap_mcp --contract`. This needs no config and starts no adapters.

For normal operation create a private JSON configuration file (adapter environments may contain secrets):

```json
{"adapters":[{"instance_id":"local","harness":"example","executable":"/absolute/path/to/adapter","args":[],"cwd":"/absolute/path","env":{}}]}
```

Executable and working directory must be absolute. The adapter receives only the
configured environment and AHAP protocol variables. Start with
`herder_ahap_mcp --config /path/to/config.json` or set `HERDER_AHAP_MCP_CONFIG`.
For example: `npx supergateway --stdio "herder_ahap_mcp --config /path/to/config.json"`.

Call `ahap_list_adapters` first to start adapters and discover their capabilities;
then refresh the tool list. Other calls require `instance_id` and accept the
adapter's AHAP parameters as additional fields. Tools are listed only if at
least one initialized adapter advertises the corresponding method; each call
also checks the selected adapter. Failed adapter starts are reported individually.

Mutations are never retried. `OutcomeUnknown` means the operation may have
happened: inspect the target before deciding what to do. This bridge does not
provide herder receipts, recovery, ownership or leases, callbacks, or queues.
It has no HTTP server or authentication; secure any gateway separately.
