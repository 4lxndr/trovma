use crate::connections;
use crate::project::{self, PROTOCOLS, Res, err, git};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

// ---------- profiles ----------

#[derive(Serialize, Deserialize, Clone)]
pub struct Profile {
    pub name: String,
    pub user: String,
    pub email: String,
    /// Empty means Git's default.
    pub ssh_key: String,
}

pub fn profiles() -> Res<Vec<Profile>> {
    project::read_json("profiles.json")
}

pub fn profile(name: &str) -> Res<Profile> {
    profiles()?.into_iter().find(|p| p.name == name).ok_or_else(|| format!("Profile “{name}” does not exist"))
}

/// Also updates every project that uses the profile.
pub fn save_profile(profile: Profile) -> Res<()> {
    if [&profile.name, &profile.user].iter().any(|s| s.trim().is_empty()) || !profile.email.contains('@') {
        return Err("Name, Git name and a valid email are required".into());
    }
    let mut list = profiles()?;
    match list.iter_mut().find(|p| p.name == profile.name) {
        Some(old) => *old = profile.clone(),
        None => list.push(profile.clone()),
    }
    for root in project::projects()? {
        if config(&root, "trovma.profile").as_deref() == Some(&profile.name) {
            apply(&root, &profile)?;
        }
    }
    project::write_json("profiles.json", &list)
}

/// Projects keep the identity they have.
pub fn delete_profile(name: &str) -> Res<()> {
    let mut list = profiles()?;
    list.retain(|p| p.name != name);
    project::write_json("profiles.json", &list)
}

pub fn apply(root: &Path, p: &Profile) -> Res<()> {
    if p.ssh_key.is_empty() {
        for key in ["core.sshCommand", "trovma.sshkey"] {
            if config(root, key).is_some() {
                git(root, &["config", "--local", "--unset-all", key])?;
            }
        }
    } else {
        project::set_ssh_key(root, &p.ssh_key)?;
    }
    for (key, value) in [("user.name", &p.user), ("user.email", &p.email), ("trovma.profile", &p.name)] {
        git(root, &["config", "--local", key, value])?;
    }
    Ok(())
}

/// A key chosen by hand detaches the project from its profile.
pub fn set_key(root: &Path, key: &str) -> Res<()> {
    project::set_ssh_key(root, key)?;
    detach(root)
}

/// The project keeps key, name and email.
pub fn detach(root: &Path) -> Res<()> {
    if config(root, "trovma.profile").is_some() {
        git(root, &["config", "--local", "--unset-all", "trovma.profile"])?;
    }
    Ok(())
}

fn config(root: &Path, key: &str) -> Option<String> {
    git(root, &["config", "--local", key]).ok()
}

// ---------- everyday git ----------

#[derive(Serialize, Default, Debug, PartialEq)]
pub struct State {
    pub branch: String,
    pub changed: usize,
    pub upstream: bool,
    pub ahead: u32,
    pub behind: u32,
    pub email: String,
    /// The email comes from the global Git config, not from this repo.
    pub email_global: bool,
    pub profile: Option<String>,
    pub mcp_profile: Option<String>,
}

pub fn state(root: &Path) -> Res<State> {
    let mut s = parse_state(&git(root, &["status", "--porcelain=v2", "--branch"])?);
    s.email = git(root, &["config", "user.email"]).unwrap_or_default();
    s.email_global = !s.email.is_empty() && config(root, "user.email").is_none();
    s.profile = config(root, "trovma.profile");
    s.mcp_profile = config(root, connections::PROFILE);
    Ok(s)
}

/// States of many projects, a few at a time.
pub fn states(roots: Vec<PathBuf>) -> Vec<(PathBuf, Res<State>)> {
    let workers = thread::available_parallelism().map_or(4, |n| n.get());
    let states = parallel(&roots, workers, |root| state(root));
    roots.into_iter().zip(states).collect()
}

