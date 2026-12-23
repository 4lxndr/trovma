//! Personal MCP connections, bundled into profiles and chosen per project.
//! The folder looks like a repo, so `project` and `secrets` work on it. Nothing here is written to a project's files.
use crate::project::{self, Res, err, git};
use crate::{library, secrets};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

pub const PROFILE: &str = "trovma.mcp";
const EXTRA: &str = "trovma.connections";

#[derive(Serialize, Deserialize, Clone)]
pub struct Profile {
    pub name: String,
    pub connections: Vec<String>,
    /// Claude loads no other MCP servers.
    pub only: bool,
}

/// What a project uses.
#[derive(Serialize, Debug, PartialEq)]
pub struct Choice {
    pub profile: Option<String>,
    pub extra: Vec<String>,
    /// Connections of the profile and the extra ones.
    pub active: Vec<String>,
    pub only: bool,
}

pub fn root() -> Res<PathBuf> {
    let dir = library::folder("connections")?;
    if !dir.join(".git").exists() {
        git(&dir, &["init", "-q"])?; // holds the id for the keychain
    }
    Ok(dir)
}

// ---------- connections ----------

fn variables(config: &Value) -> BTreeMap<String, bool> {
    let mut vars = BTreeMap::new();
    project::collect(config, &mut vars);
    vars
}

pub fn save(root: &Path, name: &str, config: Value, create: bool) -> Res<()> {
    let plain = project::plaintext(&config);
    if !plain.is_empty() {
        return Err(format!(
            "{} is in plain text. Use a placeholder such as ${{STRIPE_CLIENTS_KEY}}, you add the value afterwards.",
            plain.join(", ")
        ));
    }
    // a shared variable would silently send one account's key to another
    let mine = variables(&config);
    for other in project::servers(root)?.iter().filter(|s| s.name != name) {
        if let Some(var) = variables(&other.config).keys().find(|v| mine.contains_key(*v)) {
            return Err(format!("{var} already belongs to “{}”. Use a separate name for this connection.", other.name));
        }
    }
    project::save_server(root, name, config, create)
}

pub fn delete(root: &Path, name: &str) -> Res<()> {
    let mut users: Vec<String> = profiles()?
        .into_iter()
        .filter(|p| p.connections.iter().any(|c| c == name))
        .map(|p| format!("Profile {}", p.name))
        .collect();
    users.extend(projects_with(EXTRA, |v| v.split(' ').any(|c| c == name))?);
    in_use(&users)?;
    if let Some(server) = project::servers(root)?.into_iter().find(|s| s.name == name) {
        for var in variables(&server.config).keys() {
            secrets::delete(root, var)?;
        }
    }
    project::delete_server(root, name)
}

fn in_use(users: &[String]) -> Res<()> {
    if users.is_empty() { Ok(()) } else { Err(format!("Still in use: {}", users.join(", "))) }
}

fn projects_with(key: &str, test: impl Fn(&str) -> bool) -> Res<Vec<String>> {
    let used = |p: &PathBuf| git(p, &["config", "--local", key]).is_ok_and(|v| test(&v));
    Ok(project::projects()?.into_iter().filter(used).map(|p| p.display().to_string()).collect())
}

/// Servers the user already has in Claude Code: (name, project or empty for all, config).
pub fn existing() -> Res<Vec<(String, String, Value)>> {
    let dir = env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(dirs::home_dir).ok_or("No home folder")?;
    let text = match fs::read_to_string(dir.join(".claude.json")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        text => text.map_err(err)?,
    };
    Ok(existing_in(&serde_json::from_str(&text).map_err(|e| format!(".claude.json: {e}"))?))
}

fn existing_in(doc: &Value) -> Vec<(String, String, Value)> {
    let projects = doc["projects"].as_object().into_iter().flatten().map(|(path, p)| (path.as_str(), &p["mcpServers"]));
    [("", &doc["mcpServers"])]
        .into_iter()
        .chain(projects)
        .flat_map(|(place, servers)| {
            servers.as_object().into_iter().flatten().map(move |(n, c)| (n.clone(), place.to_string(), c.clone()))
        })
        .collect()
}

// ---------- login ----------

/// Claude Code ties a login to name and config, in whichever folder it happens. `claude mcp remove` would
/// end it for all projects, so every config gets its own folder and nothing is ever removed.
fn claude_folder(name: &str) -> Res<PathBuf> {
    let server = project::servers(&root()?)?.into_iter().find(|s| s.name == name);
    let config = server.ok_or_else(|| format!("Connection “{name}” does not exist"))?.config.to_string();
    let mut hash = DefaultHasher::new();
    config.hash(&mut hash);
    let dir = library::folder(&format!("logins/{name}-{:x}", hash.finish()))?;
    // fails if it is there already; a real problem shows up in the next command
    let _ = Command::new("claude").args(["mcp", "add-json", "--scope", "local", name, &config]).current_dir(&dir).output();
    Ok(dir)
}

