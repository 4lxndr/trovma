use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

pub type Res<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Serialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub content: String,
}

#[derive(Serialize)]
pub struct Server {
    pub name: String,
    pub config: Value,
    pub program: Option<String>,
    pub program_found: bool,
    /// Fields that look like a secret written in clear text.
    pub plaintext: Vec<String>,
}

// ---------- git ----------

fn git(root: &Path, args: &[&str]) -> Res<String> {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().map_err(err)?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn root_of(path: &Path) -> Res<PathBuf> {
    git(path, &["rev-parse", "--show-toplevel"])
        .map(PathBuf::from)
        .map_err(|_| format!("Not a Git repository: {}", path.display()))
}

pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn ssh_command(key: &str) -> Res<String> {
    if !Path::new(key).is_file() {
        return Err(format!("SSH key not found: {key}"));
    }
    Ok(format!("ssh -i {} -o IdentitiesOnly=yes", sh_quote(key)))
}

/// `interactive`: ssh may ask on the terminal for a passphrase or an unknown host.
pub fn clone(url: &str, dest: &Path, key: &str, interactive: bool) -> Res<PathBuf> {
    let ssh = ssh_command(key)?;
    let mut cmd = Command::new("git");
    cmd.args(["clone", "-c", &format!("core.sshCommand={ssh}"), "-c", &format!("trovma.sshkey={key}")])
        .arg("--")
        .arg(url)
        .arg(dest)
        .env("GIT_ALLOW_PROTOCOL", "ssh:https:file");
    if interactive {
        if !cmd.status().map_err(err)?.success() {
            return Err("git clone failed".into());
        }
    } else {
        cmd.env("GIT_TERMINAL_PROMPT", "0").env("GIT_SSH_COMMAND", format!("{ssh} -o BatchMode=yes"));
        let out = cmd.output().map_err(err)?;
        if !out.status.success() {
            return Err(format!(
                "{}\n\nDoes the key need a passphrase, or is the host new? Then clone once in the terminal: trovma clone",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    root_of(dest)
}

pub fn ssh_key(root: &Path) -> Option<String> {
    git(root, &["config", "--local", "trovma.sshkey"]).ok()
}

pub fn set_ssh_key(root: &Path, key: &str) -> Res<()> {
    git(root, &["config", "--local", "core.sshCommand", &ssh_command(key)?])?;
    git(root, &["config", "--local", "trovma.sshkey", key]).map(drop)
}

/// Local git config is never cloned, so a foreign repo cannot claim another project's id.
pub fn id(root: &Path) -> Option<String> {
    git(root, &["config", "--local", "trovma.id"]).ok()
}

pub fn ensure_id(root: &Path) -> Res<String> {
    if let Some(id) = id(root) {
        return Ok(id);
    }
    let id = uuid::Uuid::new_v4().to_string();
    git(root, &["config", "--local", "trovma.id", &id])?;
    Ok(id)
}

pub fn ssh_keys() -> Vec<String> {
    let Some(dir) = dirs::home_dir().map(|h| h.join(".ssh")) else { return vec![] };
    let mut keys: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "pub"))
        .map(|p| p.with_extension(""))
        .filter(|p| p.is_file())
        .map(|p| p.display().to_string())
        .collect();
    keys.sort();
    keys
}

// ---------- project list ----------

fn list_file() -> Res<PathBuf> {
    Ok(dirs::config_dir().ok_or("No config folder")?.join("trovma/projects.json"))
}

fn read_list(file: &Path) -> Res<Vec<PathBuf>> {
    match fs::read_to_string(file) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| format!("{}: {e}", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(err(e)),
    }
}

pub fn projects() -> Res<Vec<PathBuf>> {
    Ok(read_list(&list_file()?)?.into_iter().filter(|p| p.is_dir()).collect())
}

pub fn register(root: &Path) -> Res<()> {
    let file = list_file()?;
    let mut list = read_list(&file)?;
    if !list.iter().any(|p| p == root) {
        list.push(root.to_path_buf());
        fs::create_dir_all(file.parent().unwrap()).map_err(err)?;
        fs::write(&file, serde_json::to_string_pretty(&list).map_err(err)?).map_err(err)?;
    }
    Ok(())
}

// ---------- repo files ----------

/// Resolves a path in the repo and rejects symlinks that lead out of it.
fn inside(root: &Path, rel: &str) -> Res<PathBuf> {
    let root = root.canonicalize().map_err(err)?;
    let path = root.join(rel);
    let mut probe = path.as_path();
    while probe.symlink_metadata().is_err() {
        probe = probe.parent().ok_or("Invalid path")?;
    }
    match probe.canonicalize() {
        Ok(real) if real.starts_with(&root) => Ok(path),
        _ => Err(format!("{rel} points outside the repository")),
    }
}

fn check_name(name: &str) -> Res<()> {
    let ok = !name.is_empty()
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    ok.then_some(()).ok_or_else(|| "Name: only letters, digits, - _ and . are allowed".into())
}

fn description(content: &str) -> String {
    let mut lines = content.lines();
    if lines.next() != Some("---") {
        return String::new();
    }
    // shortcut: single-line descriptions only, use a YAML parser if block scalars matter
    lines
        .take_while(|l| *l != "---")
        .find_map(|l| l.strip_prefix("description:"))
        .map(|d| d.trim().trim_matches(['"', '\'']).to_string())
        .unwrap_or_default()
}

pub fn skills(root: &Path) -> Res<Vec<Skill>> {
    let dir = inside(root, ".claude/skills")?;
    let mut out = vec![];
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(file) = inside(root, &format!(".claude/skills/{name}/SKILL.md")) else { continue };
        if let Ok(content) = fs::read_to_string(file) {
            out.push(Skill { description: description(&content), name, content });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

pub fn save_skill(root: &Path, name: &str, content: &str, create: bool) -> Res<()> {
    check_name(name)?;
    let file = inside(root, &format!(".claude/skills/{name}/SKILL.md"))?;
    if create && file.exists() {
        return Err(format!("Skill “{name}” already exists"));
    }
    fs::create_dir_all(file.parent().unwrap()).map_err(err)?;
    fs::write(file, content).map_err(err)
}

pub fn delete_skill(root: &Path, name: &str) -> Res<()> {
    check_name(name)?;
    fs::remove_dir_all(inside(root, &format!(".claude/skills/{name}"))?).map_err(err)
}

fn read_mcp(root: &Path) -> Res<Value> {
    let doc: Value = match fs::read_to_string(inside(root, ".mcp.json")?) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| format!(".mcp.json is not valid JSON: {e}"))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({ "mcpServers": {} }),
        Err(e) => return Err(err(e)),
    };
    let servers = doc.as_object().map(|o| o.get("mcpServers"));
    match servers {
        Some(None) | Some(Some(Value::Object(_))) => Ok(doc),
        _ => Err(".mcp.json: “mcpServers” must be an object".into()),
    }
}

fn edit_mcp(root: &Path, edit: impl FnOnce(&mut Map<String, Value>) -> Res<()>) -> Res<()> {
    let mut doc = read_mcp(root)?;
    let servers = doc.as_object_mut().unwrap().entry("mcpServers").or_insert_with(|| json!({}));
    edit(servers.as_object_mut().unwrap())?;
    let text = serde_json::to_string_pretty(&doc).map_err(err)? + "\n";
    fs::write(inside(root, ".mcp.json")?, text).map_err(err)
}

pub fn save_server(root: &Path, name: &str, config: Value, create: bool) -> Res<()> {
    check_name(name)?;
    if !(config["command"].is_string() || config["url"].is_string()) {
        return Err("The configuration needs “command” or “url”".into());
    }
    edit_mcp(root, |servers| {
        if create && servers.contains_key(name) {
            return Err(format!("MCP server “{name}” already exists"));
        }
        servers.insert(name.into(), config);
        Ok(())
    })
}

pub fn delete_server(root: &Path, name: &str) -> Res<()> {
    edit_mcp(root, |servers| {
        servers.shift_remove(name);
        Ok(())
    })
}

pub fn servers(root: &Path) -> Res<Vec<Server>> {
    let doc = read_mcp(root)?;
    let list = doc["mcpServers"].as_object().cloned().unwrap_or_default();
    Ok(list
        .into_iter()
        .map(|(name, config)| {
            let program = config["command"].as_str().map(String::from);
            Server {
                name,
                program_found: program.as_deref().is_none_or(|p| on_path(root, p)),
                program,
                plaintext: plaintext(&config),
                config,
            }
        })
        .collect())
}

fn on_path(root: &Path, program: &str) -> bool {
    if program.contains("${") {
        return true; // only known at launch
    }
    if program.contains('/') {
        return root.join(program).is_file();
    }
    // shortcut: an app opened from Finder gets a short PATH, read the login shell's PATH once there is a bundle
    env::var_os("PATH").is_some_and(|p| env::split_paths(&p).any(|d| d.join(program).is_file()))
}

fn plaintext(config: &Value) -> Vec<String> {
    ["env", "headers"]
        .iter()
        .filter_map(|section| config[*section].as_object())
        .flatten()
        .filter(|(key, value)| {
            let key = key.to_uppercase();
            ["TOKEN", "KEY", "SECRET", "PASSWORD", "AUTHORIZATION"].iter().any(|w| key.contains(w))
                && value.as_str().is_some_and(|v| !v.is_empty() && !v.contains("${"))
        })
        .map(|(key, _)| key.clone())
        .collect()
}

/// Variables used in `.mcp.json`; true = required (no default).
pub fn variables(root: &Path) -> Res<BTreeMap<String, bool>> {
    let mut vars = BTreeMap::new();
    collect(&read_mcp(root)?["mcpServers"], &mut vars);
    Ok(vars)
}

fn collect(value: &Value, vars: &mut BTreeMap<String, bool>) {
    match value {
        Value::Object(o) => o.values().for_each(|v| collect(v, vars)),
        Value::Array(a) => a.iter().for_each(|v| collect(v, vars)),
        Value::String(s) => {
            for part in s.split("${").skip(1) {
                let Some((body, _)) = part.split_once('}') else { continue };
                let (name, required) = body.split_once(":-").map_or((body, true), |(n, _)| (n, false));
                if check_var(name).is_ok() {
                    *vars.entry(name.into()).or_insert(false) |= required;
                }
            }
        }
        _ => {}
    }
}

pub fn check_var(name: &str) -> Res<()> {
    let ok = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    ok.then_some(()).ok_or_else(|| format!("Invalid variable name: {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tmp(PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn repo() -> Tmp {
        let dir = env::temp_dir().join(format!("trovma-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]).unwrap();
        Tmp(dir.canonicalize().unwrap())
    }

    #[test]
    fn clone_pins_key_with_odd_path_and_does_not_copy_id() {
        let (src, out) = (repo(), repo());
        ensure_id(&src.0).unwrap();
        let key = out.0.join("my 'key");
        fs::write(&key, "").unwrap();
        let key = key.to_str().unwrap();
        let url = format!("file://{}", src.0.display());
        let root = clone(&url, &out.0.join("copy"), key, false).unwrap();
        assert_eq!(ssh_key(&root).as_deref(), Some(key));
        let ssh = git(&root, &["config", "--local", "core.sshCommand"]).unwrap();
        let echoed = Command::new("sh").args(["-c", &ssh.replacen("ssh", "printf '%s\\n'", 1)]).output().unwrap();
        assert_eq!(String::from_utf8(echoed.stdout).unwrap().lines().nth(1), Some(key));
        assert_eq!(id(&root), None);
        assert!(clone(&url, &out.0.join("x"), "/no/such/key", false).is_err());
    }

    #[test]
    fn skills_roundtrip_and_reject_bad_names() {
        let r = repo();
        let text = "---\nname: a\ndescription: \"Does A\"\n---\nHello";
        save_skill(&r.0, "a", text, true).unwrap();
        let list = skills(&r.0).unwrap();
        assert_eq!((list[0].description.as_str(), list[0].content.as_str()), ("Does A", text));
        assert!(save_skill(&r.0, "a", "x", true).is_err());
        assert!(save_skill(&r.0, "../a", "x", true).is_err());
        assert!(delete_skill(&r.0, "..").is_err());
        delete_skill(&r.0, "a").unwrap();
        assert!(skills(&r.0).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_out_of_the_repo_are_refused() {
        let (r, other) = (repo(), repo());
        let target = other.0.join("SKILL.md");
        fs::write(&target, "private").unwrap();
        fs::create_dir_all(r.0.join(".claude/skills")).unwrap();
        std::os::unix::fs::symlink(&other.0, r.0.join(".claude/skills/evil")).unwrap();
        std::os::unix::fs::symlink(&target, r.0.join(".mcp.json")).unwrap();
        assert!(skills(&r.0).unwrap().is_empty());
        assert!(save_skill(&r.0, "evil", "x", false).is_err());
        assert!(delete_skill(&r.0, "evil").is_err());
        assert!(save_server(&r.0, "a", json!({"command": "x"}), true).is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "private");
    }

    #[test]
    fn mcp_edits_keep_unknown_fields_and_order() {
        let r = repo();
        let file = r.0.join(".mcp.json");
        fs::write(&file, r#"{"z":1,"mcpServers":{"b":{"command":"sh","x":2},"a":{"url":"u"}}}"#).unwrap();
        save_server(&r.0, "c", json!({"command": "nope-xyz", "env": {"API_TOKEN": "abc"}}), true).unwrap();
        assert!(save_server(&r.0, "b", json!({"url": "u"}), true).is_err());
        delete_server(&r.0, "a").unwrap();
        let text: String = fs::read_to_string(&file).unwrap().split_whitespace().collect();
        assert_eq!(
            text,
            r#"{"z":1,"mcpServers":{"b":{"command":"sh","x":2},"c":{"command":"nope-xyz","env":{"API_TOKEN":"abc"}}}}"#
        );
        let list = servers(&r.0).unwrap();
        assert!(list[0].program_found && !list[1].program_found);
        assert_eq!(list[1].plaintext, ["API_TOKEN"]);
    }

    #[test]
    fn broken_mcp_file_is_not_overwritten() {
        let r = repo();
        let file = r.0.join(".mcp.json");
        for broken in ["{ broken", "[]", r#"{"mcpServers":[]}"#] {
            fs::write(&file, broken).unwrap();
            assert!(servers(&r.0).is_err());
            assert!(save_server(&r.0, "a", json!({"command": "x"}), true).is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), broken);
        }
    }

    #[test]
    fn variables_know_defaults() {
        let r = repo();
        let config = json!({"command": "x", "args": ["${A:-1}", "${B}/${A:-2}"], "env": {"T": "Bearer ${C}", "D": "${bad-name}"}});
        save_server(&r.0, "s", config, true).unwrap();
        let want = [("A", false), ("B", true), ("C", true)].map(|(k, v)| (k.to_string(), v));
        assert_eq!(variables(&r.0).unwrap(), BTreeMap::from(want));
    }
}
