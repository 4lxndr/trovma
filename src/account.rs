//! Shares profiles, MCP connections and assignments with an account on the website.
//! Secrets and private keys never leave this computer, and nothing from the account is applied unseen:
//! an MCP server is a program that would run here.
use crate::project::{self, Res, check_name, err, git};
use crate::{connections, git as profiles, secrets};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::env;

/// Order in which entries are saved, so what an entry refers to is there already. Deleted in reverse.
const KINDS: [&str; 4] = ["git_profile", "mcp_server", "mcp_profile", "assignment"];
/// Kind and key.
type Id = (String, String);

#[derive(Serialize, Deserialize, Default)]
struct State {
    /// The entries belong to this server and login, another one starts from zero.
    server: String,
    login: String,
    /// What this computer and the account last agreed on.
    agreed: Vec<(Id, Value)>,
}

#[derive(Serialize)]
pub struct Status {
    pub server: String,
    pub login: Option<String>,
}

#[derive(Deserialize)]
struct Item {
    kind: String,
    key: String,
    /// null: deleted
    value: Value,
    version: u64,
    updated_by: String,
}

#[derive(Serialize, Debug, PartialEq, Clone)]
pub struct Change {
    pub kind: String,
    pub key: String,
    /// "push", "pull" or "conflict"
    pub way: &'static str,
    /// null: does not exist
    pub mine: Value,
    pub theirs: Value,
    pub version: u64,
    /// Device that changed the account's entry last.
    pub by: String,
}

#[derive(Serialize)]
pub struct Changes {
    pub list: Vec<Change>,
    /// Stays on this computer, with the reason.
    pub skipped: Vec<(String, String)>,
}

/// What the user decided for a change they saw.
#[derive(Deserialize)]
pub struct Pick {
    pub kind: String,
    pub key: String,
    pub version: u64,
    /// true: the account's entry wins
    pub theirs: bool,
}

// ---------- server ----------

/// `TROVMA_SERVER` is for development.
fn server() -> Res<String> {
    let url = env::var("TROVMA_SERVER").unwrap_or_else(|_| "https://trovma.app".into());
    let host = url.strip_prefix("http://").unwrap_or_default();
    let local = host == "localhost" || host.starts_with("localhost:");
    if url.starts_with("https://") || local { Ok(url.trim_end_matches('/').into()) } else { Err("The server needs https".into()) }
}

/// Stored per server, so a token never reaches another one.
fn token(server: &str) -> Res<keyring::Entry> {
    secrets::entry("account", server)
}

fn request(path: &str, body: Option<Value>, token: Option<&str>) -> Res<(u16, Value)> {
    let mut lines = vec![("url", format!("{}/api/{path}", server()?))];
    if let Some(body) = body {
        lines.push(("data-raw", body.to_string()));
        lines.push(("header", "Content-Type: application/json".into()));
        lines.push(("header", "Expect:".into()));
    }
    if let Some(token) = token {
        lines.push(("header", format!("Authorization: Bearer {token}")));
    }
    let out = project::curl(&["--max-filesize", "20000000", "-w", "\n%{http_code}"], &lines)?;
    if !out.status.success() {
        return Err(format!("The account is not reachable: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, code) = text.rsplit_once('\n').ok_or("Empty answer")?;
    let code = code.parse().map_err(err)?;
    let body: Value = serde_json::from_str(body).map_err(|_| format!("The account answers with HTTP {code}"))?;
    if code >= 400 {
        return Err(match code {
            401 => "This computer is no longer connected to your account. Please connect it again.".into(),
            _ => body["error"].as_str().unwrap_or("Unknown error").into(),
        });
    }
    Ok((code, body))
}

fn signed(path: &str, body: Option<Value>) -> Res<Value> {
    let token = match token(&server()?)?.get_password() {
        Ok(token) => token,
        Err(keyring::Error::NoEntry) => return Err("This computer is not connected to an account".into()),
        Err(e) => return Err(err(e)),
    };
    Ok(request(path, body, Some(&token))?.1)
}

// ---------- connect ----------

fn state() -> Res<State> {
    let state: State = project::read_json("account.json")?;
    Ok(if state.server == server()? { state } else { State::default() })
}

pub fn status() -> Res<Status> {
    Ok(Status { server: server()?, login: Some(state()?.login).filter(|l| !l.is_empty()) })
}

/// Proves to the server that the poll comes from here. Lives only as long as the window.
static WAITING: Mutex<Option<String>> = Mutex::new(None);

fn device() -> String {
    // on a Mac the host name can be a random id
    let (program, args): (&str, &[&str]) = if cfg!(target_os = "macos") { ("scutil", &["--get", "ComputerName"]) } else { ("hostname", &[]) };
    let name = project::command(program).args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let name: String = name.unwrap_or_default().trim_end_matches(".local").chars().filter(|c| !c.is_control()).take(80).collect();
    if name.is_empty() { "Computer".into() } else { name }
}

/// Returns the code to compare with the browser.
pub fn connect() -> Res<String> {
    let (_, link) = request("link", Some(json!({ "device": device() })), None)?;
    let (Some(secret), Some(code)) = (link["secret"].as_str(), link["code"].as_str()) else { return Err("Invalid answer".into()) };
    // it becomes part of a command
    if !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err("Invalid answer".into());
    }
    *WAITING.lock().map_err(err)? = Some(secret.into());
    let url = format!("{}/account?connect={code}", server()?);
    let (program, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &[&url])
    } else if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler", &url])
    } else {
        ("xdg-open", &[&url])
    };
    project::command(program).args(args).spawn().map_err(|_| format!("Please open {url}"))?;
    Ok(code.into())
}

