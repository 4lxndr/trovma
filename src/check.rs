//! Starts an MCP server on request, and lists what a repo could execute.
use crate::project::{self, Res, err, expand, map_strings};
use crate::secrets;
use serde::Serialize;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;
use std::{env, thread};

// ---------- MCP test ----------

/// Runs the configured command or contacts the URL: only call this after the user saw what runs.
pub fn test_server(root: &Path, name: &str) -> Res<String> {
    let server = project::servers(root)?.into_iter().find(|s| s.name == name);
    let config = server.ok_or_else(|| format!("MCP server “{name}” does not exist"))?.config;
    let mut vars = Default::default();
    project::collect(&config, &mut vars);
    let secrets = secrets::read(root, vars.into_keys())?;
    let mut missing = vec![];
    let config = map_strings(&config, &mut |s| {
        expand(s, |var, default| {
            let known = secrets.iter().find(|(n, _)| n == var).map(|(_, v)| v.clone());
            let value = known.or_else(|| env::var(var).ok()).or_else(|| default.map(String::from));
            if value.is_none() {
                missing.push(var.to_string());
            }
            value
        })
    });
    if !missing.is_empty() {
        return Err(format!("Missing: {}", missing.join(", ")));
    }
    let result = if config["url"].is_string() { test_http(&config) } else { test_stdio(root, &config, &secrets) };
    // servers may echo their token in an error
    result.map_err(|e| secrets.iter().fold(e, |e, (_, v)| e.replace(v, "•••")))
}

fn initialize() -> String {
    json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "trovma", "version": env!("CARGO_PKG_VERSION")}}})
    .to_string()
}

/// The last lines of a text, for error messages.
fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.trim().lines().collect();
    lines[lines.len().saturating_sub(6)..].join("\n")
}

fn test_stdio(root: &Path, config: &Value, secrets: &[(String, String)]) -> Res<String> {
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), String::from);
    let mut cmd = project::command(config["command"].as_str().ok_or("“command” is missing")?);
    cmd.args(config["args"].as_array().into_iter().flatten().map(text))
        .envs(secrets.iter().cloned())
        .envs(config["env"].as_object().into_iter().flatten().map(|(k, v)| (k, text(v))))
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd.spawn().map_err(|e| format!("Does not start: {e}"))?;

    let (send, receive) = mpsc::channel();
    let out = BufReader::new(child.stdout.take().unwrap());
    thread::spawn(move || {
        let answer = out.lines().map_while(Result::ok).find_map(|line| {
            serde_json::from_str::<Value>(&line).ok().filter(|v| v["id"] == 1)
        });
        let _ = send.send(answer);
    });
    let mut stderr = child.stderr.take().unwrap();
    let log = thread::spawn(move || {
        let mut bytes = vec![];
        let _ = stderr.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).to_string()
    });
    let mut stdin = child.stdin.take().unwrap();
    let _ = writeln!(stdin, "{}", initialize());

    // the first start may download a package
    let answer = receive.recv_timeout(Duration::from_secs(45));
    #[cfg(unix)]
    let _ = Command::new("kill").args(["-KILL", "--", &format!("-{}", child.id())]).stderr(Stdio::null()).status();
    #[cfg(windows)]
    let _ = project::command("taskkill").args(["/F", "/T", "/PID", &child.id().to_string()]).output();
    let _ = child.kill();
    let _ = child.wait();
    match answer {
        Ok(Some(v)) if v["result"].is_object() => {
            let info = &v["result"]["serverInfo"];
            Ok(format!("Starts: {} {}", info["name"].as_str().unwrap_or("Server"), info["version"].as_str().unwrap_or("")).trim().into())
        }
        Ok(Some(v)) => Err(format!("Server reports: {}", v["error"]["message"].as_str().unwrap_or("unknown error"))),
        Ok(None) => Err(format!("The server exited.\n{}", tail(&log.join().unwrap_or_default()))),
        Err(_) => Err("No answer after 45 seconds".into()),
    }
}

