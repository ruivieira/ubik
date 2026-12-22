//! Parser for the tool-add syntax:
//!
//! ```text
//! tool add NAME \
//!   --description "..." \
//!   --param NAME "description" --required NAME \
//!   --command 'shell command using $NAME' \
//!   [--timeout SECONDS] [--env KEY VALUE] [--schema '{...json...}'] \
//!   [--skip-permission true|false]
//! tool remove NAME
//! ```
//!
//! The same parser backs the CLI (`ubik-mcp tool add ...`) and the MCP
//! meta-tool `tool` (input: `{"command": "add NAME ..."}`).

use crate::config::{ParamDef, ParamFull, ToolDef};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug)]
pub enum ToolCommand {
    Add { name: String, def: ToolDef },
    Remove { name: String },
}

/// Tokenize a command string shell-style: single quotes are literal,
/// double quotes allow `\"` and `\\` escapes, backslash escapes any char.
pub fn tokenize(input: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut has_token = false;
    let mut chars = input.chars().peekable();

    fn push(tokens: &mut Vec<String>, cur: &mut String, has_token: bool) {
        if has_token || !cur.is_empty() {
            tokens.push(std::mem::take(cur));
        }
    }

    loop {
        let c = match chars.next() {
            Some(c) => c,
            None => break,
        };
        if c == '\'' {
            loop {
                match chars.next() {
                    Some('\'') => break,
                    Some(c) => cur.push(c),
                    None => return Err("unterminated single quote".into()),
                }
            }
            has_token = true;
        } else if c == '"' {
            loop {
                match chars.next() {
                    Some('"') => break,
                    Some('\\') => match chars.next() {
                        Some(c) => cur.push(c),
                        None => return Err("dangling backslash".into()),
                    },
                    Some(c) => cur.push(c),
                    None => return Err("unterminated double quote".into()),
                }
            }
            has_token = true;
        } else if c == '\\' {
            match chars.next() {
                // Backslash-newline is a line continuation: skip both.
                Some('\n') => {}
                Some(c) => {
                    cur.push(c);
                    has_token = true;
                }
                None => return Err("dangling backslash".into()),
            }
        } else if c.is_whitespace() {
            if has_token || !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            has_token = false;
        } else {
            cur.push(c);
            has_token = true;
        }
    }
    if !has_token && cur.is_empty() && tokens.is_empty() {
        return Ok(tokens);
    }
    push(&mut tokens, &mut cur, has_token);
    Ok(tokens)
}

fn valid_tool_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && name.len() <= 64
}

fn valid_param_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Parse the tokens following `tool` (i.e. starting with `add` or `remove`).
/// A leading `tool` token is tolerated and skipped.
pub fn parse(tokens: &[String]) -> Result<ToolCommand, String> {
    let mut it = tokens.iter();
    // Tolerate the full `tool add ...` form.
    if it.as_slice().first().map(String::as_str) == Some("tool") {
        it.next();
    }
    let verb = it
        .next()
        .ok_or("expected `add NAME` or `remove NAME`")?;
    match verb.as_str() {
        "add" => {
            let name = it.next().ok_or("`add` needs a tool name")?;
            let rest: Vec<String> = it.cloned().collect();
            parse_add(name, &rest)
        }
        "remove" | "rm" => {
            let name = it
                .next()
                .ok_or("`remove` needs a tool name")?
                .clone();
            if it.next().is_some() {
                return Err("`remove` takes exactly one argument".into());
            }
            if !valid_tool_name(&name) {
                return Err(format!("invalid tool name '{name}'"));
            }
            Ok(ToolCommand::Remove { name })
        }
        other => Err(format!(
            "unknown verb '{other}'; expected `add` or `remove`"
        )),
    }
}

