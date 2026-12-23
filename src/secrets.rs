use crate::project::{self, Res};
use keyring::{Entry, Error};
use serde::Serialize;
use std::collections::BTreeMap;
use std::{env, fs, path::Path};

#[derive(Serialize)]
pub struct Credential {
    pub name: String,
    pub required: bool,
    /// "keychain", "env" or "missing"
    pub source: &'static str,
    /// Listed in `.env.example`
    pub dotenv: bool,
}

fn service(id: &str) -> String {
    format!("trovma:{id}")
}

pub fn entry(id: &str, name: &str) -> Res<Entry> {
    Entry::new(&service(id), name).map_err(|e| e.to_string())
}

/// Checks without reading the value, so listing never opens a keychain prompt.
#[cfg(target_os = "macos")]
fn exists(id: &str, name: &str) -> bool {
    std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", &service(id), "-a", name])
        .output()
        .is_ok_and(|o| o.status.success())
}

#[cfg(not(target_os = "macos"))]
fn exists(id: &str, name: &str) -> bool {
    entry(id, name).is_ok_and(|e| e.get_password().is_ok())
}

pub fn list(root: &Path) -> Res<Vec<Credential>> {
    let id = project::id(root);
    let dotenv = env_example(root)?;
    let mut all = project::variables(root)?;
    for (name, required) in &dotenv {
        *all.entry(name.clone()).or_insert(false) |= required;
    }
    Ok(all
        .into_iter()
        .map(|(name, required)| {
            let source = if id.as_deref().is_some_and(|id| exists(id, &name)) {
                "keychain"
            } else if env::var_os(&name).is_some() {
                "env"
            } else {
                "missing"
            };
            Credential { dotenv: dotenv.contains_key(&name), name, required, source }
        })
        .collect())
}

pub fn set(root: &Path, name: &str, value: &str) -> Res<()> {
    project::check_var(name)?;
    if value.is_empty() {
        return Err("The value is empty".into());
    }
    entry(&project::ensure_id(root)?, name)?.set_password(value).map_err(|e| e.to_string())
}

pub fn delete(root: &Path, name: &str) -> Res<()> {
    let Some(id) = project::id(root) else { return Ok(()) };
    match entry(&id, name)?.delete_credential() {
        Ok(()) | Err(Error::NoEntry) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Values for the variables in `.mcp.json`.
pub fn values(root: &Path) -> Res<Vec<(String, String)>> {
    read(root, project::variables(root)?.into_keys())
}

pub fn read(root: &Path, names: impl Iterator<Item = String>) -> Res<Vec<(String, String)>> {
    let Some(id) = project::id(root) else { return Ok(vec![]) };
    let mut out = vec![];
    for name in names {
        match entry(&id, &name)?.get_password() {
            Ok(value) => out.push((name, value)),
            Err(Error::NoEntry) => {}
            Err(e) => return Err(format!("{name}: {e}")),
        }
    }
    Ok(out)
}

// ---------- .env ----------

fn env_name(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start();
    let (name, value) = line.strip_prefix("export ").unwrap_or(line).split_once('=')?;
    let name = name.trim();
    project::check_var(name).ok().map(|()| (name, value.trim()))
}

/// Names in `.env.example`; true = no example value, so it is required.
fn env_example(root: &Path) -> Res<BTreeMap<String, bool>> {
    let text = project::read_file(root, ".env.example")?.unwrap_or_default();
    Ok(text.lines().filter_map(env_name).map(|(n, v)| (n.into(), v.trim_matches(['"', '\'']).is_empty())).collect())
}

/// Writes keychain values to `.env` in clear text, so Git must ignore the file.
pub fn write_env(root: &Path) -> Res<usize> {
    if project::git(root, &["check-ignore", "-q", ".env"]).is_err() {
        return Err(".env is not in .gitignore. Add it there first.".into());
    }
    let values = read(root, env_example(root)?.into_keys())?;
    if values.is_empty() {
        return Err("The keychain has no values yet for the names in .env.example".into());
    }
    let file = project::inside(root, ".env")?;
    // a new project starts with the example, so its default values are kept
    let base = match project::read_file(root, ".env")? {
        Some(text) => text,
        None => project::read_file(root, ".env.example")?.unwrap_or_default(),
    };
    write_private(&file, &merge_env(&base, &values)?).map_err(project::err)?;
    Ok(values.len())
}

/// Other lines stay as they are.
fn merge_env(old: &str, values: &[(String, String)]) -> Res<String> {
    let mut lines: Vec<String> = old.lines().map(String::from).collect();
    for (name, value) in values {
        if value.contains(['\n', '\r']) {
            return Err(format!("{name} has several lines, which does not fit into .env"));
        }
        let new = if value.contains('\'') {
            format!("{name}=\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
        } else {
            format!("{name}='{value}'")
        };
        match lines.iter_mut().find(|l| env_name(l).is_some_and(|(n, _)| n == name)) {
            Some(line) => *line = new,
            None => lines.push(new),
        }
    }
    Ok(lines.join("\n") + "\n")
}

fn write_private(file: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(file)?.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::tests::repo;

    #[test]
    fn env_merge_replaces_and_appends() {
        let old = "# Comment\nexport A=old\nB=stays\n";
        let values = [("A", "x $y"), ("C", "it's \"ok\"")].map(|(n, v)| (n.to_string(), v.to_string()));
        assert_eq!(merge_env(old, &values).unwrap(), "# Comment\nA='x $y'\nB=stays\nC=\"it's \\\"ok\\\"\"\n");
        assert!(merge_env("", &[("A".into(), "a\nb".into())]).is_err());
    }

    #[test]
    fn env_example_names_are_listed_and_unignored_env_is_refused() {
        let r = repo();
        fs::write(r.0.join(".env.example"), "TROVMA_A=\n# x\nTROVMA_B=3000\n").unwrap();
        let list: Vec<_> = list(&r.0).unwrap().into_iter().map(|c| (c.name, c.required, c.dotenv)).collect();
        assert_eq!(list, [("TROVMA_A".to_string(), true, true), ("TROVMA_B".to_string(), false, true)]);
        assert!(write_env(&r.0).unwrap_err().contains(".gitignore"));
    }
}