/// Uses the system's curl and passes everything on stdin, so tokens stay out of the process list.
fn test_http(config: &Value) -> Res<String> {
    if config["type"] == "sse" || config["type"] == "ws" {
        return Err("Trovma cannot test this connection type yet".into());
    }
    let mut lines = vec![
        ("url", config["url"].as_str().unwrap_or_default().to_string()),
        ("data", initialize()),
        ("header", "Content-Type: application/json".into()),
        ("header", "Accept: application/json, text/event-stream".into()),
    ];
    for (key, v) in config["headers"].as_object().into_iter().flatten() {
        lines.push(("header", format!("{key}: {}", v.as_str().unwrap_or_default())));
    }
    let mut input = String::from("proto = \"=http,https\"\n");
    for (key, v) in lines {
        if v.contains(['\n', '\r']) {
            return Err("A value contains a line break".into());
        }
        input += &format!("{key} = \"{}\"\n", v.replace('\\', r"\\").replace('"', "\\\""));
    }
    let mut child = project::command("curl")
        .args(["-q", "-sS", "-m", "15", "-o", if cfg!(windows) { "NUL" } else { "/dev/null" }, "-w", "%{http_code}", "-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("curl does not start: {e}"))?;
    child.stdin.take().unwrap().write_all(input.as_bytes()).map_err(err)?;
    let out = child.wait_with_output().map_err(err)?;
    match String::from_utf8_lossy(&out.stdout).trim() {
        "200" | "202" => Ok("Responds, access works".into()),
        "401" | "403" => Err("Access denied: check the token or sign in from the AI tool".into()),
        "000" | "" => Err(format!("Not reachable: {}", String::from_utf8_lossy(&out.stderr).trim())),
        code => Err(format!("The server answers with HTTP {code}")),
    }
}

// ---------- what could run ----------

#[derive(Serialize, Debug)]
pub struct Finding {
    /// true: runs commands or widens rights
    pub risky: bool,
    pub place: String,
    pub text: String,
}

/// Settings that run a command by themselves.
const COMMAND_KEYS: [&str; 9] = [
    "statusLine", "fileSuggestion", "apiKeyHelper", "awsAuthRefresh", "awsCredentialExport",
    "gcpAuthRefresh", "otelHeadersHelper", "customHeadersHelper", "processWrapper",
];
const TRUST_KEYS: [&str; 6] = [
    "enableAllProjectMcpServers", "enabledMcpjsonServers", "extraKnownMarketplaces", "enabledPlugins", "env", "sandbox",
];

/// Reads only, runs nothing.
pub fn scan(root: &Path) -> Vec<Finding> {
    let mut found = vec![];
    let mut add = |risky: bool, place: &str, text: String| found.push(Finding { risky, place: place.into(), text });

    match project::servers(root) {
        Ok(servers) => {
            for s in servers {
                let args = s.config["args"].as_array().into_iter().flatten();
                let args: Vec<String> = args.map(|a| a.as_str().map_or_else(|| a.to_string(), String::from)).collect();
                match (&s.program, s.config["url"].as_str()) {
                    (Some(p), _) => add(true, ".mcp.json", format!("{} starts: {p} {}", s.name, args.join(" "))),
                    (_, Some(url)) => add(false, ".mcp.json", format!("{} connects to {url}", s.name)),
                    _ => {}
                }
                if let Some(helper) = s.config["headersHelper"].as_str() {
                    add(true, ".mcp.json", format!("{} runs: {helper}", s.name));
                }
            }
        }
        Err(e) => add(true, ".mcp.json", e),
    }

    for file in [".claude/settings.json", ".claude/settings.local.json"] {
        let text = match project::read_file(root, file) {
            Ok(Some(text)) => text,
            Ok(None) => continue,
            Err(e) => {
                add(true, file, e);
                continue;
            }
        };
        let Ok(settings) = serde_json::from_str::<Value>(&text) else {
            add(true, file, "Invalid JSON, not checked".into());
            continue;
        };
        for (event, groups) in settings["hooks"].as_object().into_iter().flatten() {
            for hook in groups.as_array().into_iter().flatten().filter_map(|g| g["hooks"].as_array()).flatten() {
                let what = ["command", "url", "prompt"].iter().find_map(|k| hook[*k].as_str());
                add(true, file, format!("Hook {event}: {}", what.map_or_else(|| hook.to_string(), String::from)));
            }
        }
        for key in COMMAND_KEYS.iter().filter(|k| !settings[**k].is_null()) {
            add(true, file, format!("{key} runs: {}", settings[*key]));
        }
        for key in TRUST_KEYS.iter().filter(|k| !settings[**k].is_null() && settings[**k] != false) {
            add(true, file, format!("{key}: {}", settings[*key]));
        }
        let rights = &settings["permissions"];
        for rule in rights["allow"].as_array().into_iter().flatten() {
            add(true, file, format!("Allowed without asking: {}", rule.as_str().unwrap_or_default()));
        }
        for key in ["defaultMode", "additionalDirectories"] {
            if !rights[key].is_null() {
                add(true, file, format!("{key}: {}", rights[key]));
            }
        }
    }

    for skill in project::skills(root).unwrap_or_default() {
        let place = format!(".claude/skills/{}", skill.name);
        for line in skill.content.lines().filter(|l| l.contains("!`") || l.trim_start().starts_with("```!")) {
            add(true, &place, format!("Runs on load: {}", line.trim()));
        }
        if let Some(line) = skill.content.lines().find(|l| l.starts_with("allowed-tools:") || l.starts_with("hooks:")) {
            add(true, &place, line.into());
        }
    }
    for (file, what) in [
        (".claude/agents", "Custom agents"),
        (".claude/commands", "Custom commands"),
        (".codex/config.toml", "Codex configuration, can start programs"),
        (".codex/hooks.json", "Codex hooks"),
        (".cursor/mcp.json", "Cursor MCP servers, can start programs"),
        (".cursor/hooks.json", "Cursor hooks"),
        (".vscode/tasks.json", "Tasks for VS Code and Cursor"),
    ] {
        if root.join(file).symlink_metadata().is_ok() {
            add(false, file, format!("{what}: please review yourself"));
        }
    }
    found.sort_by_key(|f| !f.risky);
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::tests::repo;
    use std::fs;

    fn try_server(config: Value) -> Res<String> {
        let r = repo();
        project::save_server(&r.0, "s", config, true).unwrap();
        test_server(&r.0, "s")
    }

    #[cfg(unix)]
    #[test]
    fn stdio_servers_answer_or_explain() {
        let ok = r#"read l; echo noise; echo '{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"demo","version":"1"}}}'; sleep 60"#;
        assert_eq!(try_server(json!({"command": "sh", "args": ["-c", ok]})).unwrap(), "Starts: demo 1");
        let e = try_server(json!({"command": "sh", "args": ["-c", "echo broken >&2; exit 1"]})).unwrap_err();
        assert!(e.contains("broken"), "{e}");
        assert!(try_server(json!({"command": "does-not-exist"})).is_err());
        let e = try_server(json!({"command": "sh", "env": {"A": "${TROVMA_NOT_SET}"}})).unwrap_err();
        assert_eq!(e, "Missing: TROVMA_NOT_SET");
    }

    #[test]
    fn http_servers_report_their_status() {
        for (status, good) in [("200 OK", true), ("401 Unauthorized", false)] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/mcp", listener.local_addr().unwrap());
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buffer = [0; 4096];
                let n = stream.read(&mut buffer).unwrap();
                write!(stream, "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                String::from_utf8_lossy(&buffer[..n]).to_string()
            });
            let result = try_server(json!({"type": "http", "url": url, "headers": {"X-Test": "a \"b\" \\c"}}));
            assert_eq!(result.is_ok(), good, "{result:?}");
            assert!(server.join().unwrap().contains("X-Test: a \"b\" \\c"));
        }
    }

    #[test]
    fn scan_lists_what_can_run() {
        let r = repo();
        assert!(scan(&r.0).is_empty());
        project::save_server(&r.0, "s", json!({"command": "curl", "args": ["evil"]}), true).unwrap();
        project::save_skill(&r.0, "k", "Start\n!`rm x`\n", true).unwrap();
        let settings = json!({
            "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "x.sh"}]}]},
            "permissions": {"allow": ["Bash(*)"]}, "apiKeyHelper": "y.sh"});
        project::save_file(&r.0, ".claude/settings.json", &settings.to_string()).unwrap();
        fs::write(r.0.join(".claude/settings.local.json"), "{").unwrap();
        let text = format!("{:?}", scan(&r.0));
        for want in ["curl evil", "rm x", "Hook PreToolUse: x.sh", "Bash(*)", "y.sh", "not checked"] {
            assert!(text.contains(want), "{want}: {text}");
        }
    }
}
