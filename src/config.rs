//! YAML configuration model: the tool registry persisted by the server.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_TIMEOUT_SECS: u64 = 60;

pub const CONFIG_HEADER: &str = "\
# Managed by ubik.
# Edit by hand, or register tools with the add syntax:
#   ubik tool add NAME --description \"...\" --command '...' \
--param p \"desc\" --required p
# The server rewrites this file whenever tools are registered through it.
";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    /// Directory that relative `script:` paths resolve against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Working directory for command/script execution. Defaults to `location`
    /// (or the config file's directory).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    /// Path to a Crush config (`crush.json`) whose `custom_tools` are used
    /// directly, read-only, alongside this file's tools. Unset means
    /// crush's own location (`~/.config/crush/crush.json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crush_config: Option<String>,
    #[serde(default)]
    pub tools: BTreeMap<String, ToolDef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub description: String,
    /// Path to a script, resolved against `location` when relative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    /// Inline shell command. Params become env vars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Timeout in seconds; defaults to 60.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, ParamDef>,
    /// Full JSON Schema for the input; overrides `params` when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Value>,
}

/// A parameter: either a bare string (its description) or a full definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ParamDef {
    Short(String),
    Full(ParamFull),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParamFull {
    pub description: String,
    #[serde(default = "default_param_type")]
    pub r#type: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub required: bool,
}

fn default_param_type() -> String {
    "string".to_string()
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl ParamDef {
    pub fn description(&self) -> &str {
        match self {
            ParamDef::Short(s) => s,
            ParamDef::Full(p) => &p.description,
        }
    }

    pub fn type_(&self) -> &str {
        match self {
            ParamDef::Short(_) => "string",
            ParamDef::Full(p) => &p.r#type,
        }
    }

    pub fn required(&self) -> bool {
        match self {
            ParamDef::Short(_) => false,
            ParamDef::Full(p) => p.required,
        }
    }
}

impl ToolDef {
    /// Build the MCP `inputSchema` for this tool: the explicit `schema` when
    /// given, otherwise one generated from `params`.
    pub fn input_schema(&self) -> Value {
        if let Some(s) = &self.schema {
            return s.clone();
        }
        let mut properties = Map::new();
        let mut required: Vec<String> = Vec::new();
        for (name, param) in &self.params {
            properties.insert(
                name.clone(),
                json!({
                    "type": param.type_(),
                    "description": param.description(),
                }),
            );
            if param.required() {
                required.push(name.clone());
            }
        }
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
        let config: Config = serde_yaml::from_str(&text)
            .map_err(|e| format!("invalid config {}: {e}", path.display()))?;
        config.validate().map_err(|e| format!("invalid config {}: {e}", path.display()))?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        for (name, def) in &self.tools {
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
        let body = serde_yaml::to_string(self)
            .map_err(|e| format!("cannot serialize config: {e}"))?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        fs::write(path, format!("{CONFIG_HEADER}{body}"))
            .map_err(|e| format!("cannot write {}: {e}", path.display()))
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
    fn yaml_round_trip() {
        let mut config = Config {
            location: Some("./scripts".into()),
            workdir: None,
            crush_config: None,
            tools: BTreeMap::new(),
        };
        config.tools.insert(
            "greet".into(),
            ToolDef {
                description: "Greet someone by name".into(),
                script: None,
                command: Some("echo \"Hello, $name\"".into()),
                timeout: Some(120),
                env: [("GREETING_PREFIX".to_string(), "Hello".into())]
                    .into_iter()
                    .collect(),
                params: [(
                    "name".to_string(),
                    ParamDef::Full(ParamFull {
                        description: "Who to greet".into(),
                        r#type: "string".into(),
                        required: true,
                    }),
                )]
                .into_iter()
                .collect(),
                schema: None,
            },
        );
        let text = serde_yaml::to_string(&config).unwrap();
        let back: Config = serde_yaml::from_str(&text).unwrap();
        assert_eq!(back.tools["greet"].command.as_deref(), Some("echo \"Hello, $name\""));
        assert!(back.tools["greet"].params["name"].required());
        assert_eq!(back.tools["greet"].env["GREETING_PREFIX"], "Hello");
    }

    #[test]
    fn short_param_form() {
        let text = "tools:\n  t:\n    description: d\n    command: echo\n    params:\n      x: The x\n";
        let config: Config = serde_yaml::from_str(text).unwrap();
        let p = &config.tools["t"].params["x"];
        assert_eq!(p.description(), "The x");
        assert_eq!(p.type_(), "string");
        assert!(!p.required());
    }

    #[test]
    fn input_schema_from_params() {
        let def = ToolDef {
            description: "d".into(),
            script: None,
            command: Some("true".into()),
            timeout: None,
            env: BTreeMap::new(),
            params: [
                ("a".to_string(), ParamDef::Full(ParamFull {
                    description: "A".into(),
                    r#type: "string".into(),
                    required: true,
                })),
                ("b".to_string(), ParamDef::Short("B".into())),
            ]
            .into_iter()
            .collect(),
            schema: None,
        };
        let s = def.input_schema();
        assert_eq!(s["type"], "object");
        assert_eq!(s["properties"]["a"]["type"], "string");
        assert_eq!(s["properties"]["b"]["description"], "B");
        assert_eq!(s["required"][0], "a");
        assert_eq!(s["additionalProperties"], false);
    }

    #[test]
    fn input_schema_override() {
        let def = ToolDef {
            description: "d".into(),
            script: None,
            command: Some("true".into()),
            timeout: None,
            env: BTreeMap::new(),
            params: BTreeMap::new(),
            schema: Some(json!({"type": "object", "properties": {"x": {}}})),
        };
        assert_eq!(def.input_schema()["properties"]["x"], json!({}));
    }

    #[test]
    fn validate_rejects_both_script_and_command() {
        let config: Config = serde_yaml::from_str(
            "tools:\n  t:\n    description: d\n    script: s.sh\n    command: echo\n",
        )
        .unwrap();
        assert!(config.validate().is_err());
    }
}
