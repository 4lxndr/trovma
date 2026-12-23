mod git;
mod library;
mod project;
mod secrets;
mod sync;

use project::Res;
use serde::Serialize;
use serde_json::Value;
use std::io::{IsTerminal, stdin};
use std::path::{Path, PathBuf};
use std::process::{Command, exit};
use std::{env, fs};
use tauri_plugin_dialog::DialogExt;

const HELP: &str = "Trovma: Set up Claude projects

  trovma                                      Open the window
  trovma clone <url> [dest] --key <ssh-key>   Clone and set up
  trovma add [path]                           Add an existing repo
  trovma status [path]                        What is set up, what is missing?
  trovma secret set <NAME>                    Save a credential for this repo
  trovma claude [arguments]                   Start Claude with the credentials";

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        [] => gui(),
        ["clone", ref rest @ ..] => cli_clone(rest),
        ["add"] => cli_add("."),
        ["add", path] => cli_add(path),
        ["status"] => cli_status("."),
        ["status", path] => cli_status(path),
        ["secret", "set", name] => here().and_then(|root| ask_secret(&root, name)),
        ["claude", ref rest @ ..] => cli_claude(rest),
        ["help" | "-h" | "--help"] => {
            println!("{HELP}");
            Ok(())
        }
        _ => Err(HELP.into()),
    };
    if let Err(e) = result {
        eprintln!("{e}");
        exit(1);
    }
}

// ---------- CLI ----------

fn here() -> Res<PathBuf> {
    project::root_of(Path::new("."))
}

fn default_dest(url: &str) -> &str {
    let url = url.trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    url.rsplit(['/', ':']).next().unwrap_or(url)
}

fn cli_clone(args: &[&str]) -> Res<()> {
    let (url, dest, key) = match *args {
        [url, "--key", key] | ["--key", key, url] => (url, default_dest(url), key),
        [url, dest, "--key", key] | ["--key", key, url, dest] => (url, dest, key),
        _ => return Err(format!("{HELP}\n\nKeys found:\n  {}", project::ssh_keys().join("\n  "))),
    };
    let key = Path::new(key).canonicalize().map_err(|e| format!("{key}: {e}"))?;
    let root = project::clone(url, Path::new(dest), &key.display().to_string(), true)?;
    project::register(&root)?;
    if stdin().is_terminal() {
        for c in secrets::list(&root)?.iter().filter(|c| c.required && c.source == "missing") {
            ask_secret(&root, &c.name)?;
        }
    }
    print_status(&root)
}

fn cli_add(path: &str) -> Res<()> {
    let root = project::root_of(Path::new(path))?;
    project::register(&root)?;
    print_status(&root)
}

fn cli_status(path: &str) -> Res<()> {
    print_status(&project::root_of(Path::new(path))?)
}

/// An empty answer on the terminal skips the credential.
fn ask_secret(root: &Path, name: &str) -> Res<()> {
    project::check_var(name)?;
    let value = if stdin().is_terminal() {
        rpassword::prompt_password(format!("{name} (empty = skip): ")).map_err(|e| e.to_string())?
    } else {
        let mut line = String::new();
        stdin().read_line(&mut line).map_err(|e| e.to_string())?;
        line.trim_end_matches(['\r', '\n']).to_string()
    };
    if value.is_empty() && stdin().is_terminal() {
        return Ok(());
    }
    secrets::set(root, name, &value)
}

fn print_status(root: &Path) -> Res<()> {
    println!("{}", root.display());
    println!("  SSH key  {}", project::ssh_key(root).unwrap_or("Git default".into()));
    for s in project::skills(root)? {
        println!("  Skill    {}", s.name);
    }
    for s in project::servers(root)? {
        let program = s.program.unwrap_or_default();
        let note = if s.program_found { String::new() } else { format!("  ✗ {program} not found") };
        println!("  MCP      {}{note}", s.name);
        for key in s.plaintext {
            println!("           ! {key} is in plain text in .mcp.json");
        }
    }
    for c in secrets::list(root)? {
        let state = match (c.source, c.required) {
            ("keychain", _) => "✓ keychain",
            ("env", _) => "✓ environment",
            (_, true) => "✗ missing",
            _ => "- optional",
        };
        println!("  Secret   {}  {state}", c.name);
    }
    Ok(())
}

