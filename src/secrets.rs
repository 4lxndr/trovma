use crate::project::{self, Res};
use keyring::{Entry, Error};
use serde::Serialize;
use std::{env, path::Path};

#[derive(Serialize)]
pub struct Credential {
    pub name: String,
    pub required: bool,
    /// "keychain", "env" or "missing"
    pub source: &'static str,
}

fn service(id: &str) -> String {
    format!("trovma:{id}")
}

fn entry(id: &str, name: &str) -> Res<Entry> {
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
    Ok(project::variables(root)?
        .into_iter()
        .map(|(name, required)| {
            let source = if id.as_deref().is_some_and(|id| exists(id, &name)) {
                "keychain"
            } else if env::var_os(&name).is_some() {
                "env"
            } else {
                "missing"
            };
            Credential { name, required, source }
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

/// Values for the variables this project uses.
pub fn values(root: &Path) -> Res<Vec<(String, String)>> {
    let Some(id) = project::id(root) else { return Ok(vec![]) };
    let mut out = vec![];
    for name in project::variables(root)?.into_keys() {
        match entry(&id, &name)?.get_password() {
            Ok(value) => out.push((name, value)),
            Err(Error::NoEntry) => {}
            Err(e) => return Err(format!("{name}: {e}")),
        }
    }
    Ok(out)
}