/// Results in the order of the items.
pub fn parallel<T: Sync, R: Send>(items: &[T], workers: usize, run: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let mut done: Vec<(usize, R)> = thread::scope(|scope| {
        let work = || {
            let mut mine = vec![];
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(i) else { return mine };
                mine.push((i, run(item)));
            }
        };
        let threads: Vec<_> = (0..workers.min(items.len())).map(|_| scope.spawn(work)).collect();
        threads.into_iter().flat_map(|t| t.join().unwrap()).collect()
    });
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, r)| r).collect()
}

fn parse_state(text: &str) -> State {
    let mut s = State::default();
    for line in text.lines() {
        if let Some(branch) = line.strip_prefix("# branch.head ") {
            s.branch = branch.into();
        } else if let Some(ab) = line.strip_prefix("# branch.ab ") {
            s.upstream = true;
            let mut n = ab.split(' ').map(|x| x[1..].parse().unwrap_or(0));
            (s.ahead, s.behind) = (n.next().unwrap_or(0), n.next().unwrap_or(0));
        } else if !line.starts_with('#') {
            s.changed += 1;
        }
    }
    s
}

/// `op` is fetch, pull or push. Never asks for input, never merges, never forces.
pub fn network(root: &Path, op: &str) -> Res<()> {
    let args: &[&str] = match op {
        "fetch" => &["fetch"],
        "pull" => &["pull", "--ff-only"],
        "push" if state(root)?.upstream => &["push"],
        "push" => &["push", "-u", "origin", "HEAD"],
        _ => return Err(format!("Unknown: {op}")),
    };
    remote(root, args)
}

/// Checks the new address first, a typo would reach every computer of a group.
pub fn set_url(root: &Path, url: &str) -> Res<()> {
    if url.is_empty() || url.starts_with('-') {
        return Err("Please enter an address".into());
    }
    remote(root, &["ls-remote", "--", url, "HEAD"]).map_err(|e| format!("Not changed, the address does not answer: {e}"))?;
    write_url(root, url)
}

pub fn write_url(root: &Path, url: &str) -> Res<()> {
    let op = if config(root, "remote.origin.url").is_some() { "set-url" } else { "add" };
    git(root, &["remote", op, "origin", url]).map(drop)
}

fn remote(root: &Path, args: &[&str]) -> Res<()> {
    let ssh = git(root, &["config", "core.sshCommand"]).unwrap_or("ssh".into());
    let out = project::command("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_ALLOW_PROTOCOL", PROTOCOLS)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", format!("{ssh} -o BatchMode=yes"))
        .output()
        .map_err(err)?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().into()) }
}

// ---------- commit the AI setup ----------

pub const AI_PATHS: [&str; 8] = [
    ".mcp.json",
    ".claude/skills",
    ".claude/settings.json",
    ".agents/skills",
    ".codex/config.toml",
    ".cursor/mcp.json",
    "CLAUDE.md",
    "AGENTS.md",
];

#[derive(Serialize, Debug, PartialEq)]
pub struct Change {
    pub file: String,
    pub new: bool,
}

pub fn ai_changes(root: &Path) -> Res<Vec<Change>> {
    let mut args = vec!["status", "--porcelain", "-z", "-uall", "--no-renames", "--"];
    args.extend(AI_PATHS);
    Ok(git(root, &args)?
        .split('\0')
        .filter(|e| e.len() > 3)
        .map(|e| Change { file: e[3..].into(), new: e.starts_with("??") })
        .collect())
}

