//! MCP server over stdio: newline-delimited JSON-RPC 2.0, protocol version
//! 2024-11-05. Implements `initialize`, `ping`, `tools/list` and `tools/call`,
//! plus one built-in meta-tool `tool` that registers or removes tools using
//! the tool-add syntax and persists the change to the YAML config.

use crate::config::{Config, ToolDef};
use crate::crush;
use crate::tool_syntax::{self, ToolCommand};
use crate::executor;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

pub const SERVER_NAME: &str = "ubik";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const PROTOCOL_VERSION: &str = "2024-11-05";

const META_TOOL_DESCRIPTION: &str = "\
Register or remove tools on this MCP server using the tool-add syntax. \
The YAML configuration file is updated automatically and the new tool is \
immediately available to `tools/list`.\n\
Examples:\n\
add greet --description \"Greet someone by name\" \
--param name \"Who to greet\" --required name \
--command 'echo \"Hello, $name\"'\n\
add deploy --description \"Deploy the current branch\" \
--command '\"$UBIK_CONFIG_DIR/deploy.sh\"' --env ENVIRONMENT staging --timeout 300\n\
add fetch_data --description \"Fetch structured data\" --param ids \"IDs\" \
--command 'mycli fetch' --schema '{\"type\":\"object\",\"properties\":{\"ids\":{\"type\":\"array\",\"items\":{\"type\":\"string\"}}}}'\n\
remove greet\n\
Supported flags: --description, --param NAME DESC, --required NAME, --command, \
--timeout SECONDS, --env KEY VALUE, --schema JSON.";

pub struct Registry {
    pub config: Config,
    pub path: PathBuf,
    /// Tools read from the crush config (see `crush.rs`), live and
    /// read-only: `save` never writes them.
    pub crush_tools: BTreeMap<String, ToolDef>,
    /// Where the crush tools came from, for reports.
    pub crush_path: PathBuf,
}

impl Registry {
    pub fn load(path: PathBuf) -> Result<Registry, String> {
        let config = Config::load(&path)?;
        // Crush tools, read live and never written back: the config's
        // `crush_config:` key overrides crush's default location. A missing
        // file contributes nothing; a malformed one is reported on stderr
        // and skipped, never blocking the config's own tools.
        let crush_path = match config.crush_config.as_deref() {
            Some(p) => PathBuf::from(p),
            None => crush::default_crush_config_path(),
        };
        let mut crush_tools = BTreeMap::new();
        if let Ok(text) = std::fs::read_to_string(&crush_path) {
            match serde_json::from_str::<serde_json::Value>(&text) {
                Err(e) => {
                    eprintln!(
                        "ubik: ignoring {}: not valid JSON: {e}",
                        crush_path.display()
                    );
                }
                Ok(crush) => {
                    let parsed = crush::parse(&crush, &config.tools);
                    for (name, reason) in &parsed.skipped {
                        eprintln!("ubik: skipping crush tool '{name}': {reason}");
                    }
                    crush_tools = parsed.tools;
                }
            }
        }
        Ok(Registry { config, path, crush_tools, crush_path })
    }

    /// Look a tool up by name: the config's own definition wins over the
    /// crush one.
    pub fn tool_def(&self, name: &str) -> Option<&ToolDef> {
        self.config
            .tools
            .get(name)
            .or_else(|| self.crush_tools.get(name))
    }

