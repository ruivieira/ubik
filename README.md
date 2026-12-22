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

## Quick start

```sh
cargo build --release
cp -r examples my-tools && cd my-tools
../target/release/ubik tool list
```

Run the server (stdio transport) and point an MCP client at it:

```sh
ubik --config /path/to/tools.yaml
```

For example, in a client's MCP config:

```json
{
  "mcpServers": {
    "ubik": {
      "command": "/path/to/ubik",
      "args": ["--config", "/path/to/tools.yaml"]
    }
  }
}
```

The config path can also come from `$UBIK_CONFIG`; the default is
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
ubik tool add greet \
  --description "Greet someone by name" \
  --param name "Who to greet" --required name \
  --command 'echo "Hello, $name"' \
  --timeout 120 --env GREETING_PREFIX Hello

ubik tool remove greet
ubik tool list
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

## Crush tool definitions, used directly

[Crush](https://github.com/charmbracelet/crush) keeps custom tools in its JSON
config (`crush.json`, usually `~/.config/crush/crush.json`) under
`custom_tools`, written by `tool add` in its plugin scripts. ubik reads that
file live, alongside its own config: `serve`, `tool list` and `run` see
crush tools with no import step, and a tool registered in crush is
immediately usable here too.

The crush file is never written to — registering or removing tools still
only rewrites the ubik config — and a name defined in both keeps the ubik
definition. Imported fields carry over as-is: description, command, params
(with crush's `required` list folded into the param definitions), full JSON
schemas, timeout and env; crush-only keys (`actions`, `source`, `title`,
`summary`, `skip_permission`) have no ubik equivalent and are ignored.
Disabled tools and tools whose behaviour only exists through crush `actions`
are skipped with a reason on stderr. A missing crush.json contributes
nothing, and a malformed one is reported and skipped, never blocking the
config's own tools.

Point at a different crush config with `crush_config:` in the ubik config:

```yaml
crush_config: ~/project/crush.json
```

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
> rewrites it. Hand edits are welcome between registrations, but comments
> don't survive a rewrite.

## Example

`examples/` contains a ready-to-use config with a bash and a Python tool:

```sh
( echo '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}'
  echo '{"jsonrpc":"2.0","id":2,"method":"tools/list"}'
  echo '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"hello","arguments":{"name":"World"}}}'
) | ubik serve --config examples/tools.yaml
```

## Notes

- stdio transport, newline-delimited JSON-RPC; requests are handled
  sequentially and a running tool blocks the server until it finishes (or
  times out).
- An invalid config file fails startup and names the offending tool.
- Unix-focused; process-group kill on timeout is Unix-only.

## License

AGPL-3.0 — see [LICENSE](LICENSE).
