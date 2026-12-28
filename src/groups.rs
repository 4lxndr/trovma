//! Repos that lie side by side in one folder and belong together. The account knows the list,
//! so another computer can get what is missing there.
use crate::account::project_key;
use crate::project::{self, Res, git};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Group {
    pub name: String,
    pub path: PathBuf,
    /// Folder name and address. The folder can be missing on this computer.
    pub repos: BTreeMap<String, String>,
}

pub fn groups() -> Res<Vec<Group>> {
    let mut list: Vec<Group> = project::read_json("groups.json")?;
    list.iter_mut().for_each(|g| g.path = project::slashes(std::mem::take(&mut g.path)));
    Ok(list)
}

fn write(list: &[Group]) -> Res<()> {
    project::write_json("groups.json", &list)
}

/// The address as other computers may see it: without password, and nothing that only works here.
pub fn shareable(url: &str) -> Option<String> {
    let key = project_key(url)?;
    if key.starts_with('-') || url.starts_with('-') || url.contains(|c: char| c.is_whitespace() || c.is_control()) {
        return None;
    }
    match url.split_once("://") {
        Some(("https", rest)) => {
            let (host, path) = rest.split_once('/')?;
            Some(format!("https://{}/{path}", host.rsplit('@').next()?))
        }
        Some(("ssh", rest)) => {
            let (host, path) = rest.split_once('/')?;
            let (user, host) = host.rsplit_once('@').unwrap_or(("git", host));
            Some(format!("ssh://{}@{host}/{path}", user.split(':').next()?))
        }
        Some(_) => None,
        None => Some(url.into()),
    }
}

pub fn same_repo(a: &str, b: &str) -> bool {
    project_key(a).is_some_and(|key| project_key(b) == Some(key))
}

/// Address of the repo in exactly this folder, not of one around it.
pub fn origin(dir: &Path) -> Option<String> {
    git(dir, &["remote", "get-url", "origin"]).ok().filter(|_| dir.join(".git").exists())
}

/// A name from the account becomes a folder here.
pub fn check_folder(folder: &str) -> Res<()> {
    let bad = folder.is_empty() || folder.starts_with('.') || folder.contains(|c: char| "/\\:".contains(c) || c.is_control());
    if bad { Err(format!("“{folder}” cannot be the folder of a repo")) } else { Ok(()) }
}

fn check(folder: &str, url: &str) -> Res<()> {
    check_folder(folder)?;
    if shareable(url).as_deref() == Some(url) { Ok(()) } else { Err(format!("{folder}: other computers cannot use the address")) }
}

/// Account entries are named `group/folder`.
pub fn key(name: &str, folder: &str) -> String {
    format!("{name}/{folder}")
}

/// What the account should know. An address changed in the terminal counts too.
pub fn entries(group: &Group) -> BTreeMap<String, String> {
    let now = |folder: &str, url: &String| origin(&group.path.join(folder)).and_then(|o| shareable(&o)).unwrap_or(url.clone());
    group.repos.iter().map(|(folder, url)| (key(&group.name, folder), now(folder, url))).collect()
}

/// Creates the group of this folder or replaces its list of repos.
pub fn save(path: &Path, name: &str, folders: &[String]) -> Res<()> {
    let mut list = groups()?;
    save_in(&mut list, &project::real(path)?, name.trim(), folders)?;
    write(&list)
}

fn save_in(list: &mut Vec<Group>, path: &Path, name: &str, folders: &[String]) -> Res<()> {
    // a group whose folder was moved finds its place again
    let at = list.iter().position(|g| g.path == path || (g.name == name && !g.path.is_dir()));
    let old = at.map(|i| list[i].clone());
    let mut repos = BTreeMap::new();
    for folder in folders {
        check_folder(folder)?;
        let known = old.as_ref().and_then(|g| g.repos.get(folder)).cloned();
        let url = known.or_else(|| shareable(&origin(&path.join(folder))?));
        repos.insert(folder.clone(), url.ok_or_else(|| format!("{folder} has no address that works on other computers"))?);
    }
    match at {
        Some(i) => (list[i].path, list[i].repos) = (path.into(), repos),
        None => list.push(new(list, name, path, repos)?),
    }
    Ok(())
}

fn new(list: &[Group], name: &str, path: &Path, repos: BTreeMap<String, String>) -> Res<Group> {
    if name.is_empty() || name.chars().count() > 80 || name.contains(|c: char| c == '/' || c.is_control()) {
        return Err("The group needs a name without /".into());
    }
    if let Some(g) = list.iter().find(|g| g.name == name || g.path == path) {
        return Err(format!("{} is already the group “{}”", g.path.display(), g.name));
    }
    Ok(Group { name: name.into(), path: path.into(), repos })
}

/// The folder of a group. One that is new on this computer gets `path`.
pub fn place(name: &str, path: Option<&Path>) -> Res<PathBuf> {
    let list = groups()?;
    if let Some(g) = list.iter().find(|g| g.name == name) {
        return if g.path.is_dir() { Ok(g.path.clone()) } else { Err(format!("The folder {} does not exist", g.path.display())) };
    }
    let path = project::real(path.ok_or("Please choose a folder")?)?;
    new(&list, name, &path, BTreeMap::new())?;
    Ok(path)
}

