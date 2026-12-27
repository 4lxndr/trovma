mod account;
mod check;
mod connections;
mod git;
mod groups;
mod gui;
mod library;
mod project;
mod secrets;
mod sync;

use project::Res;
use std::io::{IsTerminal, Write, stdin};
use std::path::{Path, PathBuf};
use std::process::exit;
use std::env;

const HELP: &str = "Trovma: set up Git, AI tools and credentials per project

  trovma                                        Open the window
  trovma clone <url> [dest] --key <ssh-key>     Clone and set up
  trovma clone <url> [dest] --profile <name>    Clone with a Git profile
  trovma add [path]                             Add a repo, or every repo below a folder
  trovma list                                   Git state of all projects
  trovma status [path]                          What is set up, what is missing?
  trovma scan [path]                            What could this repo run?
  trovma secret set <NAME>                      Save a credential for this repo
  trovma mcp                                    Show MCP profiles and connections
  trovma mcp use <profile>                       Choose the MCP profile for this repo, - for none
  trovma mcp login <connection>                 Sign in to a connection
  trovma env                                    Fill .env from the keychain
  trovma sync <codex|cursor>                    Write the setup for another AI tool
  trovma account [connect|sync]                 Share profiles and assignments between your computers
  trovma commit [message]                        Commit only the AI setup
  trovma <claude|codex|cursor> [arguments]      Start the AI tool with the credentials";

/// Command line name of each tool.
const TOOLS: [(&str, &str); 3] = [("claude", "claude"), ("codex", "codex"), ("cursor", "cursor-agent")];

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        [] => gui::run(),
        ["clone", ref rest @ ..] => cli_clone(rest),
        ["add"] => cli_add("."),
        ["add", path] => cli_add(path),
        ["status"] => cli_status("."),
        ["status", path] => cli_status(path),
        ["secret", "set", name] => here().and_then(|root| ask_secret(&root, name)),
        ["list"] => cli_list(),
        ["scan"] => cli_scan("."),
        ["scan", path] => cli_scan(path),
        ["mcp"] => cli_mcp(),
        ["mcp", "use", profile] => here().and_then(|r| connections::set_profile(&r, if profile == "-" { "" } else { profile })),
        ["mcp", "login", name] => connections::login(name),
        ["env"] => here().and_then(|r| secrets::write_env(&r)).map(|n| println!("{n} values written to .env")),
        ["sync", tool] => here().and_then(|r| sync::apply(&r, tool)).map(|notes| notes.iter().for_each(|n| println!("! {n}"))),
        ["account"] => cli_account().map(drop),
        ["account", "connect"] => cli_connect(),
        ["account", "sync"] => cli_account_sync(),
        ["commit"] => here().and_then(|r| git::commit_ai(&r, "Update AI setup")),
        ["commit", message] => here().and_then(|r| git::commit_ai(&r, message)),
        [tool, ref rest @ ..] if TOOLS.iter().any(|t| t.0 == tool) => cli_tool(tool, rest),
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

pub fn default_dest(url: &str) -> &str {
    let url = url.trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    url.rsplit(['/', ':']).next().unwrap_or(url)
}

fn cli_clone(args: &[&str]) -> Res<()> {
    let (args, option, choice) = match *args {
        [ref rest @ .., option, choice] if option.starts_with("--") => (rest, option, choice),
        [option, choice, ref rest @ ..] if option.starts_with("--") => (rest, option, choice),
        _ => (args, "", ""),
    };
    let (url, dest) = match *args {
        [url] => (url, default_dest(url)),
        [url, dest] => (url, dest),
        _ => return Err(HELP.into()),
    };
    let (key, profile) = match option {
        "--key" => (Path::new(choice).canonicalize().map_err(|e| format!("{choice}: {e}"))?.display().to_string(), None),
        "--profile" => git::profile(choice).map(|p| (p.ssh_key.clone(), Some(p)))?,
        _ => return Err(format!("{HELP}\n\nKeys found:\n  {}", project::ssh_keys().join("\n  "))),
    };
    let root = project::clone(url, Path::new(dest), &key, true)?;
    if let Some(p) = profile {
        git::apply(&root, &p)?;
    }
    project::register(&root)?;
    let findings = check::scan(&root).into_iter().filter(|f| f.risky).count();
    if findings > 0 {
        println!("Warning: {findings} places can run something or extend permissions. Review: trovma scan {dest}");
    }
    if stdin().is_terminal() {
        for c in secrets::list(&root)?.iter().filter(|c| c.required && c.source == "missing") {
            ask_secret(&root, &c.name)?;
        }
    }
    print_status(&root)
}

fn cli_list() -> Res<()> {
    for (root, state) in git::states(project::projects()?) {
        match state {
            Ok(s) => println!("{}\n  {}  changed {}   ↑{} ↓{}  {}", root.display(), s.branch, s.changed, s.ahead, s.behind, s.email),
            Err(e) => println!("{}\n  {e}", root.display()),
        }
    }
    Ok(())
}

fn cli_mcp() -> Res<()> {
    for p in connections::profiles()? {
        println!("Profile     {}: {}{}", p.name, p.connections.join(", "), if p.only { "  (only these)" } else { "" });
    }
    for s in project::servers(&connections::root()?)? {
        println!("Connection  {}", s.name);
    }
    if let Ok(root) = here() {
        let choice = connections::choice(&root)?;
        println!("Active here {}", if choice.active.is_empty() { "none".into() } else { choice.active.join(", ") });
    }
    Ok(())
}

