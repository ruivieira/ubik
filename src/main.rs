//! ubik: a script-runner MCP server with shell-style tool registration.

mod config;
mod tool_syntax;
mod crush;
mod executor;
mod mcp;

use serde_json::{Map, Value};
use tool_syntax::ToolCommand;
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
ubik: a script-runner MCP server with shell-style tool registration

Usage:
  ubik [serve] [--config PATH]       Run the MCP stdio server (default)
  ubik tool add NAME FLAGS...         Register a tool (add syntax)
  ubik tool remove NAME               Remove a tool
  ubik tool list [--config PATH]      List registered tools
  ubik run NAME [KEY=VALUE ...]       Run a registered tool directly

Tool flags (add syntax):
  --description \"...\"       What the model reads to decide when to use it
  --param NAME \"desc\"       Declare a parameter (repeatable)
  --required NAME            Mark a parameter required (repeatable)
  --command 'echo \"$name\"'   Shell command; params become env vars,
                             the JSON input is also on stdin
  --timeout SECONDS          Default 60
  --env KEY VALUE            Extra env vars for the command (repeatable)
  --schema '{...}'           Full JSON Schema, overrides --param

Run arguments:
  KEY=VALUE                  Each becomes an env var for the tool, like the
                             MCP server passes them. A value that parses as
                             JSON (true, 42, [1,2]) arrives typed; anything
                             else arrives as the literal string.

Config: --config PATH, else $UBIK_CONFIG, else ./tools.yaml.
Crush tool definitions (custom_tools in crush.json, usually
~/.config/crush/crush.json) are read live alongside the config and are
never written; see the README for the `crush_config:` override.
Script tools resolve relative paths against `location` in the config.";