pub fn poll() -> Res<bool> {
    let secret = WAITING.lock().map_err(err)?.clone().ok_or("Please start again")?;
    let (code, got) = request("link/token", Some(json!({ "secret": secret })), None)?;
    if code == 202 {
        return Ok(false);
    }
    let (Some(new), Some(login)) = (got["token"].as_str(), got["login"].as_str()) else { return Err("Invalid answer".into()) };
    let server = server()?;
    token(&server)?.set_password(new).map_err(err)?;
    let old = state()?;
    let agreed = if old.login == login { old.agreed } else { vec![] };
    project::write_json("account.json", &State { server, login: login.into(), agreed })?;
    *WAITING.lock().map_err(err)? = None;
    Ok(true)
}

/// Works offline too; the device then stays listed on the website until it is removed there.
pub fn disconnect() -> Res<()> {
    let _ = signed("logout", Some(json!({})));
    match token(&server()?)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => project::write_json("account.json", &State::default()),
        Err(e) => Err(err(e)),
    }
}

// ---------- this computer ----------

/// `git@host:team/x.git`, `ssh://git@host/team/x` and `https://host/team/x.git` are the same project.
fn project_key(url: &str) -> Option<String> {
    let (rest, web) = match url.split_once("://") {
        Some(("https" | "http" | "ssh" | "git", rest)) => (rest.to_string(), true),
        Some(_) => return None,
        None => (url.replacen(':', "/", 1), false),
    };
    let (host, path) = rest.split_once('/')?;
    if !web && !url.split('/').next()?.contains(':') {
        return None; // a folder
    }
    let host = host.rsplit('@').next()?.to_lowercase();
    let path = path.trim_matches('/').trim_end_matches(".git");
    let ok = host.contains('.') && !path.is_empty() && !path.contains(char::is_whitespace) && !path.contains("//");
    ok.then(|| format!("{host}/{path}"))
}

/// Tokens belong in the keychain. Same rule as `secretIn` on the server.
fn secret_in(config: &Value) -> Option<String> {
    if let Some(field) = project::plaintext(config).pop() {
        return Some(field);
    }
    let mut found = None;
    project::map_strings(config, &mut |s| {
        let mut rest = String::new();
        let mut tail = s;
        while let Some((before, after)) = tail.split_once("${") {
            let Some((_, after)) = after.split_once('}') else { break };
            rest += before;
            rest.push(' ');
            tail = after;
        }
        rest += tail;
        let run = rest.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).find(|r| {
            r.len() >= 20 && r.contains(|c: char| c.is_ascii_alphabetic()) && r.contains(|c: char| c.is_ascii_digit())
        });
        if let Some(run) = run {
            found = Some(format!("{}…", &run[..6]));
        }
        String::new()
    });
    found
}