fn parse_add(name: &str, tokens: &[String]) -> Result<ToolCommand, String> {
    if !valid_tool_name(name) {
        return Err(format!(
            "invalid tool name '{name}': must start with a letter or _, then letters, digits, _ or -, max 64 chars"
        ));
    }

    let mut description: Option<String> = None;
    let mut command: Option<String> = None;
    let mut timeout: Option<u64> = None;
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    let mut params: BTreeMap<String, ParamFull> = BTreeMap::new();
    let mut schema: Option<Value> = None;

    let mut i = 0;
    let next_value = |i: &mut usize, flag: &str| -> Result<String, String> {
        *i += 1;
        tokens
            .get(*i)
            .cloned()
            .ok_or_else(|| format!("flag {flag} needs a value"))
    };

    while i < tokens.len() {
        let flag = tokens[i].as_str();
        match flag {
            "--description" => description = Some(next_value(&mut i, flag)?),
            "--command" => command = Some(next_value(&mut i, flag)?),
            "--timeout" => {
                let v = next_value(&mut i, flag)?;
                timeout = Some(v.parse().map_err(|_| format!("invalid --timeout '{v}'"))?);
            }
            "--env" => {
                let key = next_value(&mut i, flag)?;
                let value = next_value(&mut i, flag)?;
                env.insert(key, value);
            }
            "--param" => {
                let pname = next_value(&mut i, flag)?;
                let pdesc = next_value(&mut i, flag)?;
                if !valid_param_name(&pname) {
                    return Err(format!(
                        "invalid param name '{pname}': must be a lowercase shell variable name"
                    ));
                }
                params.insert(
                    pname,
                    ParamFull {
                        description: pdesc,
                        r#type: "string".into(),
                        required: false,
                    },
                );
            }
            "--required" => {
                let pname = next_value(&mut i, flag)?;
                match params.get_mut(&pname) {
                    Some(p) => p.required = true,
                    None => {
                        return Err(format!(
                            "--required {pname}: param not declared with --param"
                        ))
                    }
                }
            }
            "--schema" => {
                let raw = next_value(&mut i, flag)?;
                let v: Value = serde_json::from_str(&raw)
                    .map_err(|e| format!("--schema is not valid JSON: {e}"))?;
                if !v.is_object() {
                    return Err("--schema must be a JSON object".into());
                }
                schema = Some(v);
            }
            // Accepted for syntax compatibility; an MCP server has no
            // permission prompt, so it has no effect here.
            "--skip-perference" | "--skip-permission" | "--disabled" | "--title"
            | "--summary" => {
                next_value(&mut i, flag)?;
            }
            other => {
                return Err(format!(
                    "unknown flag '{other}'; supported: --description, --param, --required, --command, --timeout, --env, --schema"
                ))
            }
        }
        i += 1;
    }

    let command = command.ok_or("missing --command")?;

    let def = ToolDef {
        description: description
            .unwrap_or_else(|| format!("Custom tool {name}")),
        script: None,
        command: Some(command),
        timeout,
        env,
        params: params.into_iter().map(|(k, v)| (k, ParamDef::Full(v))).collect(),
        schema,
    };

    Ok(ToolCommand::Add {
        name: name.to_string(),
        def,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_quotes() {
        let ts = tokenize(
            r#"add t --description "a \"quoted\" desc" --command 'echo "$x"' --env K v a\ b"#,
        )
        .unwrap();
        assert_eq!(
            ts,
            vec![
                "add", "t", "--description", r#"a "quoted" desc"#, "--command",
                r#"echo "$x""#, "--env", "K", "v", "a b"
            ]
        );
    }

    #[test]
    fn tokenize_empty_and_errors() {
        assert_eq!(tokenize("").unwrap(), Vec::<String>::new());
        assert!(tokenize("'unclosed").is_err());
        assert!(tokenize("\"unclosed").is_err());
        assert_eq!(tokenize("''").unwrap(), vec![""]);
    }

    #[test]
    fn parse_full_add_example() {
        let line = r#"add jira_search \
            --description "Search Jira issues with a JQL query" \
            --param jql "The JQL query" --required jql \
            --command 'jira issue list --jql "$jql"' \
            --timeout 120 --env API_URL https://api.example.com"#;
        let tokens = tokenize(line).unwrap();
        let cmd = parse(&tokens).unwrap();
        match cmd {
            ToolCommand::Add { name, def } => {
                assert_eq!(name, "jira_search");
                assert_eq!(def.description, "Search Jira issues with a JQL query");
                assert_eq!(def.command.as_deref(), Some(r#"jira issue list --jql "$jql""#));
                assert_eq!(def.timeout, Some(120));
                assert_eq!(def.env["API_URL"], "https://api.example.com");
                assert!(def.params["jql"].required());
                assert_eq!(def.params["jql"].description(), "The JQL query");
                assert!(def.schema.is_none());
            }
            other => panic!("expected Add, got {other:?}"),
        }
    }

    #[test]
    fn parse_with_leading_tool_and_multiple_params() {
        let tokens = tokenize(
            r#"tool add deploy --description Deploy --param env "Target env" --param tag "Git tag" --required env --command './deploy.sh "$env" ${tag:+"$tag"}'"#,
        )
        .unwrap();
        match parse(&tokens).unwrap() {
            ToolCommand::Add { name, def } => {
                assert_eq!(name, "deploy");
                assert_eq!(def.params.len(), 2);
                assert!(def.params["env"].required());
                assert!(!def.params["tag"].required());
            }
            other => panic!("expected Add, got {other:?}"),
        }
    }

    #[test]
    fn parse_remove() {
        let tokens = tokenize("remove my_tool").unwrap();
        assert!(matches!(parse(&tokens).unwrap(), ToolCommand::Remove { ref name } if name == "my_tool"));
    }

    #[test]
    fn parse_schema_flag() {
        let tokens = tokenize(
            r#"add s --description d --schema '{"type":"object","properties":{"n":{"type":"number"}},"required":["n"]}' --command 'echo "$n"'"#,
        )
        .unwrap();
        match parse(&tokens).unwrap() {
            ToolCommand::Add { def, .. } => {
                let s = def.schema.expect("schema");
                assert_eq!(s["properties"]["n"]["type"], "number");
                assert_eq!(s["required"][0], "n");
            }
            other => panic!("expected Add, got {other:?}"),
        }
    }

    #[test]
    fn parse_errors() {
        assert!(parse(&tokenize("add").unwrap()).is_err()); // no name
        assert!(parse(&tokenize("add x").unwrap()).is_err()); // no --command
        assert!(parse(&tokenize("add x --command c --bogus v").unwrap()).is_err());
        assert!(parse(&tokenize("add x --command c --required y").unwrap()).is_err());
        assert!(parse(&tokenize("add 9bad --command c").unwrap()).is_err());
        assert!(parse(&tokenize("add x --param UPPER d --command c").unwrap()).is_err());
        // skip-permission accepted for compatibility
        assert!(parse(&tokenize("add x --command c --skip-permission true").unwrap()).is_ok());
    }
}