fn cli_connect() -> Res<()> {
    let (code, url) = account::connect()?;
    println!("Confirm this code in your browser: {code}\nIf it does not open: {url}");
    while !account::poll()? {
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    println!("Connected");
    Ok(())
}

/// Shows what differs between this computer and the account.
fn cli_account() -> Res<Vec<account::Change>> {
    let status = account::status()?;
    println!("{} as {}", status.server, status.login.ok_or("Not connected yet: trovma account connect")?);
    let changes = account::changes()?;
    let show = |v: &serde_json::Value| if v.is_null() { "deleted".into() } else { v.to_string() };
    for c in &changes.list {
        let what = match c.way {
            "push" => format!("→ account  {}", show(&c.mine)),
            "pull" => format!("← account  {}", show(&c.theirs)),
            _ => format!("! both changed, decide in the window\n    here     {}\n    account  {}", show(&c.mine), show(&c.theirs)),
        };
        println!("  {} {}\n    {}", c.kind, c.key, what);
    }
    changes.skipped.iter().for_each(|(key, why)| println!("  not synced: {key}, {why}"));
    if changes.list.is_empty() {
        println!("  ✓ the same on both sides");
    }
    Ok(changes.list)
}

fn ask(question: &str) -> Res<String> {
    print!("{question}");
    std::io::stdout().flush().map_err(project::err)?;
    let mut answer = String::new();
    stdin().read_line(&mut answer).map_err(project::err)?;
    Ok(answer.trim().into())
}

/// Key of this computer for a profile from the account. An empty answer takes the key with the suggested name.
fn ask_key(profile: &str, suggested: &str) -> Res<Option<String>> {
    let keys = [vec![String::new()], project::ssh_keys()].concat();
    let file = |key: &str| Path::new(key).file_name().map(|f| f.to_owned());
    let same = keys.iter().position(|k| file(k) == file(suggested));
    println!("SSH key on this computer for {profile}:");
    keys.iter().enumerate().for_each(|(n, k)| println!("  {n}  {}", if k.is_empty() { "Git default" } else { k }));
    let answer = ask(&same.map_or("Number: ".into(), |n| format!("Number [{n}]: ")))?;
    let choice = if answer.is_empty() { same } else { answer.parse().ok() };
    Ok(choice.and_then(|n: usize| keys.get(n).cloned()))
}

fn cli_account_sync() -> Res<()> {
    let list: Vec<_> = cli_account()?.into_iter().filter(|c| c.way != "conflict").collect();
    if list.is_empty() {
        return Ok(());
    }
    if ask(&format!("MCP connections can start programs and receive your tokens. Sync all {}? [y/N] ", list.len()))? != "y" {
        return Ok(());
    }
    let mut picks = vec![];
    for c in list {
        let new = c.kind == "git_profile" && c.way == "pull" && c.mine.is_null();
        let ssh_key = if new { ask_key(&c.key, c.theirs["ssh_key"].as_str().unwrap_or_default())? } else { None };
        picks.push(account::Pick { theirs: c.way == "pull", kind: c.kind, key: c.key, version: c.version, ssh_key });
    }
    let problems = account::sync(picks)?;
    if problems.is_empty() { Ok(()) } else { Err(format!("Not synced:\n{}", problems.join("\n"))) }
}

fn cli_scan(path: &str) -> Res<()> {
    let findings = check::scan(&project::root_of(Path::new(path))?);
    for f in &findings {
        println!("{} {}  {}", if f.risky { "!" } else { "-" }, f.place, f.text);
    }
    if findings.is_empty() {
        println!("Nothing found. Only the known files of the AI tools are checked.");
    }
    Ok(())
}

fn cli_add(path: &str) -> Res<()> {
    let Ok(root) = project::root_of(Path::new(path)) else { return cli_add_all(path) };
    project::register(&root)?;
    print_status(&root)
}

fn cli_add_all(path: &str) -> Res<()> {
    let found = project::find(Path::new(path))?;
    if found.is_empty() {
        return Err(format!("No Git repositories below {path}"));
    }
    for f in found.iter().filter(|f| !f.known) {
        if f.nested {
            println!("- {}  is inside another repo, add it on its own with: trovma add <path>", f.path.display());
        } else {
            project::register(&f.path)?;
            println!("+ {}", f.path.display());
        }
    }
    println!("{} repos found, {} already added", found.len(), found.iter().filter(|f| f.known).count());
    Ok(())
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
    println!("  Email    {}", git::state(root)?.email);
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
    for t in sync::status(root).into_iter().filter(|t| t.state != "off") {
        let state = match t.state { "ok" => "✓ up to date", "stale" => "✗ outdated", _ => "✗ error" };
        println!("  Tool     {}  {state}", t.label);
    }
    for name in connections::choice(root)?.active {
        println!("  Conn.    {name}");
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

fn cli_tool(tool: &str, args: &[&str]) -> Res<()> {
    let root = here()?;
    // shortcut: only Claude Code takes connections at launch, Codex would need them as `-c` options
    let launch = if tool == "claude" { connections::launch(&root)? } else { Default::default() };
    let missing: Vec<_> = secrets::list(&root)?
        .into_iter()
        .filter(|c| c.required && !c.dotenv && c.source == "missing")
        .map(|c| c.name)
        .collect();
    if !missing.is_empty() {
        eprintln!("Missing: {}  (trovma secret set <NAME>)", missing.join(", "));
    }
    if !launch.missing.is_empty() {
        eprintln!("Your connections need: {}  (add it in the window under “MCP profiles”)", launch.missing.join(", "));
    }
    let program = TOOLS.iter().find(|t| t.0 == tool).unwrap().1;
    let status = project::command(program)
        .args(launch.args)
        .args(args)
        .envs(secrets::values(&root)?)
        .envs(launch.env)
        .status()
        .map_err(|e| format!("{program} does not start: {e}"))?;
    exit(status.code().unwrap_or(1))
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