fn ssh_home() -> Res<PathBuf> {
    Ok(dirs::home_dir().ok_or("No home folder")?.join(".ssh"))
}

struct Local {
    entries: BTreeMap<Id, Value>,
    /// Cannot be compared, so neither side is touched.
    skipped: BTreeMap<Id, String>,
    clones: BTreeMap<String, Vec<PathBuf>>,
}

fn local() -> Res<Local> {
    let mut entries = BTreeMap::new();
    let mut skipped = BTreeMap::new();
    let id = |kind: &str, key: &str| (kind.to_string(), key.to_string());
    let ssh = ssh_home()?;
    for p in profiles::profiles()? {
        let key = Path::new(&p.ssh_key);
        let file = key.file_name().and_then(|f| f.to_str()).filter(|_| key.parent() == Some(&ssh));
        match file {
            _ if p.ssh_key.is_empty() => drop(entries.insert(id(KINDS[0], &p.name), json!({"user": p.user, "email": p.email, "ssh_key": ""}))),
            Some(f) => drop(entries.insert(id(KINDS[0], &p.name), json!({"user": p.user, "email": p.email, "ssh_key": format!("~/.ssh/{f}")}))),
            None => drop(skipped.insert(id(KINDS[0], &p.name), "The SSH key is not in ~/.ssh".into())),
        }
    }
    for s in project::servers(&connections::root()?)? {
        match secret_in(&s.config) {
            None => drop(entries.insert(id(KINDS[1], &s.name), s.config)),
            Some(what) => drop(skipped.insert(id(KINDS[1], &s.name), format!("{what} looks like a secret in plain text"))),
        }
    }
    for p in connections::profiles()? {
        entries.insert(id(KINDS[2], &p.name), json!({"connections": p.connections, "only": p.only}));
    }
    let mut clones: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for root in project::projects()? {
        if let Some(key) = git(&root, &["remote", "get-url", "origin"]).ok().and_then(|url| project_key(&url)) {
            clones.entry(key).or_default().push(root);
        }
    }
    for (key, roots) in &clones {
        let values: Vec<Value> = roots.iter().map(|r| assignment(r)).collect();
        if values.iter().any(|v| *v != values[0]) {
            skipped.insert(id(KINDS[3], key), format!("{} copies on this computer have different profiles", roots.len()));
        } else if !values[0].is_null() {
            entries.insert(id(KINDS[3], key), values[0].clone());
        }
    }
    Ok(Local { entries, skipped, clones })
}

/// null: nothing chosen
fn assignment(root: &Path) -> Value {
    let get = |key| git(root, &["config", "--local", key]).ok();
    let (profile, mcp, extra) = (get("trovma.profile"), get(connections::PROFILE), connections::extra(root));
    if profile.is_none() && mcp.is_none() && extra.is_empty() { Value::Null } else { json!({"git": profile, "mcp": mcp, "extra": extra}) }
}

// ---------- compare ----------

/// `agreed` tells who changed something. Projects that are not on this computer (`here`) are left alone.
fn compare(mine: &BTreeMap<Id, Value>, items: &[Item], agreed: &BTreeMap<Id, Value>, here: impl Fn(&Id) -> bool) -> Vec<Change> {
    let theirs: BTreeMap<Id, &Item> = items.iter().map(|i| ((i.kind.clone(), i.key.clone()), i)).collect();
    let ids: BTreeSet<&Id> = mine.keys().chain(theirs.keys()).chain(agreed.keys()).collect();
    let mut list: Vec<Change> = ids
        .into_iter()
        .filter(|id| KINDS.contains(&id.0.as_str()) && here(id))
        .filter_map(|id| {
            let item = theirs.get(id);
            let m = mine.get(id).cloned().unwrap_or_default();
            let t = item.map(|i| i.value.clone()).unwrap_or_default();
            let before = agreed.get(id).cloned().unwrap_or_default();
            let way = if m == t {
                return None;
            } else if t == before {
                "push"
            } else if m == before {
                "pull"
            } else {
                "conflict"
            };
            let (version, by) = item.map_or((0, String::new()), |i| (i.version, i.updated_by.clone()));
            Some(Change { kind: id.0.clone(), key: id.1.clone(), way, mine: m, theirs: t, version, by })
        })
        .collect();
    list.sort_by_key(|c| KINDS.iter().position(|k| *k == c.kind));
    list
}

