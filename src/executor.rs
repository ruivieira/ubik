//! Executes a tool: dispatches by script extension or runs an inline shell
//! command.
//!
//! Contract:
//! - each input parameter becomes an environment variable with the same name
//!   (non-string values arrive as JSON text)
//! - the full JSON input is also available on stdin
//! - stdout is the result; a non-zero exit is an error carrying the exit
//!   code, stderr and stdout
//! - `UBIK_TOOL_NAME` and `UBIK_TOOL_INPUT` are set for longer scripts
//! - calls time out (default 60s) and the whole process group is killed

use crate::config::{Config, ToolDef, DEFAULT_TIMEOUT_SECS};
use serde_json::{Map, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub struct RunOutcome {
    pub text: String,
    pub is_error: bool,
}

impl RunOutcome {
    fn ok(text: String) -> Self {
        Self { text, is_error: false }
    }
    fn err(text: String) -> Self {
        Self { text, is_error: true }
    }
}

/// Pick a shell for inline commands: bash when available, sh otherwise.
fn shell() -> &'static str {
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        if dir.join("bash").is_file() {
            return "bash";
        }
    }
    "sh"
}

fn interpreter_for(path: &Path) -> Option<Vec<String>> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let prog = match ext.as_str() {
        "sh" | "bash" => "bash",
        "py" => "python3",
        "raku" | "p6" | "rakumod" | "pod6" => "raku",
        "pl" => "perl",
        "rb" => "ruby",
        "js" | "mjs" => "node",
        "lua" => "lua",
        _ => return None,
    };
    Some(vec![prog.to_string(), path.to_string_lossy().into_owned()])
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn build_argv(
    def: &ToolDef,
    name: &str,
    config: &Config,
    cfg_dir: &Path,
) -> Result<(Vec<String>, PathBuf), String> {
    let cwd = config.workdir(cfg_dir);
    if let Some(script) = &def.script {
        let path = config.resolve_script(script, cfg_dir);
        if !path.is_file() {
            return Err(format!(
                "tool '{name}': script not found: {}",
                path.display()
            ));
        }
        if let Some(argv) = interpreter_for(&path) {
            return Ok((argv, cwd));
        }
        if is_executable(&path) {
            return Ok((vec![path.to_string_lossy().into_owned()], cwd));
        }
        return Err(format!(
            "tool '{name}': {} has no known extension (.sh .py .raku .pl .rb .js .lua) \
             and is not executable",
            path.display()
        ));
    }
    if let Some(command) = &def.command {
        return Ok((
            vec![shell().to_string(), "-c".to_string(), command.clone()],
            cwd,
        ));
    }
    Err(format!("tool '{name}': neither `script` nor `command` is set"))
}

/// Serialize an argument value for the environment: strings pass through
/// unchanged, everything else arrives as JSON (ready for jq).
fn env_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub fn run(
    def: &ToolDef,
    name: &str,
    args: &Map<String, Value>,
    config: &Config,
    cfg_dir: &Path,
) -> RunOutcome {
    let (argv, cwd) = match build_argv(def, name, config, cfg_dir) {
        Ok(x) => x,
        Err(e) => return RunOutcome::err(e),
    };
    let timeout = Duration::from_secs(def.timeout.unwrap_or(DEFAULT_TIMEOUT_SECS));

    let input_json = Value::Object(args.clone()).to_string();

    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(&cwd)
        .envs(std::env::vars())
        .env("UBIK_TOOL_NAME", name)
        .env("UBIK_TOOL_INPUT", &input_json)
        .envs(&def.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in args {
        cmd.env(k, env_value(v));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Own process group so a timeout can kill the whole tree.
        cmd.process_group(0);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return RunOutcome::err(format!(
                "tool '{name}': failed to start {}: {e}",
                argv[0]
            ))
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input_json.as_bytes());
        let _ = stdin.flush();
        // Drop stdin so scripts that read it to EOF terminate.
    }

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_process_group(&mut child);
                    let _ = child.wait();
                    return RunOutcome::err(format!(
                        "tool '{name}' timed out after {}s and was killed",
                        timeout.as_secs()
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return RunOutcome::err(format!("tool '{name}': wait failed: {e}")),
        }
    };

    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut io) = child.stdout.take() {
        let _ = std::io::Read::read_to_string(&mut io, &mut stdout);
    }
    if let Some(mut io) = child.stderr.take() {
        let _ = std::io::Read::read_to_string(&mut io, &mut stderr);
    }

    match status.code() {
        Some(0) => {
            if stdout.is_empty() && !stderr.is_empty() {
                // Nothing on stdout but the script said something on stderr;
                // surface it rather than returning nothing.
                RunOutcome::ok(stderr)
            } else if stdout.is_empty() {
                RunOutcome::ok("(no output)".to_string())
            } else {
                RunOutcome::ok(stdout)
            }
        }
        code => RunOutcome::err(format!(
            "tool '{name}' exited with code {}.\nstdout:\n{}\nstderr:\n{}",
            code.map(|c| c.to_string()).unwrap_or_else(|| "signal".into()),
            stdout,
            stderr,
        )),
    }
}

