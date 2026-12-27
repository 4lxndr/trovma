//! Shares profiles, MCP connections and assignments with an account on the website.
//! Secrets and private keys never leave this computer, and nothing from the account is applied unseen:
//! an MCP server is a program that would run here.
use crate::project::{self, Res, check_name, err, git};
use crate::{connections, git as profiles, groups, secrets};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::env;

/// Order in which entries are saved, so what an entry refers to is there already. Deleted in reverse.
const KINDS: [&str; 5] = ["git_profile", "mcp_server", "mcp_profile", "assignment", "repo"];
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
    /// Groups in the account that have no folder here yet, with their repos.
    pub groups: BTreeMap<String, Vec<String>>,
}

/// What the user decided for a change they saw.
#[derive(Deserialize)]
pub struct Pick {
    pub kind: String,
    pub key: String,
    pub version: u64,
    /// true: the account's entry wins
    pub theirs: bool,
    /// For a Git profile that is new here. Empty means Git's default.
    pub ssh_key: Option<String>,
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

/// Returns the code to compare with the browser, and the address in case the browser does not open.
pub fn connect() -> Res<(String, String)> {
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
    let _ = project::command(program).args(args).spawn();
    Ok((code.into(), url))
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
pub fn project_key(url: &str) -> Option<String> {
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

struct Local {
    entries: BTreeMap<Id, Value>,
    /// Cannot be compared, so neither side is touched.
    skipped: BTreeMap<Id, String>,
    clones: BTreeMap<String, Vec<PathBuf>>,
    /// Names of the groups with a folder here.
    groups: BTreeSet<String>,
}

fn local() -> Res<Local> {
    let mut entries = BTreeMap::new();
    let mut skipped = BTreeMap::new();
    let id = |kind: &str, key: &str| (kind.to_string(), key.to_string());
    for p in profiles::profiles()? {
        let key = Path::new(&p.ssh_key).file_name().map_or(String::new(), |f| format!("~/.ssh/{}", f.to_string_lossy()));
        entries.insert(id(KINDS[0], &p.name), json!({"user": p.user, "email": p.email, "ssh_key": key}));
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
    let groups = groups::groups()?;
    for (key, url) in groups.iter().flat_map(groups::entries) {
        entries.insert(id(KINDS[4], &key), json!({"url": url}));
    }
    Ok(Local { entries, skipped, clones, groups: groups.into_iter().map(|g| g.name).collect() })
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

/// One computer may use ssh and another https for the same repo, that is no change.
fn same_form(mine: &mut BTreeMap<Id, Value>, items: &[Item], agreed: &BTreeMap<Id, Value>) {
    for (id, value) in mine.iter_mut().filter(|(id, _)| id.0 == KINDS[4]) {
        let item = items.iter().find(|i| i.kind == id.0 && i.key == id.1).map(|i| &i.value);
        let same = |other: &&Value| groups::same_repo(value["url"].as_str().unwrap_or_default(), other["url"].as_str().unwrap_or_default());
        if let Some(other) = item.into_iter().chain(agreed.get(id)).find(same) {
            *value = other.clone();
        }
    }
}

/// Every computer has its own key for a profile. The account only keeps a file name as a suggestion, another one is no change.
fn same_key(mine: &mut BTreeMap<Id, Value>, items: &[Item], agreed: &mut BTreeMap<Id, Value>) {
    for (id, value) in mine.iter_mut().filter(|(id, _)| id.0 == KINDS[0]) {
        if let Some(before) = agreed.get(id) {
            value["ssh_key"] = before["ssh_key"].clone();
        }
    }
    for i in items.iter().filter(|i| i.kind == KINDS[0] && !i.value.is_null()) {
        let id = (i.kind.clone(), i.key.clone());
        for value in [mine.get_mut(&id), agreed.get_mut(&id)].into_iter().flatten() {
            value["ssh_key"] = i.value["ssh_key"].clone();
        }
    }
}

fn items() -> Res<Vec<Item>> {
    serde_json::from_value(signed("items", None)?["items"].take()).map_err(err)
}

fn fetch() -> Res<(State, Local, Vec<Item>, Vec<Change>)> {
    let items = items()?;
    let (state, mut local) = (state()?, local()?);
    let mut agreed = state.agreed.iter().cloned().collect();
    same_form(&mut local.entries, &items, &agreed);
    same_key(&mut local.entries, &items, &mut agreed);
    let here = |id: &Id| {
        !local.skipped.contains_key(id)
            && (id.0 != KINDS[3] || local.clones.contains_key(&id.1))
            && (id.0 != KINDS[4] || id.1.split_once('/').is_some_and(|(group, _)| local.groups.contains(group)))
    };
    let list = compare(&local.entries, &items, &agreed, here);
    Ok((state, local, items, list))
}

pub fn changes() -> Res<Changes> {
    let (_, local, items, list) = fetch()?;
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for i in items.iter().filter(|i| i.kind == KINDS[4] && !i.value.is_null()) {
        if let Some((group, folder)) = i.key.split_once('/').filter(|(group, _)| !local.groups.contains(*group)) {
            groups.entry(group.into()).or_default().push(folder.into());
        }
    }
    Ok(Changes { list, skipped: local.skipped.into_iter().map(|((_, key), why)| (key, why)).collect(), groups })
}

// ---------- apply ----------

fn names(value: &Value) -> Res<Vec<String>> {
    let list: Vec<String> = serde_json::from_value(value.clone()).map_err(err)?;
    list.iter().try_for_each(|n| check_name(n))?;
    Ok(list)
}

/// Checks what the server sent like foreign input. `ssh_key` is for a Git profile that is new here.
fn apply(kind: &str, key: &str, v: &Value, ssh_key: Option<&str>, clones: &BTreeMap<String, Vec<PathBuf>>) -> Res<()> {
    let text = |field: &str| v[field].as_str().map(String::from).ok_or_else(|| format!("“{field}” is missing"));
    let gone = v.is_null();
    match kind {
        "git_profile" if gone => profiles::delete_profile(key),
        "git_profile" => {
            let here = profiles::profiles()?.into_iter().find(|p| p.name == key).map(|p| p.ssh_key);
            let ssh_key = here.or(ssh_key.map(String::from)).ok_or("Please choose an SSH key for this computer")?;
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
        "repo" if gone => groups::set(key, None),
        "repo" => groups::set(key, Some(&text("url")?)),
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
        let ssh_key = picks.iter().find(|p| p.kind == c.kind && p.key == c.key).and_then(|p| p.ssh_key.as_deref());
        match apply(&c.kind, &c.key, &c.theirs, ssh_key, &local.clones) {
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
                        if let (true, Some(url)) = (c.kind == KINDS[4], c.mine["url"].as_str()) {
                            groups::set(&c.key, Some(url)).unwrap_or_else(|e| problems.push(format!("{}: {e}", c.key)));
                        }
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

// ---------- groups ----------

/// Sends what the user just changed in a group, and the profiles of repos the account does not know yet.
pub fn share(group: &str) -> Res<Vec<String>> {
    let mut problems = vec![];
    if status()?.login.is_some() {
        let (_, local, _, list) = fetch()?;
        let ours = |id: &str| id.split_once('/').is_some_and(|(name, _)| name == group);
        let repos: BTreeSet<String> = local.entries.iter()
            .filter(|(id, _)| id.0 == KINDS[4] && ours(&id.1))
            .filter_map(|(_, v)| project_key(v["url"].as_str()?))
            .collect();
        let picks: Vec<Pick> = list.into_iter()
            .filter(|c| c.way == "push")
            .filter(|c| (c.kind == KINDS[4] && ours(&c.key)) || (c.kind == KINDS[3] && c.theirs.is_null() && repos.contains(&c.key)))
            .map(|c| Pick { kind: c.kind, key: c.key, version: c.version, theirs: false, ssh_key: None })
            .collect();
        if !picks.is_empty() {
            problems = sync(picks)?;
        }
    }
    // an empty group has to stay until the account knows that its repos left
    if problems.is_empty() {
        groups::drop_empty()?;
    }
    Ok(problems)
}

/// Clones repos of a group side by side and gives them the profiles they have on the other computers.
/// `path` is the folder of a group that is new here. Returns what did not work.
pub fn get(group: &str, path: Option<&Path>, folders: &[String]) -> Res<Vec<String>> {
    let connected = status()?.login.is_some();
    let items = if connected { items()? } else { vec![] };
    let item = |kind: &str, key: &str| items.iter().find(|i| i.kind == kind && i.key == key && !i.value.is_null()).map(|i| &i.value);
    let path = groups::place(group, path)?;
    let known = groups::groups()?.into_iter().find(|g| g.name == group).map(|g| g.repos).unwrap_or_default();

    let clone = |folder: &String| -> Res<(PathBuf, String)> {
        groups::check_folder(folder)?;
        let url = item(KINDS[4], &groups::key(group, folder)).and_then(|v| v["url"].as_str()).or(known.get(folder).map(String::as_str));
        let url = url.and_then(groups::shareable).ok_or("The group has no address for it")?;
        let dir = path.join(folder);
        if dir.join(".git").exists() {
            let same = groups::origin(&dir).is_some_and(|o| groups::same_repo(&o, &url));
            return if same { Ok((project::root_of(&dir)?, url)) } else { Err("Another repo is in this folder".into()) };
        }
        let assigned = project_key(&url).and_then(|key| item(KINDS[3], &key)?["git"].as_str());
        let key = match assigned {
            None => String::new(),
            Some(name) => profiles::profile(name).map_err(|e| format!("{e} on this computer. Get it under “Account” first."))?.ssh_key,
        };
        Ok((project::clone(&url, &dir, &key, false)?, url))
    };
    // Git servers reject many SSH connections at once
    let done = profiles::parallel(folders, 6, clone);

    let mut problems = vec![];
    let mut agreed: BTreeMap<Id, Value> = state()?.agreed.into_iter().collect();
    let mut finish = |folder: &str, root: &Path, url: &str| -> Res<()> {
        project::register(root)?;
        groups::add(group, &path, folder, url)?;
        let mut agree = |kind: &str, key: String, v: &Value| drop(agreed.insert((kind.into(), key), v.clone()));
        let entry = groups::key(group, folder);
        if let Some(v) = item(KINDS[4], &entry) {
            agree(KINDS[4], entry, v);
        }
        let Some(key) = project_key(url) else { return Ok(()) };
        if let Some(v) = item(KINDS[3], &key).filter(|_| assignment(root).is_null()) {
            apply(KINDS[3], &key, v, None, &BTreeMap::from([(key.clone(), vec![root.to_path_buf()])]))?;
            agree(KINDS[3], key, v);
        }
        Ok(())
    };
    for (folder, result) in folders.iter().zip(done) {
        if let Err(e) = result.and_then(|(root, url)| finish(folder, &root, &url)) {
            problems.push(format!("{folder}: {e}"));
        }
    }
    if connected {
        project::write_json("account.json", &State { agreed: agreed.into_iter().collect(), ..state()? })?;
    }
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
    fn ssh_and_https_are_no_change_but_a_moved_repo_is() {
        let id = |key: &str| ("repo".to_string(), format!("G/{key}"));
        let url = |s: &str| json!({ "url": s });
        let (ssh, https, moved) = (url("git@gitlab.com:t/x.git"), url("https://gitlab.com/t/x"), url("git@gitlab.com:t/y.git"));
        let item = |key: &str, v: &Value| Item { kind: "repo".into(), key: id(key).1, value: v.clone(), version: 1, updated_by: "B".into() };
        let mut mine = BTreeMap::from([(id("same"), https.clone()), (id("they-moved"), https.clone()), (id("i-moved"), moved.clone())]);
        let agreed = BTreeMap::from([(id("same"), ssh.clone()), (id("they-moved"), ssh.clone()), (id("i-moved"), ssh.clone())]);
        let items = [item("same", &ssh), item("they-moved", &moved), item("i-moved", &ssh)];
        same_form(&mut mine, &items, &agreed);
        let got: Vec<_> = compare(&mine, &items, &agreed, |_| true).into_iter().map(|c| (c.key, c.way)).collect();
        assert_eq!(got, [("G/i-moved".into(), "push"), ("G/they-moved".into(), "pull")]);
    }

    #[test]
    fn another_key_is_no_change_but_another_email_is() {
        let id = |key: &str| ("git_profile".to_string(), key.to_string());
        let profile = |email: &str, key: &str| json!({"user": "S", "email": email, "ssh_key": key});
        let item = |key: &str, value: Value| Item { kind: "git_profile".into(), key: key.into(), value, version: 1, updated_by: "B".into() };
        let names = ["same", "i-changed", "they-changed", "they-deleted"];
        let mut agreed: BTreeMap<Id, Value> = names.iter().chain(&["i-deleted"]).map(|n| (id(n), profile("a@x", "old"))).collect();
        let mut mine: BTreeMap<Id, Value> = names.iter().map(|n| (id(n), profile("a@x", "mine"))).collect();
        mine.insert(id("i-changed"), profile("b@x", "mine"));
        mine.insert(id("new-here"), profile("a@x", "mine"));
        let items = [
            item("same", profile("a@x", "theirs")), item("i-changed", profile("a@x", "theirs")), item("they-changed", profile("b@x", "theirs")),
            item("they-deleted", Value::Null), item("i-deleted", profile("a@x", "theirs")),
        ];
        same_key(&mut mine, &items, &mut agreed);
        let list = compare(&mine, &items, &agreed, |_| true);
        let got: Vec<_> = list.iter().map(|c| (c.key.as_str(), c.way, c.mine["ssh_key"].as_str())).collect();
        assert_eq!(got, [
            ("i-changed", "push", Some("theirs")), ("i-deleted", "push", None), ("new-here", "push", Some("mine")),
            ("they-changed", "pull", Some("theirs")), ("they-deleted", "pull", Some("old")),
        ]);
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