fn fetch() -> Res<(State, Local, Vec<Item>, Vec<Change>)> {
    let items: Vec<Item> = serde_json::from_value(signed("items", None)?["items"].take()).map_err(err)?;
    let (state, local) = (state()?, local()?);
    let agreed = state.agreed.iter().cloned().collect();
    let here = |id: &Id| !local.skipped.contains_key(id) && (id.0 != KINDS[3] || local.clones.contains_key(&id.1));
    let list = compare(&local.entries, &items, &agreed, here);
    Ok((state, local, items, list))
}

pub fn changes() -> Res<Changes> {
    let (_, local, _, list) = fetch()?;
    Ok(Changes { list, skipped: local.skipped.into_iter().map(|((_, key), why)| (key, why)).collect() })
}

// ---------- apply ----------

fn names(value: &Value) -> Res<Vec<String>> {
    let list: Vec<String> = serde_json::from_value(value.clone()).map_err(err)?;
    list.iter().try_for_each(|n| check_name(n))?;
    Ok(list)
}

/// Checks what the server sent like foreign input.
fn apply(kind: &str, key: &str, v: &Value, clones: &BTreeMap<String, Vec<PathBuf>>) -> Res<()> {
    let text = |field: &str| v[field].as_str().map(String::from).ok_or_else(|| format!("“{field}” is missing"));
    let gone = v.is_null();
    match kind {
        "git_profile" if gone => profiles::delete_profile(key),
        "git_profile" => {
            let ssh_key = match text("ssh_key")?.as_str() {
                "" => String::new(),
                path => {
                    let file = path.strip_prefix("~/.ssh/").filter(|f| !f.contains(['/', '\\']) && !f.starts_with('.'));
                    let path = ssh_home()?.join(file.ok_or("The SSH key must be in ~/.ssh")?);
                    if !path.is_file() {
                        return Err(format!("This computer has no key {}", path.display()));
                    }
                    path.display().to_string()
                }
            };
            profiles::save_profile(profiles::Profile { name: key.into(), user: text("user")?, email: text("email")?, ssh_key })
        }
        "mcp_server" if gone => connections::delete(&connections::root()?, key),
        "mcp_server" => connections::save(&connections::root()?, key, v.clone(), false),
        "mcp_profile" if gone => connections::delete_profile(key),
        "mcp_profile" => connections::save_profile(connections::Profile {
            name: key.into(),
            connections: names(&v["connections"])?,
            only: v["only"].as_bool().ok_or("“only” is missing")?,
        }),
        _ => {
            let git_profile = v["git"].as_str().map(profiles::profile).transpose()?;
            let extra = if gone { vec![] } else { names(&v["extra"])? };
            for root in clones.get(key).into_iter().flatten() {
                match &git_profile {
                    Some(p) => profiles::apply(root, p)?,
                    None => profiles::detach(root)?,
                }
                connections::choose(root, v["mcp"].as_str().unwrap_or_default(), &extra)?;
            }
            Ok(())
        }
    }
}