#[cfg(unix)]
fn kill_process_group(child: &mut std::process::Child) {
    // Negative pid kills the process group created with `process_group(0)`.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
}

#[cfg(not(unix))]
fn kill_process_group(child: &mut std::process::Child) {
    let _ = child.kill();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "ubik-test-{}-{}",
            tag,
            std::process::id()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn runs_command_with_env_var_and_stdin() {
        let dir = tmp_dir("cmd");
        let def = ToolDef {
            description: "d".into(),
            script: None,
            command: Some("echo \"hello $name\"; cat".into()),
            timeout: Some(10),
            env: BTreeMap::new(),
            params: [("name".to_string(), "Who".into())].into_iter().collect(),
            required: Vec::new(),
            schema: None,
            ..ToolDef::default()
        };
        let config = Config::default();
        let mut args = Map::new();
        args.insert("name".into(), Value::String("world".into()));
        let out = run(&def, "t", &args, &config, &dir);
        assert!(!out.is_error, "unexpected error: {}", out.text);
        assert!(out.text.contains("hello world"), "got: {}", out.text);
        assert!(out.text.contains("\"name\""), "stdin JSON missing: {}", out.text);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn non_string_args_arrive_as_json() {
        let dir = tmp_dir("json");
        let def = ToolDef {
            description: "d".into(),
            script: None,
            command: Some("printf '%s' \"$items\"".into()),
            timeout: Some(10),
            env: BTreeMap::new(),
            params: BTreeMap::new(),
            required: Vec::new(),
            schema: None,
            ..ToolDef::default()
        };
        let config = Config::default();
        let mut args = Map::new();
        args.insert(
            "items".into(),
            serde_json::json!({"a": 1, "b": [2, 3]}),
        );
        let out = run(&def, "t", &args, &config, &dir);
        assert!(!out.is_error, "{}", out.text);
        assert_eq!(out.text.trim(), r#"{"a":1,"b":[2,3]}"#);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn runs_script_by_extension() {
        let dir = tmp_dir("script");
        let script = dir.join("hello.sh");
        std::fs::write(&script, "#!/bin/bash\necho \"hi $UBIK_TOOL_NAME from $greet\"\n").unwrap();
        let def = ToolDef {
            description: "d".into(),
            script: Some("hello.sh".into()),
            command: None,
            timeout: Some(10),
            env: BTreeMap::new(),
            params: [("greet".to_string(), "g".into())].into_iter().collect(),
            required: Vec::new(),
            schema: None,
            ..ToolDef::default()
        };
        let config = Config {
            location: Some(dir.to_string_lossy().into()),
            ..Config::default()
        };
        let mut args = Map::new();
        args.insert("greet".into(), Value::String("world".into()));
        let out = run(&def, "my_tool", &args, &config, &dir);
        assert!(!out.is_error, "{}", out.text);
        assert_eq!(out.text.trim(), "hi my_tool from world");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_script_is_error() {
        let dir = tmp_dir("missing");
        let def = ToolDef {
            description: "d".into(),
            script: Some("nope.sh".into()),
            command: None,
            timeout: None,
            env: BTreeMap::new(),
            params: BTreeMap::new(),
            required: Vec::new(),
            schema: None,
            ..ToolDef::default()
        };
        let config = Config::default();
        let out = run(&def, "t", &Map::new(), &config, &dir);
        assert!(out.is_error);
        assert!(out.text.contains("not found"), "{}", out.text);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn non_zero_exit_reports_code_and_stderr() {
        let dir = tmp_dir("exit");
        let def = ToolDef {
            description: "d".into(),
            script: None,
            command: Some("echo out; echo err >&2; exit 3".into()),
            timeout: Some(10),
            env: BTreeMap::new(),
            params: BTreeMap::new(),
            required: Vec::new(),
            schema: None,
            ..ToolDef::default()
        };
        let config = Config::default();
        let out = run(&def, "t", &Map::new(), &config, &dir);
        assert!(out.is_error);
        assert!(out.text.contains("exited with code 3"), "{}", out.text);
        assert!(out.text.contains("err"), "{}", out.text);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn timeout_kills_runaway_command() {
        let dir = tmp_dir("timeout");
        let def = ToolDef {
            description: "d".into(),
            script: None,
            command: Some("sleep 60".into()),
            timeout: Some(1),
            env: BTreeMap::new(),
            params: BTreeMap::new(),
            required: Vec::new(),
            schema: None,
            ..ToolDef::default()
        };
        let config = Config::default();
        let started = Instant::now();
        let out = run(&def, "t", &Map::new(), &config, &dir);
        assert!(out.is_error);
        assert!(out.text.contains("timed out after 1s"), "{}", out.text);
        assert!(started.elapsed() < Duration::from_secs(10));
        std::fs::remove_dir_all(&dir).ok();
    }
}
