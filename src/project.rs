use serde::{Serialize, de::DeserializeOwned};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::io::Write;
use std::process::{Command, Output, Stdio};
use std::{env, fs};

pub type Res<T> = Result<T, String>;

pub fn err(e: impl std::fmt::Display) -> String {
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

pub const PROTOCOLS: &str = "ssh:https:file";

pub fn git(root: &Path, args: &[&str]) -> Res<String> {
    let out = command("git").arg("-C").arg(root).args(args).output().map_err(err)?;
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

/// `interactive`: ssh may ask on the terminal for a passphrase or an unknown host. An empty key means Git's default.
pub fn clone(url: &str, dest: &Path, key: &str, interactive: bool) -> Res<PathBuf> {
    let mut cmd = command("git");
    cmd.arg("clone");
    let mut ssh = "ssh".to_string();
    if !key.is_empty() {
        ssh = ssh_command(key)?;
        cmd.args(["-c", &format!("core.sshCommand={ssh}"), "-c", &format!("trovma.sshkey={key}")]);
    }
    cmd.arg("--")
        .arg(url)
        .arg(dest)
        .env("GIT_ALLOW_PROTOCOL", PROTOCOLS);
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

fn ssh_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".ssh"))
}

/// Makes `~/.ssh/id_ed25519_<name>` and returns its path.
pub fn create_ssh_key(name: &str, comment: &str) -> Res<String> {
    create_key_in(&ssh_dir().ok_or("No home folder")?, name, comment)
}

/// Without a passphrase, because Trovma runs Git without a terminal that could ask for it. Never replaces a key.
fn create_key_in(dir: &Path, name: &str, comment: &str) -> Res<String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c)) || comment.contains(char::is_control) {
        return Err("The key needs a simple name".into());
    }
    let key = dir.join(format!("id_ed25519_{name}"));
    if [&key, &key.with_extension("pub")].iter().any(|p| p.symlink_metadata().is_ok()) {
        return Err(format!("{} exists already. Please choose it from the list.", key.display()));
    }
    let out = command("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"]).arg(&key).output();
    let out = out.map_err(|e| format!("ssh-keygen does not start: {e}"))?;
    if out.status.success() { Ok(key.display().to_string()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().into()) }
}

/// Only for a key from the list, so the window cannot read other files.
pub fn public_key(key: &str) -> Res<String> {
    if !ssh_keys().iter().any(|k| k == key) {
        return Err(format!("SSH key not found: {key}"));
    }
    fs::read_to_string(format!("{key}.pub")).map(|s| s.trim().into()).map_err(err)
}

