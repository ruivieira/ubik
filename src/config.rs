//! JSON configuration model: the tool registry persisted by the server.
//!
//! The file follows Crush's `custom_tools` schema: a JSON object mapping
//! tool names to definitions with `description`, `command`, `params`
//! (name → description), `required` (a list), `schema`, `timeout` and `env`.
//! Keys ubik has no equivalent for (`actions`, `disabled`, `source`,
//! `title`, `summary`, `skip_permission`, …) are kept as-is and survive a
//! rewrite, so a Crush config file works as ubik's config and vice versa.
//! `script` (dispatch a file by extension), `location` and `workdir` are
//! ubik extensions Crush ignores.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    /// Directory that relative `script:` paths resolve against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Working directory for command/script execution. Defaults to `location`
    /// (or the config file's directory).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    #[serde(default)]
    pub custom_tools: BTreeMap<String, ToolDef>,
    /// Everything else in the file (`model`, …), kept across a rewrite.
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolDef {
    #[serde(default)]
    pub description: String,
    /// Inline shell command. Params become env vars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Path to a script (ubik extension), resolved against `location` when
    /// relative. Exactly one of `script`/`command` must be set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    /// Timeout in seconds; defaults to 60.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Parameter name → description. Types come from `schema` when present.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
    /// Names of the parameters the model must supply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required: Vec<String>,
    /// Full JSON Schema for the input; overrides `params` when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Value>,
    /// Keys ubik has no equivalent for (`actions`, `disabled`, `source`,
    /// `title`, `summary`, `skip_permission`), kept across a rewrite.
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

impl ToolDef {
    /// A `disabled: true` tool is hidden, as in Crush.
    pub fn is_disabled(&self) -> bool {
        self.extra.get("disabled").and_then(Value::as_bool).unwrap_or(false)
    }

    /// Build the MCP `inputSchema` for this tool: the explicit `schema` when
    /// given, otherwise one generated from `params` and `required`.
    pub fn input_schema(&self) -> Value {
        if let Some(s) = &self.schema {
            return s.clone();
        }
        let mut properties = Map::new();
        for (name, description) in &self.params {
            properties.insert(
                name.clone(),
                json!({
                    "type": "string",
                    "description": description,
                }),
            );
        }
        let required: Vec<Value> = self.required.iter().map(|s| Value::from(s.as_str())).collect();
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        })
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, String> {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        };
        let config: Config = serde_json::from_str(&text)
            .map_err(|e| format!("invalid config {}: {e}", path.display()))?;
        config.validate().map_err(|e| format!("invalid config {}: {e}", path.display()))?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        for (name, def) in &self.custom_tools {
            if def.is_disabled() {
                continue;
            }
            match (&def.script, &def.command) {
                (Some(_), Some(_)) => {
                    return Err(format!(
                        "tool '{name}' declares both `script` and `command`; pick one"
                    ))
                }
                (None, None) => {
                    return Err(format!(
                        "tool '{name}' declares neither `script` nor `command`"
                    ))
                }
                _ => {}
            }
            if let Some(s) = &def.schema {
                if !s.is_object() {
                    return Err(format!("tool '{name}': schema must be a JSON object"));
                }
            }
        }
        Ok(())
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut body = serde_json::to_string_pretty(self)
            .map_err(|e| format!("cannot serialize config: {e}"))?;
        body.push('\n');
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        fs::write(path, body).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// Resolve a tool's script path relative to `location`, then the config
    /// file's directory, then as-is.
    pub fn resolve_script(&self, script: &str, cfg_dir: &Path) -> PathBuf {
        let p = Path::new(script);
        if p.is_absolute() {
            return p.to_path_buf();
        }
        if let Some(loc) = &self.location {
            let base = if Path::new(loc).is_absolute() {
                PathBuf::from(loc)
            } else {
                cfg_dir.join(loc)
            };
            let joined = base.join(p);
            if joined.exists() {
                return joined;
            }
        }
        let fallback = cfg_dir.join(p);
        if fallback.exists() {
            return fallback;
        }
        // Not found anywhere; report against the canonical base for a
        // useful error message.
        self.location
            .as_ref()
            .map(|loc| {
                let base = if Path::new(loc).is_absolute() {
                    PathBuf::from(loc)
                } else {
                    cfg_dir.join(loc)
                };
                base.join(p)
            })
            .unwrap_or(fallback)
    }

    /// Working directory for execution.
    pub fn workdir(&self, cfg_dir: &Path) -> PathBuf {
        if let Some(w) = &self.workdir {
            let p = Path::new(w);
            return if p.is_absolute() {
                p.to_path_buf()
            } else {
                cfg_dir.join(p)
            };
        }
        if let Some(loc) = &self.location {
            let p = Path::new(loc);
            return if p.is_absolute() {
                p.to_path_buf()
            } else {
                cfg_dir.join(p)
            };
        }
        cfg_dir.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_round_trip_keeps_unknown_keys() {
        let text = r#"{
            "model": {"name": "claude"},
            "custom_tools": {
                "greet": {
                    "description": "Greet someone by name",
                    "command": "echo \"Hello, $name\"",
                    "params": {"name": "Who to greet"},
                    "required": ["name"],
                    "timeout": 120,
                    "env": {"GREETING_PREFIX": "Hello"},
                    "source": "~/.config/plugins/greet.sh",
                    "skip_permission": true,
                    "title": "Greeting"
                }
            }
        }"#;
        let config: Config = serde_json::from_str(text).unwrap();
        let greet = &config.custom_tools["greet"];
        assert_eq!(greet.description, "Greet someone by name");
        assert_eq!(greet.params["name"], "Who to greet");
        assert_eq!(greet.required, vec!["name"]);
        assert_eq!(greet.timeout, Some(120));
        assert_eq!(greet.env["GREETING_PREFIX"], "Hello");
        assert_eq!(greet.extra["skip_permission"], json!(true));

        let saved = serde_json::to_string_pretty(&config).unwrap();
        let back: Config = serde_json::from_str(&saved).unwrap();
        // Unknown keys survive the rewrite, both at the top level and
        // inside a tool.
        assert_eq!(back.extra["model"]["name"], "claude");
        assert_eq!(back.custom_tools["greet"].extra["title"], "Greeting");
        assert_eq!(
            back.custom_tools["greet"].command.as_deref(),
            Some("echo \"Hello, $name\"")
        );
    }

    #[test]
    fn input_schema_from_params_and_required() {
        let def = ToolDef {
            description: "d".into(),
            command: Some("true".into()),
            params: [("a".to_string(), "A".into()), ("b".to_string(), "B".into())]
                .into_iter()
                .collect(),
            required: vec!["a".to_string()],
            ..ToolDef::default()
        };
        let s = def.input_schema();
        assert_eq!(s["type"], "object");
        assert_eq!(s["properties"]["a"]["type"], "string");
        assert_eq!(s["properties"]["a"]["description"], "A");
        assert_eq!(s["required"][0], "a");
        assert_eq!(s["additionalProperties"], false);
    }

    #[test]
    fn input_schema_override() {
        let def = ToolDef {
            description: "d".into(),
            command: Some("true".into()),
            schema: Some(json!({"type": "object", "properties": {"x": {}}})),
            ..ToolDef::default()
        };
        assert_eq!(def.input_schema()["properties"]["x"], json!({}));
    }

    #[test]
    fn disabled_is_detected_but_not_required() {
        let def = ToolDef {
            description: "d".into(),
            command: None,
            extra: serde_json::from_str(r#"{"disabled": true}"#).unwrap(),
            ..ToolDef::default()
        };
        assert!(def.is_disabled());
        // Neither script nor command, but disabled: validation skips it.
        let config = Config {
            custom_tools: [("x".to_string(), def)].into_iter().collect(),
            ..Config::default()
        };
        assert!(config.validate().is_ok());
    }

    #[test]
    fn validate_rejects_both_script_and_command() {
        let config: Config = serde_json::from_str(
            r#"{"custom_tools": {"t": {"description": "d", "script": "s.sh", "command": "echo"}}}"#,
        )
        .unwrap();
        assert!(config.validate().is_err());
    }
}
