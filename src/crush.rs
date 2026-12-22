//! Use [Crush](https://github.com/charmbracelet/crush) tool definitions
//! directly.
//!
//! Crush keeps custom tools in its JSON config (`crush.json`, usually
//! `~/.config/crush/crush.json`) under `custom_tools`: a name-to-definition
//! map written by `tool add` in its plugin scripts. The registry reads that
//! file live, alongside its own config — serve, `tool list` and `run` see
//! crush tools with no import step. Each definition carries the same shape
//! ubik registers — `description`, `command`, `params`, `required`,
//! `schema`, `timeout`, `env` — plus crush-only keys (`actions`, `source`,
//! `title`, `summary`, `skip_permission`) that have no ubik equivalent and
//! are ignored.
//!
//! The crush file is never written to: registering or removing tools still
//! only rewrites the ubik config, and a name defined in both keeps the ubik
//! definition. Disabled tools and tools whose behaviour only exists through
//! crush `actions` are skipped and reported.

use crate::config::{ParamDef, ParamFull, ToolDef};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Where crush keeps its global config, mirroring its own lookup:
/// `$CRUSH_GLOBAL_CONFIG/crush.json`, else `crush.json` under
/// `$XDG_CONFIG_HOME` (or `~/.config`) `/crush`.
pub fn default_crush_config_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("CRUSH_GLOBAL_CONFIG") {
        return PathBuf::from(dir).join("crush.json");
    }
    let config_root = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"),
    };
    config_root.join("crush").join("crush.json")
}

/// The tools read from a crush config, plus what was skipped and why (for
/// the stderr report).
#[derive(Debug, Default)]
pub struct CrushTools {
    pub tools: BTreeMap<String, ToolDef>,
    pub skipped: Vec<(String, String)>,
}

/// Read and convert the `custom_tools` of a parsed crush config. A config
/// without `custom_tools` (crush.json holding only model settings, say)
/// contributes nothing. Names in `existing` are skipped — the ubik config's
/// own definitions win.
pub fn parse(crush: &Value, existing: &BTreeMap<String, ToolDef>) -> CrushTools {
    let mut out = CrushTools::default();
    let Some(custom_tools) = crush.get("custom_tools").and_then(Value::as_object) else {
        return out;
    };
    for (name, def) in custom_tools {
        let Some(obj) = def.as_object() else {
            out.skipped
                .push((name.clone(), "definition is not an object".into()));
            continue;
        };
        if obj.get("disabled").and_then(Value::as_bool).unwrap_or(false) {
            out.skipped.push((name.clone(), "disabled in crush".into()));
            continue;
        }
        let command = obj.get("command").and_then(Value::as_str).unwrap_or("");
        if command.is_empty() {
            let reason = if obj.get("actions").is_some_and(Value::is_object) {
                "crush `actions` tools have no ubik equivalent".to_string()
            } else {
                "no command".to_string()
            };
            out.skipped.push((name.clone(), reason));
            continue;
        }
        if existing.contains_key(name) {
            out.skipped
                .push((name.clone(), "already defined in the config".into()));
            continue;
        }
        out.tools.insert(name.clone(), convert(obj, command));
    }
    out
}