pub fn ssh_keys() -> Vec<String> {
    let Some(dir) = ssh_dir() else { return vec![] };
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

/// `TROVMA_HOME` replaces the config folder, for tests.
pub fn config_dir() -> Res<PathBuf> {
    match env::var_os("TROVMA_HOME") {
        Some(dir) => Ok(dir.into()),
        None => Ok(dirs::config_dir().ok_or("No config folder")?.join("trovma")),
    }
}

pub fn read_json<T: DeserializeOwned + Default>(name: &str) -> Res<T> {
    let file = config_dir()?.join(name);
    match fs::read_to_string(&file) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| format!("{}: {e}", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(err(e)),
    }
}

pub fn write_json(name: &str, value: &impl Serialize) -> Res<()> {
    let dir = config_dir()?;
    fs::create_dir_all(&dir).map_err(err)?;
    fs::write(dir.join(name), serde_json::to_string_pretty(value).map_err(err)?).map_err(err)
}

pub fn projects() -> Res<Vec<PathBuf>> {
    Ok(read_json::<Vec<PathBuf>>("projects.json")?.into_iter().filter(|p| p.is_dir()).map(slashes).collect())
}

pub fn register(root: &Path) -> Res<()> {
    let mut list: Vec<PathBuf> = read_json("projects.json")?;
    if !list.iter().any(|p| p == root) {
        list.push(root.to_path_buf());
        write_json("projects.json", &list)?;
    }
    Ok(())
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Found {
    pub path: PathBuf,
    /// Lies inside another repository.
    pub nested: bool,
    pub known: bool,
}

/// With `/` like Git writes it, also on Windows. The window compares paths as text.
pub fn slashes(path: PathBuf) -> PathBuf {
    if cfg!(windows) { path.to_string_lossy().replace('\\', "/").into() } else { path }
}

/// The path as Git writes it.
pub fn real(dir: &Path) -> Res<PathBuf> {
    // on Windows canonical paths start with \\\\?\\, which Git does not use
    let real = if cfg!(windows) { std::path::absolute(dir) } else { dir.canonicalize() };
    real.map(slashes).map_err(|e| format!("{}: {e}", dir.display()))
}

/// All repositories at or below `dir`. Worktrees and submodules (`.git` is a file) belong to their main repo.
pub fn find(dir: &Path) -> Res<Vec<Found>> {
    fn walk(dir: &Path, nested: bool, known: &[PathBuf], found: &mut Vec<Found>) {
        let is_repo = dir.join(".git/HEAD").is_file();
        if is_repo {
            found.push(Found { path: slashes(dir.into()), nested, known: known.iter().any(|p| p == dir) });
        }
        // unreadable folders are skipped, symlinks are not followed
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let skip = name.starts_with('.') || ["node_modules", "vendor", "target", "Library"].contains(&&*name);
            if !skip && entry.file_type().is_ok_and(|t| t.is_dir()) {
                walk(&entry.path(), nested || is_repo, known, found);
            }
        }
    }
    let dir = real(dir)?;
    let mut found = vec![];
    walk(&dir, false, &projects()?, &mut found);
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

/// Only forgets the project, the folder stays.
pub fn unregister(root: &Path) -> Res<()> {
    let mut list: Vec<PathBuf> = read_json("projects.json")?;
    list.retain(|p| p != root);
    write_json("projects.json", &list)
}

// ---------- repo files ----------

/// Resolves a path in the repo and rejects symlinks that lead out of it.
pub fn inside(root: &Path, rel: &str) -> Res<PathBuf> {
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

pub fn check_name(name: &str) -> Res<()> {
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

pub fn on_path(root: &Path, program: &str) -> bool {
    if program.contains("${") {
        return true; // only known at launch
    }
    if program.contains('/') {
        return root.join(program).is_file();
    }
    find_program(program).is_some()
}

fn find_program(name: &str) -> Option<PathBuf> {
    // npx and others are scripts on Windows
    let endings: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat"] } else { &[""] };
    let path = env::var_os("PATH")?;
    env::split_paths(&path).flat_map(|d| endings.iter().map(move |e| d.join(format!("{name}{e}")))).find(|p| p.is_file())
}

/// Use this instead of `Command::new`: on Windows it finds scripts and opens no console windows from the GUI.
pub fn command(program: &str) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut cmd = Command::new(find_program(program).unwrap_or_else(|| program.into()));
        if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new(program);
        // an AppImage points these at its own libraries, which break the system's curl, git and others
        if let Some(dir) = env::var("APPDIR").ok().filter(|d| d.starts_with('/')) {
            for (key, value) in env::vars_os() {
                let Some(value) = value.to_str().filter(|v| v.contains(&dir) || v.contains(MOUNT)) else { continue };
                match without_dir(value, &dir) {
                    Some(rest) => cmd.env(key, rest),
                    None => cmd.env_remove(key),
                };
            }
        }
        cmd
    }
}

/// Where AppImages are mounted. After an update the new version still inherits the paths of the old one.
#[cfg(not(windows))]
const MOUNT: &str = "/.mount_";

/// Drops the entries below `dir` or any AppImage from a list such as PATH. None if nothing is left.
#[cfg(not(windows))]
fn without_dir(list: &str, dir: &str) -> Option<String> {
    let rest: Vec<&str> = list.split(':').filter(|e| !e.is_empty() && !Path::new(e).starts_with(dir) && !e.contains(MOUNT)).collect();
    (!rest.is_empty()).then(|| rest.join(":"))
}

/// Uses the system's curl and passes `lines` on stdin, so tokens stay out of the process list.
pub fn curl(args: &[&str], lines: &[(&str, String)]) -> Res<Output> {
    let mut input = String::from("proto = \"=http,https\"\n");
    for (key, v) in lines {
        if v.contains(['\n', '\r']) {
            return Err("A value contains a line break".into());
        }
        input += &format!("{key} = \"{}\"\n", v.replace('\\', r"\\").replace('"', "\\\""));
    }
    let mut child = command("curl")
        .args(["-q", "-sS", "-m", "15"])
        .args(args)
        .args(["-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("curl does not start: {e}"))?;
    child.stdin.take().unwrap().write_all(input.as_bytes()).map_err(err)?;
    child.wait_with_output().map_err(err)
}

pub fn plaintext(config: &Value) -> Vec<String> {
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

pub fn collect(value: &Value, vars: &mut BTreeMap<String, bool>) {
    match value {
        Value::Object(o) => o.values().for_each(|v| collect(v, vars)),
        Value::Array(a) => a.iter().for_each(|v| collect(v, vars)),
        Value::String(s) => {
            expand(s, |name, default| {
                *vars.entry(name.into()).or_insert(false) |= default.is_none();
                None
            });
        }
        _ => {}
    }
}

/// Calls `f(name, default)` for each `${NAME}` or `${NAME:-default}`; `None` keeps the placeholder.
pub fn expand(s: &str, mut f: impl FnMut(&str, Option<&str>) -> Option<String>) -> String {
    let (mut out, mut rest) = (String::new(), s);
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let Some(end) = rest.find('}') else { break };
        let (raw, tail) = rest.split_at(end + 1);
        let body = &raw[2..end];
        let (name, default) = body.split_once(":-").map_or((body, None), |(n, d)| (n, Some(d)));
        let new = if check_var(name).is_ok() { f(name, default) } else { None };
        out.push_str(new.as_deref().unwrap_or(raw));
        rest = tail;
    }
    out + rest
}

/// Rebuilds a JSON value with every string passed through `f`.
pub fn map_strings(value: &Value, f: &mut dyn FnMut(&str) -> String) -> Value {
    match value {
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), map_strings(v, f))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(|v| map_strings(v, f)).collect()),
        Value::String(s) => Value::String(f(s)),
        other => other.clone(),
    }
}

// ---------- rules and settings ----------

pub const EDITABLE: [&str; 3] = ["CLAUDE.md", "AGENTS.md", ".claude/settings.json"];

/// `None` if the file does not exist.
pub fn read_file(root: &Path, name: &str) -> Res<Option<String>> {
    match fs::read_to_string(inside(root, name)?) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{name}: {e}")),
    }
}