/// Remembers a repo that is in its folder now.
pub fn add(name: &str, path: &Path, folder: &str, url: &str) -> Res<()> {
    check(folder, url)?;
    let mut list = groups()?;
    let i = match list.iter().position(|g| g.name == name) {
        Some(i) => i,
        None => {
            list.push(new(&list, name, path, BTreeMap::new())?);
            list.len() - 1
        }
    };
    list[i].repos.insert(folder.into(), url.into());
    write(&list)
}

/// Takes over what the account says about `group/folder`. Folders are never deleted. None: left the group.
pub fn set(key: &str, url: Option<&str>) -> Res<()> {
    let mut list = groups()?;
    set_in(&mut list, key, url)?;
    write(&list)
}

fn set_in(list: &mut Vec<Group>, key: &str, url: Option<&str>) -> Res<()> {
    let (name, folder) = key.split_once('/').ok_or("Invalid entry")?;
    let Some(group) = list.iter_mut().find(|g| g.name == name) else { return Ok(()) };
    let Some(url) = url else {
        group.repos.remove(folder);
        list.retain(|g| !g.repos.is_empty());
        return Ok(());
    };
    check(folder, url)?;
    let dir = group.path.join(folder);
    if dir.join(".git").exists() && !origin(&dir).is_some_and(|o| same_repo(&o, url)) {
        // a folder that only has the same name must not get a foreign address
        if !group.repos.contains_key(folder) {
            return Err("Another repo is in this folder".into());
        }
        crate::git::write_url(&dir, url)?;
    }
    group.repos.insert(folder.into(), url.into());
    Ok(())
}

pub fn drop_empty() -> Res<()> {
    let mut list = groups()?;
    list.retain(|g| !g.repos.is_empty());
    write(&list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::tests::{Tmp, repo};
    use std::fs;

    const OLD: &str = "git@gitlab.com:team/x.git";
    const NEW: &str = "git@gitlab.com:other/y.git";

    fn child(top: &Tmp, name: &str, url: &str) -> PathBuf {
        let dir = top.0.join(name);
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]).unwrap();
        git(&dir, &["remote", "add", "origin", url]).unwrap();
        dir
    }

    #[test]
    fn shared_addresses_have_no_password_and_work_elsewhere() {
        for (url, want) in [
            (OLD, Some(OLD)),
            ("https://me:token@gitlab.com/team/x.git", Some("https://gitlab.com/team/x.git")),
            ("ssh://git:pw@host.de:22/team/x", Some("ssh://git@host.de:22/team/x")),
            ("/Users/a/x", None), ("git@work:team/x", None), ("http://host.de/x/y", None), ("-oProxyCommand=a.b:x/y", None),
            ("ssh://-oProxyCommand=a.b/x", None), ("git@host.de:x/y z", None), ("ext::sh -c x.y/z", None),
        ] {
            assert_eq!(shareable(url).as_deref(), want, "{url}");
        }
        for folder in ["", "..", ".ssh", "a/b", "a\\b", "C:x"] {
            assert!(check_folder(folder).is_err(), "{folder}");
        }
    }

    #[test]
    fn a_group_keeps_missing_repos_and_follows_a_new_address() {
        let top = repo(); // a repo itself: folders without one must not take its address
        git(&top.0, &["remote", "add", "origin", "git@gitlab.com:team/around.git"]).unwrap();
        child(&top, "_x", OLD);
        fs::create_dir(top.0.join("plain")).unwrap();
        let mut list = vec![];
        assert!(save_in(&mut list, &top.0, "G", &["plain".into()]).is_err());
        save_in(&mut list, &top.0, "G", &["_x".into()]).unwrap();
        set_in(&mut list, "G/gone", Some(NEW)).unwrap();
        save_in(&mut list, &top.0, "G", &["_x".into(), "gone".into()]).unwrap();
        assert_eq!(entries(&list[0]), BTreeMap::from([("G/_x".into(), OLD.into()), ("G/gone".into(), NEW.into())]));
        git(&top.0.join("_x"), &["remote", "set-url", "origin", NEW]).unwrap();
        assert_eq!(entries(&list[0])["G/_x"], NEW);
        assert!(new(&list, "G", Path::new("/other"), BTreeMap::new()).is_err());
        assert!(new(&list, "a/b", Path::new("/other"), BTreeMap::new()).is_err());
    }

    #[test]
    fn the_account_moves_members_only_and_deletes_no_folder() {
        let top = repo();
        let (member, stranger) = (child(&top, "member", OLD), child(&top, "stranger", OLD));
        let mut list = vec![];
        save_in(&mut list, &top.0, "G", &["member".into()]).unwrap();
        set_in(&mut list, "G/member", Some(NEW)).unwrap();
        assert_eq!(origin(&member).as_deref(), Some(NEW));
        assert!(set_in(&mut list, "G/stranger", Some(NEW)).is_err());
        assert_eq!(origin(&stranger).as_deref(), Some(OLD));
        // the same repo over https keeps the form this computer uses
        set_in(&mut list, "G/member", Some("https://gitlab.com/other/y")).unwrap();
        assert_eq!(origin(&member).as_deref(), Some(NEW));
        assert!(set_in(&mut list, "G/../x", Some(NEW)).is_err());
        set_in(&mut list, "G/member", None).unwrap();
        assert!(list.is_empty() && member.is_dir());
    }
}