fn cli_claude(args: &[&str]) -> Res<()> {
    let root = here()?;
    let missing: Vec<_> = secrets::list(&root)?
        .into_iter()
        .filter(|c| c.required && c.source == "missing")
        .map(|c| c.name)
        .collect();
    if !missing.is_empty() {
        eprintln!("Missing: {}  (trovma secret set <NAME>)", missing.join(", "));
    }
    let status = Command::new("claude")
        .args(args)
        .envs(secrets::values(&root)?)
        .status()
        .map_err(|e| format!("claude does not start: {e}"))?;
    exit(status.code().unwrap_or(1))
}

// ---------- GUI ----------

#[derive(Serialize)]
struct Project {
    path: PathBuf,
    ssh_key: Option<String>,
    skills: Res<Vec<project::Skill>>,
    servers: Res<Vec<project::Server>>,
    credentials: Res<Vec<secrets::Credential>>,
}

fn gui() -> Res<()> {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            projects, ssh_keys, pick_folder, clone, add, load, set_ssh_key, save_skill, delete_skill,
            save_server, delete_server, set_secret, delete_secret, start_claude
        ])
        .run(tauri::generate_context!())
        .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn projects() -> Res<Vec<PathBuf>> {
    project::projects()
}

#[tauri::command(async)]
fn ssh_keys() -> Vec<String> {
    project::ssh_keys()
}

#[tauri::command(async)]
fn pick_folder(app: tauri::AppHandle) -> Option<PathBuf> {
    app.dialog().file().blocking_pick_folder()?.into_path().ok()
}

#[tauri::command(async)]
fn clone(url: String, parent: PathBuf, key: String) -> Res<PathBuf> {
    let root = project::clone(&url, &parent.join(default_dest(&url)), &key, false)?;
    project::register(&root)?;
    Ok(root)
}

#[tauri::command(async)]
fn add(path: PathBuf) -> Res<PathBuf> {
    let root = project::root_of(&path)?;
    project::register(&root)?;
    Ok(root)
}

#[tauri::command(async)]
fn load(path: PathBuf) -> Project {
    Project {
        ssh_key: project::ssh_key(&path),
        skills: project::skills(&path),
        servers: project::servers(&path),
        credentials: secrets::list(&path),
        path,
    }
}

#[tauri::command(async)]
fn set_ssh_key(path: PathBuf, key: String) -> Res<()> {
    project::set_ssh_key(&path, &key)
}

#[tauri::command(async)]
fn save_skill(path: PathBuf, name: String, content: String, create: bool) -> Res<()> {
    project::save_skill(&path, &name, &content, create)
}

#[tauri::command(async)]
fn delete_skill(path: PathBuf, name: String) -> Res<()> {
    project::delete_skill(&path, &name)
}

#[tauri::command(async)]
fn save_server(path: PathBuf, name: String, config: Value, create: bool) -> Res<()> {
    project::save_server(&path, &name, config, create)
}

#[tauri::command(async)]
fn delete_server(path: PathBuf, name: String) -> Res<()> {
    project::delete_server(&path, &name)
}

#[tauri::command(async)]
fn set_secret(path: PathBuf, name: String, value: String) -> Res<()> {
    secrets::set(&path, &name, &value)
}

#[tauri::command(async)]
fn delete_secret(path: PathBuf, name: String) -> Res<()> {
    secrets::delete(&path, &name)
}

/// Terminal runs `trovma claude`, so the script holds no secret.
// shortcut: macOS only, add the terminal launch for Linux and Windows with their ports
#[tauri::command(async)]
fn start_claude(path: PathBuf) -> Res<()> {
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let script = env::temp_dir().join(format!("trovma-{}.command", uuid::Uuid::new_v4()));
    let quote = |p: &Path| project::sh_quote(&p.display().to_string());
    let text = format!("#!/bin/sh\nrm -- \"$0\"\ncd {} && exec {} claude\n", quote(&path), quote(&exe));
    fs::write(&script, text).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    let status = Command::new("open").args(["-a", "Terminal"]).arg(&script).status();
    if status.map_err(|e| e.to_string())?.success() { Ok(()) } else { Err("Terminal does not start".into()) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_dest_handles_ssh_and_https_urls() {
        for url in ["git@host:site.git", "git@host:team/site.git", "https://host/team/site/"] {
            assert_eq!(super::default_dest(url), "site");
        }
    }
}