pub fn save_file(root: &Path, name: &str, content: &str) -> Res<()> {
    if !EDITABLE.contains(&name) {
        return Err(format!("{name} cannot be edited here"));
    }
    if name.ends_with(".json") {
        serde_json::from_str::<Map<String, Value>>(content).map_err(|e| format!("Not a valid JSON object: {e}"))?;
    }
    let file = inside(root, name)?;
    fs::create_dir_all(file.parent().unwrap()).map_err(err)?;
    fs::write(file, content).map_err(err)
}

/// Moves the rules to AGENTS.md, which Codex and Cursor read, and imports them in CLAUDE.md.
pub fn share_rules(root: &Path) -> Res<()> {
    if read_file(root, "AGENTS.md")?.is_some() {
        return Err("AGENTS.md already exists".into());
    }
    let rules = read_file(root, "CLAUDE.md")?.ok_or("CLAUDE.md does not exist yet")?;
    save_file(root, "AGENTS.md", &rules)?;
    save_file(root, "CLAUDE.md", "@AGENTS.md\n")
}

pub fn check_var(name: &str) -> Res<()> {
    let ok = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    ok.then_some(()).ok_or_else(|| format!("Invalid variable name: {name}"))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub struct Tmp(pub PathBuf);
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    pub fn repo() -> Tmp {
        let dir = env::temp_dir().join(format!("trovma-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]).unwrap();
        Tmp(dir.canonicalize().unwrap())
    }

    #[test]
    fn a_new_ssh_key_replaces_nothing() {
        let r = Tmp(env::temp_dir().join(format!("trovma-{}", uuid::Uuid::new_v4())));
        fs::create_dir_all(&r.0).unwrap();
        let key = create_key_in(&r.0, "work", "a@example.invalid").unwrap();
        let read = || (fs::read_to_string(&key).unwrap(), fs::read_to_string(format!("{key}.pub")).unwrap());
        let before = read();
        assert!(before.1.starts_with("ssh-ed25519 ") && before.1.trim().ends_with(" a@example.invalid"));
        assert!(create_key_in(&r.0, "work", "b").is_err());
        assert_eq!(read(), before);
        for (name, comment) in [("", "a"), ("../x", "a"), ("a b", "a"), ("ok", "a\nb")] {
            assert!(create_key_in(&r.0, name, comment).is_err(), "{name}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_look_like_those_of_git() {
        let top = Tmp(env::temp_dir().join(format!("trovma-{}", uuid::Uuid::new_v4())));
        let dir = top.0.join("a").join("x");
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]).unwrap();
        let found = find(&top.0).unwrap().remove(0).path;
        for path in [&real(&dir).unwrap(), &found, &root_of(&dir).unwrap()] {
            let path = path.to_str().unwrap();
            assert!(path.ends_with("/a/x") && !path.contains('\\'), "{path}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn appimage_paths_are_dropped() {
        let dir = "/tmp/.mount_TrovmaX";
        assert_eq!(without_dir("/tmp/.mount_TrovmaX/usr/lib/:/tmp/.mount_TrovmaX/lib:", dir), None);
        assert_eq!(without_dir("/tmp/.mount_TrovmaX/usr/bin:/usr/bin:/bin", dir).as_deref(), Some("/usr/bin:/bin"));
        assert_eq!(without_dir("/tmp/.mount_TrovmaX/usr/lib:/tmp/.mount_TrovmaOld/usr/lib:/opt/lib", dir).as_deref(), Some("/opt/lib"));
        assert_eq!(without_dir("/opt/trovma/bin:/opt/trovma2/bin", "/opt/trovma").as_deref(), Some("/opt/trovma2/bin"));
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
    fn find_sees_nested_repos_but_no_dependencies_worktrees_or_links() {
        let top = repo();
        let dir = top.0.join("all");
        for path in ["b", "group/a", "group/a/packages/inner", "b/node_modules/dep", ".hidden/x"] {
            fs::create_dir_all(dir.join(path)).unwrap();
            git(&dir.join(path), &["init", "-q"]).unwrap();
        }
        fs::create_dir_all(dir.join("worktree")).unwrap();
        fs::write(dir.join("worktree/.git"), "gitdir: ../b/.git").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&dir, dir.join("loop")).unwrap();
        let found: Vec<_> = find(&dir).unwrap().into_iter().map(|f| (f.path, f.nested)).collect();
        assert_eq!(found, [
            (dir.join("b"), false),
            (dir.join("group/a"), false),
            (dir.join("group/a/packages/inner"), true),
        ]);
        assert!(find(&dir.join("missing")).is_err());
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
    fn rules_can_be_shared_once() {
        let r = repo();
        save_file(&r.0, "CLAUDE.md", "Rules").unwrap();
        share_rules(&r.0).unwrap();
        assert_eq!(read_file(&r.0, "AGENTS.md").unwrap().as_deref(), Some("Rules"));
        assert_eq!(read_file(&r.0, "CLAUDE.md").unwrap().as_deref(), Some("@AGENTS.md\n"));
        assert!(share_rules(&r.0).is_err());
        assert!(save_file(&r.0, ".claude/settings.json", "[1]").is_err());
        assert!(save_file(&r.0, ".git/config", "x").is_err());
    }

    #[test]
    fn expand_keeps_what_it_cannot_read() {
        let up = |s| expand(s, |n, d| d.map_or(Some(n.to_lowercase()), |d| Some(d.into())));
        assert_eq!(up("a ${B} ${C:-x} ${env:D} ${E"), "a b x ${env:D} ${E");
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
