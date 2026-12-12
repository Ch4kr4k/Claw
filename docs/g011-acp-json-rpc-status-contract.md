# G011 ACP/Zed and JSON-RPC status contract

`claw acp serve` runs claw as an Agent Client Protocol (version 1) agent:
JSON-RPC 2.0 over stdin/stdout, one message per line, one session per
process (MANUAL.md "Editors (ACP)"). It binds no socket and starts no daemon.
`claw acp` stays a status query.

## Supported status queries

The following commands are status queries and exit with code `0`:

```bash
claw acp
claw --acp
claw -acp
claw acp --output-format json
```

`claw acp serve` is not a status query: it waits for an editor's
`initialize` on stdin.

## JSON envelope

`claw acp --output-format json` returns a stable envelope for editor probes and
CI checks:

```json
{
  "schema_version": "1.0",
  "kind": "acp",
  "action": "status",
  "status": "available",
  "supported": true,
  "launch_command": "claw acp serve",
  "protocol": {
    "name": "ACP/Zed",
    "version": 1,
    "json_rpc": true,
    "transport": "stdio",
    "daemon": false,
    "endpoint": null,
    "serve_starts_daemon": false
  }
}
```

Consumers should check `kind == "acp"` and `supported`, and start
`launch_command`.

## Unsupported invocations

Malformed ACP invocations, such as `claw acp start`, exit with code `1`. With
`--output-format json`, stderr uses the normal CLI error envelope and sets:

```json
{
  "type": "error",
  "kind": "unsupported_acp_invocation",
  "exit_code": 1
}
```

## Scope

`serve` implements `initialize`, `session/new`, `session/load` (the
conversation is replayed as updates), `session/prompt` (text, resource
links, embedded text, images),
`session/cancel`, `session/update` (message and thought chunks, `tool_call`,
`tool_call_update`) and `session/request_permission`. Other methods answer
`-32601`; a prompt for another session `-32002`. Not yet:
modes, the client's file system and terminals. The client's stdio and
HTTP MCP servers are added to claw's.