    pub fn cfg_dir(&self) -> PathBuf {
        self.path
            .parent()
            .map(Path::to_path_buf)
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    fn meta_tool(&self) -> Value {
        json!({
            "name": "tool",
            "description": META_TOOL_DESCRIPTION,
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Tool-add command, e.g. 'add my_tool --description \"...\" --command ...' or 'remove my_tool'"
                    }
                },
                "required": ["command"],
                "additionalProperties": false
            }
        })
    }

    pub fn tools_list(&self) -> Value {
        let mut tools: Vec<Value> = self
            .config
            .tools
            .iter()
            .map(|(name, def)| {
                json!({
                    "name": name,
                    "description": def.description,
                    "inputSchema": def.input_schema(),
                })
            })
            .collect();
        let crush: Vec<Value> = self
            .crush_tools
            .iter()
            .map(|(name, def)| {
                json!({
                    "name": name,
                    "description": def.description,
                    "inputSchema": def.input_schema(),
                })
            })
            .collect();
        tools.extend(crush);
        tools.push(self.meta_tool());
        json!({ "tools": tools })
    }

    /// Handle a `tools/call` request; returns the MCP call result.
    pub fn handle_call(&mut self, params: &Value) -> Value {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let args = params
            .get("arguments")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        if name == "tool" {
            return self.register(&args);
        }

        match self.tool_def(name) {
            Some(def) => {
                let outcome = executor::run(def, name, &args, &self.config, &self.cfg_dir());
                call_result(&outcome.text, outcome.is_error)
            }
            None => call_result(
                &format!("unknown tool '{name}'"),
                true,
            ),
        }
    }

    /// The `tool` meta-tool: parse the tool-add command, mutate the registry,
    /// persist the YAML.
    fn register(&mut self, args: &Map<String, Value>) -> Value {
        let command = match args.get("command").and_then(Value::as_str) {
            Some(c) => c,
            None => return call_result("missing 'command' argument", true),
        };
        let tokens = match tool_syntax::tokenize(command) {
            Ok(t) => t,
            Err(e) => return call_result(&format!("cannot parse command: {e}"), true),
        };
        match tool_syntax::parse(&tokens) {
            Ok(ToolCommand::Add { name, def }) => {
                if self.config.tools.contains_key(&name) {
                    let msg = format!("tool '{name}' already exists; remove it first or pick another name");
                    return call_result(&msg, true);
                }
                self.config.tools.insert(name.clone(), def);
                if let Err(e) = self.config.save(&self.path) {
                    // Roll back so the in-memory registry stays truthful.
                    self.config.tools.remove(&name);
                    return call_result(&format!("tool registered but not persisted: {e}"), true);
                }
                call_result(
                    &format!(
                        "tool '{name}' registered and saved to {}",
                        self.path.display()
                    ),
                    false,
                )
            }
            Ok(ToolCommand::Remove { name }) => {
                if self.config.tools.remove(&name).is_none() {
                    return call_result(&format!("tool '{name}' is not registered"), true);
                }
                if let Err(e) = self.config.save(&self.path) {
                    return call_result(&format!("tool removed but not persisted: {e}"), true);
                }
                call_result(
                    &format!("tool '{name}' removed; saved to {}", self.path.display()),
                    false,
                )
            }
            Err(e) => call_result(&format!("invalid tool command: {e}"), true),
        }
    }
}

fn call_result(text: &str, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error,
    })
}

fn result_response(id: Value, result: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
}

fn error_response(id: Value, code: i32, message: String) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
    .to_string()
}

fn initialize_result(params: &Value) -> Value {
    // Mirror the client's protocol version when it asks for one we know,
    // otherwise advertise our default.
    let version = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(PROTOCOL_VERSION);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": {
            "name": SERVER_NAME,
            "version": SERVER_VERSION,
        },
    })
}

/// Handle one incoming line; `None` means "no response" (notification).
pub fn handle_message(registry: &mut Registry, line: &str) -> Option<String> {
    let msg: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return Some(error_response(
                Value::Null,
                -32700,
                format!("parse error: {e}"),
            ))
        }
    };
    let id = msg.get("id").cloned();
    let method = msg
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let params = msg.get("params").cloned().unwrap_or(Value::Null);

    let id = id?; // notifications get no response

    match method.as_str() {
        "initialize" => Some(result_response(id, initialize_result(&params))),
        "ping" => Some(result_response(id, json!({}))),
        "tools/list" => Some(result_response(id, registry.tools_list())),
        "tools/call" => Some(result_response(id, registry.handle_call(&params))),
        _ => Some(error_response(
            id,
            -32601,
            format!("method not found: {method}"),
        )),
    }
}

