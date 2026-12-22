# ubik-mcp

A script-runner [MCP](https://modelcontextprotocol.io) server in Rust, with
shell-style tool registration.

Tools live in a YAML file. A tool is either a **script** on a folder
(`tool.sh`, `tool.py`, `tool.raku`, …) or an inline **shell command**. The
server exposes them over MCP (stdio); calling a tool executes the script and
returns its output. New tools can be registered with a simple shell-inspired
`add` syntax — from the CLI or by the agent itself — and the YAML is updated
automatically.

## Quick start

```sh
cargo build --release
cp -r examples my-tools && cd my-tools
../target/release/ubik-mcp tool list
```

Run the server (stdio transport) and point an MCP client at it:

```sh
ubik-mcp --config /path/to/tools.yaml
```

For example, in a client's MCP config:

```json
{
  "mcpServers": {
    "ubik": {
      "command": "/path/to/ubik-mcp",
      "args": ["--config", "/path/to/tools.yaml"]
    }
  }
}
```

The config path can also come from `$UBIK_MCP_CONFIG`; the default is
`./tools.yaml`.

## Configuration

```yaml
location: ./scripts        # relative `script:` paths resolve here
tools:
  hello:
    description: Say hello to someone
    script: hello.sh        # resolved against `location`
    params:
      name:
        description: Who to greet
        type: string
        required: true
  disk_usage:
    description: Show disk usage for a path
    command: df -h "${path:-/}"   # or an inline shell command
    timeout: 30
    params:
      path:
        description: Path to inspect; defaults to /
        type: string
```

- `script` or `command` — exactly one. Scripts dispatch by extension:
  `.sh`/`.bash` (bash), `.py` (python3), `.raku`/`.p6` (raku), `.pl` (perl),
  `.rb` (ruby), `.js` (node), `.lua` (lua); anything executable with an
  unknown extension runs directly.
- `params` — each entry is either a bare string (its description) or a full
  definition with `description`, `type` (default `string`) and `required`.
  The MCP `inputSchema` is generated from these.
- `schema` — a full JSON Schema object; overrides `params` when present.
- `env` — extra environment variables for the execution.
- `timeout` — seconds, default 60.

## How a tool runs

- Each input parameter becomes an environment variable with the same name
  (`name` → `$name`). Non-string values arrive as JSON text, ready for `jq`.
- The full JSON input is also available on stdin.
- `UBIK_TOOL_NAME` and `UBIK_TOOL_INPUT` are set; the server's environment is
  inherited and `env` entries are added.
- stdout is the result. Non-zero exit is reported as an error with the exit
  code, stdout and stderr.
- On timeout the whole process group is killed.

## Registering tools

From the CLI:

```sh
ubik-mcp tool add jira_search \
  --description "Search Jira issues with a JQL query" \
  --param jql "The JQL query" --required jql \
  --command 'jira issue list --jql "$jql"' \
  --timeout 120 --env API_URL https://api.example.com

ubik-mcp tool remove jira_search
ubik-mcp tool list
```

Or by the agent itself: the server exposes a built-in meta-tool `tool` whose
`command` argument takes the same syntax (`add NAME --...` / `remove NAME`).
Registering through it updates the YAML file immediately and the tool is
visible on the next `tools/list` — no restart needed.

Supported flags: `--description`, `--param NAME DESC` (repeatable),
`--required NAME` (repeatable), `--command`, `--timeout SECONDS`,
`--env KEY VALUE` (repeatable), `--schema JSON` (full JSON Schema; its
top-level properties still become shell variables). The flags
`--skip-permission`, `--disabled`, `--title` and `--summary` are accepted
and ignored.

> The config file is managed by the server: registering or removing a tool
> rewrites it. Hand edits are welcome between registrations, but comments
> don't survive a rewrite.

## Example

`examples/` contains a ready-to-use config with a bash and a Python tool:

```sh
( echo '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}'
  echo '{"jsonrpc":"2.0","id":2,"method":"tools/list"}'
  echo '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"hello","arguments":{"name":"Rui"}}}'
) | ubik-mcp serve --config examples/tools.yaml
```

## Notes

- stdio transport, newline-delimited JSON-RPC; requests are handled
  sequentially and a running tool blocks the server until it finishes (or
  times out).
- An invalid config file fails startup and names the offending tool.
- Unix-focused; process-group kill on timeout is Unix-only.

## License

AGPL-3.0 — see [LICENSE](LICENSE).