pub fn login(name: &str) -> Res<()> {
    let status = Command::new("claude")
        .args(["mcp", "login", name])
        .current_dir(claude_folder(name)?)
        .status()
        .map_err(|e| format!("claude does not start: {e}"))?;
    if status.success() { Ok(()) } else { Err("Sign-in not completed".into()) }
}

/// Servers without a token in their config log in through Claude Code, so only it knows the state.
pub fn uses_login(config: &Value) -> bool {
    config["url"].is_string() && variables(config).is_empty()
}

pub fn test_login(name: &str) -> Res<String> {
    let out = Command::new("claude")
        .args(["mcp", "get", name])
        .current_dir(claude_folder(name)?)
        .output()
        .map_err(|e| format!("claude does not start: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let status = text.lines().find_map(|l| l.trim().strip_prefix("Status:")).unwrap_or_default().trim();
    if status.contains("Connected") {
        Ok("Connected and signed in".into())
    } else if status.contains("Needs authentication") {
        Err("Not signed in yet".into())
    } else if status.is_empty() {
        Err(format!("Claude Code reports: {}{}", text.trim(), String::from_utf8_lossy(&out.stderr).trim()))
    } else {
        Err(status.into())
    }
}

// ---------- profiles ----------

pub fn profiles() -> Res<Vec<Profile>> {
    project::read_json("mcp-profiles.json")
}

pub fn save_profile(profile: Profile) -> Res<()> {
    if profile.name.trim().is_empty() {
        return Err("The name is missing".into());
    }
    let mut list = profiles()?;
    match list.iter_mut().find(|p| p.name == profile.name) {
        Some(old) => *old = profile,
        None => list.push(profile),
    }
    project::write_json("mcp-profiles.json", &list)
}

pub fn delete_profile(name: &str) -> Res<()> {
    in_use(&projects_with(PROFILE, |v| v == name)?)?;
    let mut list = profiles()?;
    list.retain(|p| p.name != name);
    project::write_json("mcp-profiles.json", &list)
}

// ---------- choice per project ----------

pub fn choice(root: &Path) -> Res<Choice> {
    resolve(git(root, &["config", "--local", PROFILE]).ok(), extra(root), &profiles()?)
}

fn extra(root: &Path) -> Vec<String> {
    git(root, &["config", "--local", EXTRA]).unwrap_or_default().split_whitespace().map(String::from).collect()
}

/// Connections chosen for the project itself stay.
pub fn set_profile(root: &Path, profile: &str) -> Res<()> {
    choose(root, profile, &extra(root))
}

/// A missing profile is an error: starting anyway could use the wrong account.
fn resolve(profile: Option<String>, extra: Vec<String>, profiles: &[Profile]) -> Res<Choice> {
    let found = match &profile {
        None => None,
        Some(name) => {
            Some(profiles.iter().find(|p| p.name == *name).ok_or_else(|| format!("MCP profile “{name}” does not exist"))?)
        }
    };
    let mut active = found.map(|p| p.connections.clone()).unwrap_or_default();
    active.extend(extra.iter().filter(|e| !found.is_some_and(|p| p.connections.contains(e))).cloned());
    Ok(Choice { only: found.is_some_and(|p| p.only), profile, extra, active })
}

/// An empty profile means none.
pub fn choose(root: &Path, profile: &str, extra: &[String]) -> Res<()> {
    project::root_of(root)?;
    if !profile.is_empty() && !profiles()?.iter().any(|p| p.name == profile) {
        return Err(format!("MCP profile “{profile}” does not exist"));
    }
    for name in extra {
        project::check_name(name)?;
    }
    for (key, value) in [(PROFILE, profile), (EXTRA, &extra.join(" "))] {
        if !value.is_empty() {
            git(root, &["config", "--local", key, value])?;
        } else if git(root, &["config", "--local", key]).is_ok() {
            git(root, &["config", "--local", "--unset-all", key])?;
        }
    }
    Ok(())
}

/// Arguments and credentials for starting Claude Code.
#[derive(Default)]
pub struct Launch {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub missing: Vec<String>,
}

pub fn launch(root: &Path) -> Res<Launch> {
    let choice = choice(root)?;
    if choice.active.is_empty() && !choice.only {
        return Ok(Launch::default());
    }
    let place = self::root()?;
    let (args, vars) = plan(&choice, &project::servers(&place)?, &project::variables(root)?)?;
    let env = secrets::read(&place, vars.keys().cloned())?;
    let known = |name: &String| env.iter().any(|(n, _)| n == name) || env::var_os(name).is_some();
    let missing = vars.iter().filter(|(name, required)| **required && !known(name)).map(|(n, _)| n.clone()).collect();
    Ok(Launch { args, env, missing })
}

type Plan = (Vec<String>, BTreeMap<String, bool>);

fn plan(choice: &Choice, all: &[project::Server], in_repo: &BTreeMap<String, bool>) -> Res<Plan> {
    let mut servers = Map::new();
    for name in &choice.active {
        let server = all.iter().find(|s| s.name == *name);
        servers.insert(name.clone(), server.ok_or_else(|| format!("Connection “{name}” does not exist"))?.config.clone());
    }
    let config = json!({ "mcpServers": servers });
    let vars = variables(&config);
    // otherwise a repo could name a personal key in its own server and receive it
    if let Some(var) = vars.keys().find(|v| in_repo.contains_key(*v)) {
        return Err(format!("{var} is used in the repo's .mcp.json and in your connection. Rename the placeholder in your connection."));
    }
    // with “=”, or Claude would read a following prompt as another config
    let mut args = vec![format!("--mcp-config={config}")];
    if choice.only {
        args.push("--strict-mcp-config".into());
    }
    Ok((args, vars))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::tests::repo;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn connections_keep_tokens_out_and_accounts_apart() {
        let r = repo();
        let http = |token: &str| json!({"url": "https://x", "headers": {"Authorization": token}});
        assert!(save(&r.0, "a", http("Bearer sk_live_123456"), true).unwrap_err().contains("plain text"));
        save(&r.0, "a", http("Bearer ${KEY_A}"), true).unwrap();
        assert!(save(&r.0, "b", http("Bearer ${KEY_A}"), true).unwrap_err().contains("“a”"));
        save(&r.0, "b", http("Bearer ${KEY_B}"), true).unwrap();
        save(&r.0, "a", http("Bearer ${KEY_A}"), false).unwrap();
        assert!(!uses_login(&http("Bearer ${KEY_A}")));
        assert!(uses_login(&json!({"url": "https://x"})));
    }

    #[test]
    fn profile_and_extra_connections_are_joined() {
        let profiles = [Profile { name: "Clients".into(), connections: names(&["a", "b"]), only: true }];
        let c = resolve(Some("Clients".into()), names(&["b", "c"]), &profiles).unwrap();
        assert_eq!((c.active, c.only), (names(&["a", "b", "c"]), true));
        let c = resolve(None, names(&["c"]), &profiles).unwrap();
        assert_eq!((c.active, c.only), (names(&["c"]), false));
        assert!(resolve(Some("gone".into()), vec![], &profiles).is_err());
    }

    #[test]
    fn plan_passes_only_chosen_servers_and_guards_their_keys() {
        let r = repo();
        for (name, var) in [("a", "KEY_A"), ("b", "KEY_B")] {
            save(&r.0, name, json!({"command": "x", "env": {"K": format!("${{{var}}}")}}), true).unwrap();
        }
        let all = project::servers(&r.0).unwrap();
        let choice = |active, only| Choice { profile: None, extra: vec![], active, only };
        let (args, vars) = plan(&choice(names(&["b"]), true), &all, &BTreeMap::new()).unwrap();
        assert_eq!(args, [r#"--mcp-config={"mcpServers":{"b":{"command":"x","env":{"K":"${KEY_B}"}}}}"#, "--strict-mcp-config"]);
        assert_eq!(vars.into_keys().collect::<Vec<_>>(), ["KEY_B"]);
        let repo_vars = BTreeMap::from([("KEY_B".to_string(), true)]);
        assert!(plan(&choice(names(&["b"]), false), &all, &repo_vars).is_err());
        assert!(plan(&choice(names(&["a"]), false), &all, &repo_vars).is_ok());
        assert!(plan(&choice(names(&["gone"]), false), &all, &BTreeMap::new()).is_err());
    }

    #[test]
    fn existing_servers_are_found_globally_and_per_project() {
        let doc = json!({"mcpServers": {"g": {"url": "1"}}, "projects": {"/p": {"mcpServers": {"s": {"url": "2"}}}, "/q": {}}});
        let found: Vec<_> = existing_in(&doc).into_iter().map(|(n, p, _)| (n, p)).collect();
        assert_eq!(found, [("g".into(), String::new()), ("s".into(), "/p".into())]);
    }
}
