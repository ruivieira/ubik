# ubik

[![Rust tests](https://github.com/ruivieira/ubik/actions/workflows/rust-tests.yml/badge.svg)](https://github.com/ruivieira/ubik/actions/workflows/rust-tests.yml)
[![Version](https://img.shields.io/github/v/tag/ruivieira/ubik?sort=semver)](https://github.com/ruivieira/ubik/releases)
[![Rust](https://img.shields.io/badge/rust-1.100.1-orange?logo=rust)](https://github.com/ruivieira/ubik/blob/main/rust-toolchain.toml)

A script-runner [MCP](https://modelcontextprotocol.io) server in Rust, with
shell-style tool registration.

Tools live in a YAML file. A tool is either a **script** on a folder
(`tool.sh`, `tool.py`, `tool.raku`, …) or an inline **shell command**. The
server exposes them over MCP (stdio); calling a tool executes the script and
returns its output. New tools can be registered with a simple shell-inspired
`add` syntax — from the CLI or by the agent itself — and the YAML is updated
automatically.

## Architecture

<p align="center">
  <img src="docs/architecture.svg" alt="ubik architecture diagram" width="880">
</p>

The MCP client and the `ubik` CLI talk to the same core: a registry loaded
from the JSON config (Crush `custom_tools` schema) and an executor that runs
a tool as a process — parameters become environment variables, the JSON
input arrives on stdin, and a timeout kills the whole process group. A
tool is either an inline shell command or a script dispatched by
extension. The built-in meta-tool `tool` lets the agent itself register or
remove tools, persisting to the config immediately.

## Quick start

```sh
cargo build --release
cp -r examples my-tools && cd my-tools
../target/release/ubik tool list
```

Run the server (stdio transport) and point an MCP client at it:

```sh
ubik --config /path/to/tools.json
```

For example, in a client's MCP config:

```json
{
  "mcpServers": {
    "ubik": {
      "command": "/path/to/ubik",
      "args": ["--config", "/path/to/tools.json"]
    }
  }
}
```

The config path can also come from `$UBIK_CONFIG`; the default is
`./tools.json`.

## Configuration

The config is JSON using [Crush](https://github.com/charmbracelet/crush)'s
`custom_tools` schema, so a Crush config file works as ubik's config and
vice versa:

```json
{
  "location": "./scripts",
  "custom_tools": {
    "hello": {
      "description": "Say hello to someone",
      "script": "hello.sh",
      "params": { "name": "Who to greet" },
      "required": ["name"]
    },
    "disk_usage": {
      "description": "Show disk usage for a path",
      "command": "df -h \"${path:-/}\"",
      "timeout": 30,
      "params": { "path": "Path to inspect; defaults to /" }
    }
  }
}
```

- `command`, or `script` (a ubik extension Crush ignores) — exactly one.
  Scripts dispatch by extension: `.sh`/`.bash` (bash), `.py` (python3),
  `.raku`/`.p6` (raku), `.pl` (perl), `.rb` (ruby), `.js` (node), `.lua`
  (lua); anything executable with an unknown extension runs directly, and
  relative `script` paths resolve against `location`.
- `params` — parameter name to its description; the MCP `inputSchema` is
  generated from these (every parameter a string) together with `required`,
  the list of names the model must supply.
- `schema` — a full JSON Schema object; overrides `params` when present.
- `env` — extra environment variables for the execution.
- `timeout` — seconds, default 60.
- Keys ubik has no equivalent for (`actions`, `disabled`, `source`,
  `title`, `summary`, `skip_permission`, …) are kept as they are and
  survive a rewrite; `disabled: true` hides a tool, as in Crush.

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
ubik tool add greet \
  --description "Greet someone by name" \
  --param name "Who to greet" --required name \
  --command 'echo "Hello, $name"' \
  --timeout 120 --env GREETING_PREFIX Hello

ubik tool remove greet
```

`tool list` prints the registered tools as a table (required parameters
carry a `*`; long values are truncated):

```text
NAME              DESCRIPTION                BACKEND               PARAMS   TIMEOUT
----------------  -------------------------  --------------------  -------  -------
greet             Greet someone by name      command: echo "He…  name*          60
```

`ubik tool list --json` prints the same tools as a JSON array with full
values, ready for `jq`:

```sh
ubik tool list --json | jq -r '.[] | select(.required | index("name")) | .name'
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

## Running a tool from the shell

`run` invokes a registered tool directly, with the same executor and the
same parameter passing the MCP server uses — useful for trying a tool out,
for cron jobs or for scripts:

```sh
ubik run greet name=World
ubik run disk_usage path=/var
ubik run hello name=World
```

Each `KEY=VALUE` argument becomes the env var the tool reads, exactly as the
MCP server passes it. A value that parses as JSON (`true`, `42`, `[1,2]`)
arrives typed; anything else arrives as the literal string, so URLs and free
text need no quoting. Exit status is 0 when the tool succeeds, non-zero
otherwise (with the tool's stdout and stderr in the error message).

> The config file is managed by the server: registering or removing a tool
> rewrites it. Hand edits are welcome between registrations; the rewrite
> is pretty-printed JSON, and keys ubik does not model (`model`, a tool's
> `actions` or `disabled`, …) are preserved.

## Example

`examples/` contains a ready-to-use config with a bash and a Python tool:

```sh
( echo '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}'
  echo '{"jsonrpc":"2.0","id":2,"method":"tools/list"}'
  echo '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"hello","arguments":{"name":"World"}}}'
) | ubik serve --config examples/tools.json
```

## Notes

- stdio transport, newline-delimited JSON-RPC; requests are handled
  sequentially and a running tool blocks the server until it finishes (or
  times out).
- An invalid config file fails startup and names the offending tool.
- Unix-focused; process-group kill on timeout is Unix-only.

## License

AGPL-3.0 — see [LICENSE](LICENSE).