/// Returns what did not work. Only entries that still look like what the user saw are touched.
pub fn sync(picks: Vec<Pick>) -> Res<Vec<String>> {
    let (mut state, local, items, list) = fetch()?;
    let mut problems = vec![];
    let (mut push, mut pull) = (vec![], vec![]);
    for pick in &picks {
        match list.iter().find(|c| c.kind == pick.kind && c.key == pick.key) {
            Some(c) if c.version == pick.version => if pick.theirs { pull.push(c) } else { push.push(c) },
            Some(_) => problems.push(format!("{}: changed in the meantime, please check again", pick.key)),
            None => {} // both sides agree by now
        }
    }
    let mut agreed: BTreeMap<Id, Value> = state.agreed.into_iter().collect();
    let mut agree = |kind: &str, key: &str, value: &Value| {
        let id = (kind.to_string(), key.to_string());
        if value.is_null() { agreed.remove(&id) } else { agreed.insert(id, value.clone()) };
    };
    for i in &items {
        if !i.value.is_null() && local.entries.get(&(i.kind.clone(), i.key.clone())) == Some(&i.value) {
            agree(&i.kind, &i.key, &i.value);
        }
    }
    let (gone, new): (Vec<&Change>, Vec<&Change>) = pull.into_iter().partition(|c| c.theirs.is_null());
    for c in new.into_iter().chain(gone.into_iter().rev()) {
        match apply(&c.kind, &c.key, &c.theirs, &local.clones) {
            Ok(()) => agree(&c.kind, &c.key, &c.theirs),
            Err(e) => problems.push(format!("{}: {e}", c.key)),
        }
    }
    let mut refused = None;
    if !push.is_empty() {
        let body: Vec<Value> = push.iter().map(|c| json!({"kind": c.kind, "key": c.key, "value": c.mine, "base": c.version})).collect();
        match signed("items", Some(json!({ "changes": body }))) {
            Ok(answer) => {
                let saved = answer["saved"].as_array().cloned().unwrap_or_default();
                for c in push {
                    if saved.iter().any(|s| s["kind"] == c.kind.as_str() && s["key"] == c.key.as_str()) {
                        agree(&c.kind, &c.key, &c.mine);
                    } else {
                        problems.push(format!("{}: changed in the meantime, please check again", c.key));
                    }
                }
            }
            Err(e) => refused = Some(e),
        }
    }
    // also after an error, the entries from the account are applied by then
    state.agreed = agreed.into_iter().collect();
    project::write_json("account.json", &state)?;
    problems.extend(refused);
    Ok(problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes_of_one_project_share_a_key() {
        for url in ["git@GitLab.com:team/x.git", "ssh://git@gitlab.com/team/x.git", "https://user:pw@gitlab.com/team/x/", "gitlab.com:team/x"] {
            assert_eq!(project_key(url).as_deref(), Some("gitlab.com/team/x"), "{url}");
        }
        for url in ["/Users/a/x", "../x", "file:///x/y", "C:\\x\\y", "C:/x/y", ""] {
            assert_eq!(project_key(url), None, "{url}");
        }
    }

    #[test]
    fn secrets_are_found_in_every_field() {
        assert!(secret_in(&json!({"url": "https://x", "headers": {"Authorization": "Bearer abc"}})).is_some());
        assert!(secret_in(&json!({"command": "npx", "args": ["--key", "sk_live_51Habcdefghijk123"]})).is_some());
        assert!(secret_in(&json!({"url": "https://x/?t=${A}&u=abcdefghij0123456789"})).is_some());
        assert_eq!(secret_in(&json!({"command": "npx", "args": ["-y", "@scope/some-long-package-name@1.2.3"], "env": {"API_KEY": "${MY_LONG_VARIABLE_NAME_2}"}})), None);
    }

    #[test]
    fn compare_knows_who_changed_what() {
        let id = |key: &str| ("mcp_profile".to_string(), key.to_string());
        let map = |list: &[(&str, i32)]| list.iter().map(|(k, v)| (id(k), json!(v))).collect::<BTreeMap<_, _>>();
        let item = |key: &str, value: Value| Item { kind: "mcp_profile".into(), key: key.into(), value, version: 7, updated_by: "B".into() };
        let agreed = map(&[("same", 1), ("mine", 1), ("theirs", 1), ("both", 1), ("i-deleted", 1), ("they-deleted", 1)]);
        let mine = map(&[("same", 1), ("mine", 2), ("theirs", 1), ("both", 2), ("they-deleted", 1), ("new-here", 1), ("elsewhere", 1)]);
        let items = [
            item("same", json!(1)), item("mine", json!(1)), item("theirs", json!(2)), item("both", json!(3)), item("i-deleted", json!(1)),
            item("they-deleted", Value::Null), item("new-there", json!(1)), item("deleted-long-ago", Value::Null),
        ];
        let list = compare(&mine, &items, &agreed, |i| i.1 != "elsewhere");
        let got: Vec<_> = list.iter().map(|c| (c.key.as_str(), c.way, c.version)).collect();
        assert_eq!(got, [
            ("both", "conflict", 7), ("i-deleted", "push", 7), ("mine", "push", 7), ("new-here", "push", 0),
            ("new-there", "pull", 7), ("theirs", "pull", 7), ("they-deleted", "pull", 7),
        ]);
    }
}