fn default_config_path() -> PathBuf {
    std::env::var_os("UBIK_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("tools.yaml"))
}

/// Extract `--config PATH` from the args, leaving the rest in order.
fn split_config_flag(args: &[String]) -> Result<(Option<PathBuf>, Vec<String>), String> {
    let mut config = None;
    let mut rest = Vec::new();
    let mut skip_next = false;
    for (i, arg) in args.iter().enumerate() {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "--config" {
            let value = args
                .get(i + 1)
                .ok_or("--config needs a path")?;
            config = Some(PathBuf::from(value));
            skip_next = true;
        } else {
            rest.push(arg.clone());
        }
    }
    Ok((config, rest))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ubik: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Vec<String>) -> Result<(), String> {
    let (config_flag, args) = split_config_flag(&args)?;
    let config_path = config_flag.unwrap_or_else(default_config_path);

    match args.first().map(String::as_str) {
        None | Some("serve") => {
            if args.len() > 1 {
                return Err(format!("unexpected argument: {}", args[1]));
            }
            mcp::serve(config_path)
        }
        Some("tool") => cli_tool(&config_path, &args[1..]),
        Some("run") => cli_run(&config_path, &args[1..]),
        Some("--help") | Some("-h") => {
            println!("{USAGE}");
            Ok(())
        }
        Some("--version") | Some("-v") => {
            println!("{} {}", mcp::SERVER_NAME, mcp::SERVER_VERSION);
            Ok(())
        }
        Some(other) => Err(format!(
            "unknown command '{other}'; try --help"
        )),
    }
}

/// `ubik run NAME [KEY=VALUE ...]`: run a registered tool directly, with
/// the same executor and the same parameter passing the MCP server uses.
fn cli_run(config_path: &PathBuf, args: &[String]) -> Result<(), String> {
    let (config_flag, args) = split_config_flag(args)?;
    let config_path = config_flag.unwrap_or_else(|| config_path.clone());

    let name = args
        .first()
        .ok_or("`run` needs a tool name (try `tool list`)")?
        .clone();
    let params = parse_run_params(&args[1..])?;

    let registry = mcp::Registry::load(config_path.clone())?;
    let def = registry
        .tool_def(&name)
        .ok_or_else(|| {
            format!(
                "tool '{name}' is not registered in {} (try `tool list`)",
                config_path.display()
            )
        })?
        .clone();
    let outcome = executor::run(&def, &name, &params, &registry.config, &registry.cfg_dir());
    if outcome.is_error {
        return Err(outcome.text);
    }
    print!("{}", outcome.text);
    Ok(())
}

/// Turn `KEY=VALUE` arguments into the executor's input map. A value that
/// parses as JSON arrives typed (true, 42, [1,2]); anything else arrives as
/// the literal string, so URLs and free text need no quoting.
fn parse_run_params(args: &[String]) -> Result<Map<String, Value>, String> {
    let mut params = Map::new();
    for arg in args {
        let (key, value) = arg
            .split_once('=')
            .ok_or_else(|| format!("expected KEY=VALUE, got '{arg}'"))?;
        if key.is_empty() {
            return Err(format!("empty parameter name in '{arg}'"));
        }
        let value: Value =
            serde_json::from_str(value).unwrap_or(Value::String(value.to_string()));
        params.insert(key.to_string(), value);
    }
    Ok(params)
}

fn cli_tool(config_path: &PathBuf, args: &[String]) -> Result<(), String> {
    let (config_flag, args) = split_config_flag(args)?;
    let config_path = config_flag.unwrap_or_else(|| config_path.clone());
    match args.first().map(String::as_str) {
        Some("list") => {
            let registry = mcp::Registry::load(config_path.clone())?;
            if registry.config.tools.is_empty() && registry.crush_tools.is_empty() {
                println!("no tools registered in {}", config_path.display());
                return Ok(());
            }
            for (name, def) in &registry.config.tools {
                let backend = def
                    .script
                    .as_deref()
                    .map(|s| format!("script: {s}"))
                    .or_else(|| def.command.as_deref().map(|c| format!("command: {c}")))
                    .unwrap_or_else(|| "?".into());
                println!("{name}\n  {}\n  {backend}", def.description);
            }
            if !registry.crush_tools.is_empty() {
                println!(
                    "\ncrush tools (read live from {}):",
                    registry.crush_path.display()
                );
                for (name, def) in &registry.crush_tools {
                    println!(
                        "{name}\n  {}\n  command: {}",
                        def.description,
                        def.command.as_deref().unwrap_or("?")
                    );
                }
            }
            Ok(())
        }
        Some(_) => {
            // `tool add ...` / `tool remove ...`: same parser as the MCP
            // meta-tool.
            let tokens: Vec<String> = args.to_vec();
            match tool_syntax::parse(&tokens)? {
                ToolCommand::Add { name, def } => {
                    let mut registry = mcp::Registry::load(config_path.clone())?;
                    if registry.config.tools.contains_key(&name) {
                        return Err(format!("tool '{name}' already exists in {}", config_path.display()));
                    }
                    registry.config.tools.insert(name.clone(), def);
                    registry.config.save(&config_path)?;
                    println!("tool '{name}' registered and saved to {}", config_path.display());
                    Ok(())
                }
                ToolCommand::Remove { name } => {
                    let mut registry = mcp::Registry::load(config_path.clone())?;
                    if registry.config.tools.remove(&name).is_none() {
                        return Err(format!("tool '{name}' is not registered"));
                    }
                    registry.config.save(&config_path)?;
                    println!("tool '{name}' removed; saved to {}", config_path.display());
                    Ok(())
                }
            }
        }
        None => Err("`tool` needs a subcommand: add, remove or list".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn run_params_parse_json_values_and_strings() {
        let params = parse_run_params(&args(&[
            "name=World",
            "url=https://github.com/o/r/pull/1",
            "use_worktree=true",
            "limit=42",
            "items=[1,2]",
            "empty=",
        ]))
        .unwrap();
        assert_eq!(params["name"], Value::String("World".into()));
        // A URL is not valid JSON, so it arrives as the literal string.
        assert_eq!(
            params["url"],
            Value::String("https://github.com/o/r/pull/1".into())
        );
        assert_eq!(params["use_worktree"], Value::Bool(true));
        assert_eq!(params["limit"], serde_json::json!(42));
        assert_eq!(params["items"], serde_json::json!([1, 2]));
        assert_eq!(params["empty"], Value::String("".into()));
    }

    #[test]
    fn run_params_reject_bare_words() {
        let err = parse_run_params(&args(&["justaname"])).unwrap_err();
        assert!(err.contains("KEY=VALUE"), "{err}");
        let err = parse_run_params(&args(&["=x"])).unwrap_err();
        assert!(err.contains("empty parameter name"), "{err}");
    }
}