/// Commits only the AI setup and leaves other changes, staged or not, alone.
pub fn commit_ai(root: &Path, message: &str) -> Res<()> {
    if message.trim().is_empty() {
        return Err("Please enter a message".into());
    }
    let leaks: Vec<String> = project::servers(root)?.into_iter().flat_map(|s| s.plaintext).collect();
    if !leaks.is_empty() {
        return Err(format!("Not committed: {} is in plain text in .mcp.json", leaks.join(", ")));
    }
    let changes = ai_changes(root)?;
    if changes.is_empty() {
        return Err("Nothing changed in the AI setup".into());
    }
    let literal = |c: &Change| format!(":(top,literal){}", c.file);
    let new: Vec<String> = changes.iter().filter(|c| c.new).map(literal).collect();
    if !new.is_empty() {
        let mut args = vec!["add", "--"];
        args.extend(new.iter().map(String::as_str));
        git(root, &args)?;
    }
    let all: Vec<String> = changes.iter().map(literal).collect();
    let mut args = vec!["commit", "-q", "-m", message, "--"];
    args.extend(all.iter().map(String::as_str));
    git(root, &args).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::tests::repo;
    use std::fs;

    fn identity(root: &Path) {
        let p = Profile { name: "T".into(), user: "t".into(), email: "t@example.invalid".into(), ssh_key: "".into() };
        apply(root, &p).unwrap();
    }

    #[test]
    fn state_counts_changes_and_distance() {
        let s = parse_state("# branch.oid x\n# branch.head main\n# branch.upstream o/main\n# branch.ab +2 -3\n1 .M a\n? b");
        let want = State { branch: "main".into(), changed: 2, upstream: true, ahead: 2, behind: 3, ..State::default() };
        assert_eq!(s, want);
    }

    #[test]
    fn profile_replaces_key_and_identity() {
        let r = repo();
        let key = r.0.join("k");
        fs::write(&key, "").unwrap();
        set_key(&r.0, key.to_str().unwrap()).unwrap();
        identity(&r.0);
        assert_eq!(project::ssh_key(&r.0), None);
        let s = state(&r.0).unwrap();
        assert_eq!((s.email.as_str(), s.email_global, s.profile.as_deref()), ("t@example.invalid", false, Some("T")));
        set_key(&r.0, key.to_str().unwrap()).unwrap();
        assert_eq!(state(&r.0).unwrap().profile, None);
    }

    #[test]
    fn commit_takes_only_the_ai_setup() {
        let r = repo();
        identity(&r.0);
        fs::write(r.0.join("CLAUDE.md"), "a").unwrap();
        project::save_skill(&r.0, "old", "x", true).unwrap();
        commit_ai(&r.0, "one").unwrap();
        // staged deletion, new file and an unrelated staged file at once
        git(&r.0, &["rm", "-rq", ".claude/skills/old"]).unwrap();
        project::save_skill(&r.0, "new", "x", true).unwrap();
        fs::write(r.0.join("code.txt"), "x").unwrap();
        git(&r.0, &["add", "code.txt"]).unwrap();
        commit_ai(&r.0, "two").unwrap();
        assert_eq!(git(&r.0, &["ls-tree", "-r", "--name-only", "HEAD"]).unwrap(), ".claude/skills/new/SKILL.md\nCLAUDE.md");
        assert_eq!(git(&r.0, &["status", "--porcelain"]).unwrap(), "A  code.txt");
        assert!(commit_ai(&r.0, "three").is_err());
    }

    #[test]
    fn commit_refuses_plaintext_tokens() {
        let r = repo();
        identity(&r.0);
        let config = serde_json::json!({"command": "x", "env": {"API_KEY": "secret"}});
        project::save_server(&r.0, "s", config, true).unwrap();
        assert!(commit_ai(&r.0, "x").unwrap_err().contains("API_KEY"));
    }

    #[test]
    fn push_and_pull_between_clones() {
        let (origin, a) = (repo(), repo());
        git(&origin.0, &["config", "receive.denyCurrentBranch", "ignore"]).unwrap();
        identity(&a.0);
        git(&a.0, &["remote", "add", "origin", &format!("file://{}", origin.0.display())]).unwrap();
        fs::write(a.0.join("CLAUDE.md"), "a").unwrap();
        commit_ai(&a.0, "x").unwrap();
        assert!(!state(&a.0).unwrap().upstream);
        network(&a.0, "push").unwrap();
        network(&a.0, "pull").unwrap();
        let s = state(&a.0).unwrap();
        assert!(s.upstream && s.ahead == 0 && s.behind == 0);
        let url = || git(&a.0, &["remote", "get-url", "origin"]).unwrap();
        let (old, moved) = (url(), repo());
        assert!(set_url(&a.0, "file:///does/not/exist").is_err());
        assert_eq!(url(), old);
        let new = format!("file://{}", moved.0.display());
        set_url(&a.0, &new).unwrap();
        assert_eq!(url(), new);
    }
}