/// Run the stdio server loop.
pub fn serve(path: PathBuf) -> Result<(), String> {
    let mut registry = Registry::load(path.clone())?;
    eprintln!(
        "{SERVER_NAME} {SERVER_VERSION}: serving {} tool(s) from {}",
        registry.config.tools.len(),
        path.display()
    );
    if !registry.crush_tools.is_empty() {
        eprintln!(
            "plus {} tool(s) read from {}",
            registry.crush_tools.len(),
            registry.crush_path.display()
        );
    }

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| format!("stdin: {e}"))?;
        if let Some(response) = handle_message(&mut registry, &line) {
            writeln!(out, "{response}").map_err(|e| format!("stdout: {e}"))?;
            out.flush().map_err(|e| format!("stdout: {e}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_registry(tag: &str) -> (Registry, PathBuf) {
        let dir = std::env::temp_dir().join(format!("ubik-test-{}-{}", tag, std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tools.yaml");
        // Point crush loading at a nonexistent file so the tests are
        // deterministic whatever is installed on the machine.
        std::fs::write(
            &path,
            format!("crush_config: {}\n", dir.join("no-crush.json").display()),
        )
        .unwrap();
        (Registry::load(path.clone()).unwrap(), dir)
    }

    fn parse_response(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn crush_tools_are_used_live_and_never_written() {
        let dir = std::env::temp_dir().join(format!("ubik-test-crush-live-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let crush_path = dir.join("crush.json");
        std::fs::write(
            &crush_path,
            r#"{
                "custom_tools": {
                    "crush_greet": {
                        "description": "Greet someone",
                        "command": "echo crush-hello",
                        "params": {"name": "Who to greet"},
                        "required": ["name"]
                    },
                    "greet": {
                        "description": "Crush's greet",
                        "command": "echo from-crush"
                    }
                }
            }"#,
        )
        .unwrap();
        // The config defines its own `greet`, which must win over crush's.
        let config_path = dir.join("tools.yaml");
        std::fs::write(
            &config_path,
            format!(
                "crush_config: {}\ntools:\n  greet:\n    description: Config's own greet\n    command: echo from-config\n",
                crush_path.display()
            ),
        )
        .unwrap();

        let mut reg = Registry::load(config_path.clone()).unwrap();
        // Both tools are listed, alongside the meta-tool.
        let names: Vec<String> = reg
            .tools_list()["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert!(names.contains(&"crush_greet".to_string()));
        assert!(names.contains(&"greet".to_string()));
        // The config's definition wins the clash.
        let resp = reg.handle_call(&json!({"name": "greet", "arguments": {}}));
        assert_eq!(resp["content"][0]["text"], "from-config\n");
        // A crush-only tool runs.
        let resp = reg.handle_call(&json!({"name": "crush_greet", "arguments": {}}));
        assert_eq!(resp["content"][0]["text"], "crush-hello\n");
        // Saving the config never persists crush tools.
        reg.config.save(&config_path).unwrap();
        let saved = std::fs::read_to_string(&config_path).unwrap();
        assert!(!saved.contains("crush_greet"));
        assert!(!saved.contains("from-crush"));
        // The crush file is read live: removing it removes the tool.
        std::fs::remove_file(&crush_path).unwrap();
        let reg2 = Registry::load(config_path).unwrap();
        assert!(reg2.tool_def("crush_greet").is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn initialize_and_list() {
        let (mut reg, dir) = temp_registry("init");
        let resp = handle_message(
            &mut reg,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
        )
        .unwrap();
        let v = parse_response(&resp);
        assert_eq!(v["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(v["result"]["serverInfo"]["name"], "ubik");

        let resp = handle_message(&mut reg, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .unwrap();
        let v = parse_response(&resp);
        let tools = v["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1); // just the meta-tool
        assert_eq!(tools[0]["name"], "tool");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn notifications_and_unknown_methods() {
        let (mut reg, dir) = temp_registry("notif");
        assert!(handle_message(&mut reg, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        let resp = handle_message(&mut reg, r#"{"jsonrpc":"2.0","id":9,"method":"bogus/method"}"#).unwrap();
        let v = parse_response(&resp);
        assert_eq!(v["error"]["code"], -32601);
        let resp = handle_message(&mut reg, "not json at all").unwrap();
        let v = parse_response(&resp);
        assert_eq!(v["error"]["code"], -32700);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn register_via_meta_tool_persists_and_lists() {
        let (mut reg, dir) = temp_registry("register");
        let call = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "tool",
                "arguments": { "command": "add echo_tool --description \"Echo\" --param text \"Text to echo\" --required text --command 'echo \"$text\"'" }
            }
        })
        .to_string();
        let resp = handle_message(&mut reg, &call).unwrap();
        let v = parse_response(&resp);
        assert_eq!(v["result"]["isError"], false, "{resp}");

        // Now visible in tools/list...
        let resp = handle_message(&mut reg, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .unwrap();
        let v = parse_response(&resp);
        let names: Vec<&str> = v["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"echo_tool"), "{names:?}");

        // ...and persisted to disk.
        let reloaded = Config::load(&reg.path).unwrap();
        assert!(reloaded.tools.contains_key("echo_tool"));

        // Callable end to end.
        let call = json!({
            "jsonrpc":"2.0", "id": 3, "method": "tools/call",
            "params": { "name": "echo_tool", "arguments": { "text": "hello mcp" } }
        })
        .to_string();
        let resp = handle_message(&mut reg, &call).unwrap();
        let v = parse_response(&resp);
        assert_eq!(v["result"]["isError"], false, "{resp}");
        assert_eq!(v["result"]["content"][0]["text"], "hello mcp\n");

        // Removal.
        let call = json!({
            "jsonrpc":"2.0", "id": 4, "method": "tools/call",
            "params": { "name": "tool", "arguments": { "command": "remove echo_tool" } }
        })
        .to_string();
        let resp = handle_message(&mut reg, &call).unwrap();
        let v = parse_response(&resp);
        assert_eq!(v["result"]["isError"], false, "{resp}");
        assert!(!Config::load(&reg.path).unwrap().tools.contains_key("echo_tool"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn meta_tool_rejects_duplicates_and_bad_syntax() {
        let (mut reg, dir) = temp_registry("reject");
        let add = json!({
            "jsonrpc":"2.0", "id": 1, "method": "tools/call",
            "params": { "name": "tool", "arguments": { "command": "add t1 --command 'true'" } }
        })
        .to_string();
        handle_message(&mut reg, &add).unwrap();
        // Duplicate.
        let resp = handle_message(&mut reg, &add).unwrap();
        let v = parse_response(&resp);
        assert_eq!(v["result"]["isError"], true);
        assert!(v["result"]["content"][0]["text"].as_str().unwrap().contains("already exists"));
        // Bad syntax.
        let bad = json!({
            "jsonrpc":"2.0", "id": 2, "method": "tools/call",
            "params": { "name": "tool", "arguments": { "command": "add x --bogus y" } }
        })
        .to_string();
        let resp = handle_message(&mut reg, &bad).unwrap();
        let v = parse_response(&resp);
        assert_eq!(v["result"]["isError"], true);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unknown_tool_is_in_band_error() {
        let (mut reg, dir) = temp_registry("unknown");
        let call = json!({
            "jsonrpc":"2.0", "id": 1, "method": "tools/call",
            "params": { "name": "nope", "arguments": {} }
        })
        .to_string();
        let resp = handle_message(&mut reg, &call).unwrap();
        let v = parse_response(&resp);
        assert_eq!(v["result"]["isError"], true);
        assert!(v["result"]["content"][0]["text"].as_str().unwrap().contains("unknown tool"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
