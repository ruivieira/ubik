//! ubik-mcp: a script-runner MCP server with shell-style tool registration.

mod config;
mod tool_syntax;
mod executor;
mod mcp;

use tool_syntax::ToolCommand;
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
ubik-mcp: a script-runner MCP server with shell-style tool registration

Usage:
  ubik-mcp [serve] [--config PATH]      Run the MCP stdio server (default)
  ubik-mcp tool add NAME FLAGS...        Register a tool (add syntax)
  ubik-mcp tool remove NAME              Remove a tool
  ubik-mcp tool list [--config PATH]     List registered tools

Tool flags (add syntax):
  --description \"...\"       What the model reads to decide when to use it
  --param NAME \"desc\"       Declare a parameter (repeatable)
  --required NAME            Mark a parameter required (repeatable)
  --command 'echo \"$name\"'   Shell command; params become env vars,
                             the JSON input is also on stdin
  --timeout SECONDS          Default 60
  --env KEY VALUE            Extra env vars for the command (repeatable)
  --schema '{...}'           Full JSON Schema, overrides --param

Config: --config PATH, else $UBIK_MCP_CONFIG, else ./tools.yaml.
Script tools resolve relative paths against `location` in the config.";

fn default_config_path() -> PathBuf {
    std::env::var_os("UBIK_MCP_CONFIG")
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
            eprintln!("ubik-mcp: {e}");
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

fn cli_tool(config_path: &PathBuf, args: &[String]) -> Result<(), String> {
    let (config_flag, args) = split_config_flag(args)?;
    let config_path = config_flag.unwrap_or_else(|| config_path.clone());

    match args.first().map(String::as_str) {
        Some("list") => {
            let registry = mcp::Registry::load(config_path.clone())?;
            if registry.config.tools.is_empty() {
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