/// Convert one crush `CustomToolConfig` object into a ubik `ToolDef`.
/// `command` is passed in already validated as non-empty.
fn convert(obj: &Map<String, Value>, command: &str) -> ToolDef {
    let description = obj
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let timeout = obj.get("timeout").and_then(Value::as_u64);
    let env: BTreeMap<String, String> = obj
        .get("env")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let schema = obj.get("schema").filter(|s| s.is_object()).cloned();

    let required: Vec<String> = obj
        .get("required")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let mut params = BTreeMap::new();
    if let Some(declared) = obj.get("params").and_then(Value::as_object) {
        for (pname, pval) in declared {
            let description = pval.as_str().unwrap_or("").to_string();
            let def = if required.iter().any(|r| r == pname) {
                ParamDef::Full(ParamFull {
                    description,
                    r#type: "string".into(),
                    required: true,
                })
            } else {
                ParamDef::Short(description)
            };
            params.insert(pname.clone(), def);
        }
    }
    // A `required` entry without a params entry still constrains the model.
    for r in &required {
        params.entry(r.clone()).or_insert_with(|| {
            ParamDef::Full(ParamFull {
                description: String::new(),
                r#type: "string".into(),
                required: true,
            })
        });
    }

    ToolDef {
        description,
        script: None,
        command: Some(command.to_string()),
        timeout,
        env,
        params,
        schema,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn crush_config() -> Value {
        json!({
            "model": {"name": "anthropic/claude"},
            "custom_tools": {
                "greet": {
                    "description": "Greet someone by name",
                    "command": "echo \"Hello, $name\"",
                    "params": {"name": "Who to greet"},
                    "required": ["name"],
                    "timeout": 120,
                    "env": {"GREETING_PREFIX": "Hello"},
                    "source": "~/.config/crush/plugins/greet.sh",
                    "skip_permission": true,
                    "title": "Greeting"
                },
                "deploy": {
                    "description": "Deploy the current branch",
                    "command": "./deploy.sh \"$branch\"",
                    "params": {"branch": "Branch to deploy", "dry_run": "Dry run"},
                    "required": ["branch"]
                },
                "hidden": {
                    "description": "Disabled tool",
                    "command": "echo hi",
                    "disabled": true
                },
                "multi_action": {
                    "description": "Tool split into actions",
                    "actions": {"search": {"command": "grep -r \"$query\" ."}},
                    "schema": {"type": "object", "properties": {"query": {"type": "string"}}}
                }
            }
        })
    }

    #[test]
    fn converts_params_required_env_and_timeout() {
        let parsed = parse(&crush_config(), &BTreeMap::new());
        assert_eq!(parsed.tools.len(), 2);
        // hidden and multi_action are reported as skipped
        assert_eq!(parsed.skipped.len(), 2);

        let greet = &parsed.tools["greet"];
        assert_eq!(greet.description, "Greet someone by name");
        assert_eq!(greet.command.as_deref(), Some("echo \"Hello, $name\""));
        assert_eq!(greet.timeout, Some(120));
        assert_eq!(greet.env["GREETING_PREFIX"], "Hello");
        assert!(greet.schema.is_none());
        // `name` is required, so it converts to the full definition.
        assert!(greet.params["name"].required());
        assert_eq!(greet.params["name"].description(), "Who to greet");
        // deploy: `branch` is required, `dry_run` stays optional.
        let deploy = &parsed.tools["deploy"];
        assert!(deploy.params["branch"].required());
        assert_eq!(deploy.params["branch"].description(), "Branch to deploy");
        assert!(!deploy.params["dry_run"].required());
        assert_eq!(deploy.params["dry_run"].description(), "Dry run");
    }

    #[test]
    fn existing_names_win() {
        let mut existing = BTreeMap::new();
        let parsed = parse(&crush_config(), &existing);
        existing.extend(parsed.tools.clone());

        let again = parse(&crush_config(), &existing);
        assert!(again.tools.is_empty());
        assert_eq!(again.skipped.len(), 4);
        assert!(again
            .skipped
            .iter()
            .any(|(name, reason)| name == "greet" && reason.contains("already defined")));
    }

    #[test]
    fn skips_disabled_and_action_only_tools() {
        let parsed = parse(&crush_config(), &BTreeMap::new());
        assert!(!parsed.tools.contains_key("hidden"));
        assert!(!parsed.tools.contains_key("multi_action"));
        let reasons: Vec<_> = parsed.skipped.iter().map(|(_, r)| r.as_str()).collect();
        assert!(reasons.contains(&"disabled in crush"));
        assert!(reasons.iter().any(|r| r.contains("actions")));
    }

    #[test]
    fn required_without_params_entry_is_kept() {
        let crush = json!({
            "custom_tools": {
                "notify": {
                    "description": "Notify a channel",
                    "command": "notify \"$channel\"",
                    "required": ["channel"]
                }
            }
        });
        let parsed = parse(&crush, &BTreeMap::new());
        assert!(parsed.tools["notify"].params["channel"].required());
    }

    #[test]
    fn schema_is_carried_over() {
        let crush = json!({
            "custom_tools": {
                "fetch_data": {
                    "description": "Fetch structured data",
                    "command": "mycli fetch",
                    "schema": {
                        "type": "object",
                        "properties": {"ids": {"type": "array", "items": {"type": "string"}}},
                        "required": ["ids"]
                    }
                }
            }
        });
        let parsed = parse(&crush, &BTreeMap::new());
        let schema = parsed.tools["fetch_data"].schema.as_ref().unwrap();
        assert_eq!(schema["required"], json!(["ids"]));
    }

    #[test]
    fn no_custom_tools_contributes_nothing() {
        let parsed = parse(&json!({"model": {"name": "x"}}), &BTreeMap::new());
        assert!(parsed.tools.is_empty());
        assert!(parsed.skipped.is_empty());
    }
}
