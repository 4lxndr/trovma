//! The library, templates and the home folder share the layout of a repo
//! (`.claude/skills`, `.mcp.json`), so the functions in `project` work on them too.
use crate::project::{self, Res, err, inside};
use crate::{git, sync};
use std::fs;
use std::path::{Path, PathBuf};

pub fn folder(name: &str) -> Res<PathBuf> {
    let dir = project::config_dir()?.join(name);
    fs::create_dir_all(&dir).map_err(err)?;
    Ok(dir)
}

pub fn root() -> Res<PathBuf> {
    folder("library")
}

/// Skips symlinks, they could lead out of the folder.
fn copy_tree(from: &Path, to: &Path) -> Res<()> {
    if from.is_file() {
        fs::create_dir_all(to.parent().unwrap()).map_err(err)?;
        return fs::copy(from, to).map(drop).map_err(err);
    }
    fs::create_dir_all(to).map_err(err)?;
    for entry in fs::read_dir(from).map_err(err)? {
        let entry = entry.map_err(err)?;
        if !entry.file_type().map_err(err)?.is_symlink() {
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

pub fn copy_skill(from: &Path, to: &Path, name: &str) -> Res<()> {
    project::check_name(name)?;
    let rel = format!(".claude/skills/{name}");
    let target = inside(to, &rel)?;
    if target.exists() {
        return Err(format!("Skill “{name}” already exists there"));
    }
    copy_tree(&inside(from, &rel)?, &target)
}

pub fn copy_server(from: &Path, to: &Path, name: &str) -> Res<()> {
    let server = project::servers(from)?.into_iter().find(|s| s.name == name);
    let server = server.ok_or_else(|| format!("MCP server “{name}” does not exist"))?;
    project::save_server(to, name, server.config, true)
}

pub fn plugins() -> Res<Vec<(String, bool)>> {
    let home = dirs::home_dir().ok_or("No home folder")?;
    let Some(text) = project::read_file(&home, ".claude/settings.json")? else { return Ok(vec![]) };
    let settings: serde_json::Value = serde_json::from_str(&text).map_err(err)?;
    let list = settings["enabledPlugins"].as_object().cloned().unwrap_or_default();
    Ok(list.into_iter().map(|(name, on)| (name, on != false)).collect())
}

// ---------- templates ----------

pub fn templates() -> Res<Vec<String>> {
    let entries = fs::read_dir(folder("templates")?).map_err(err)?;
    let mut names: Vec<String> = entries.flatten().map(|e| e.file_name().to_string_lossy().into()).collect();
    names.retain(|n| project::check_name(n).is_ok());
    names.sort();
    Ok(names)
}

pub fn save_template(root: &Path, name: &str) -> Res<()> {
    project::check_name(name)?;
    write_template(root, &folder("templates")?.join(name))
}

fn write_template(root: &Path, dir: &Path) -> Res<()> {
    if dir.exists() {
        return Err("A template with this name already exists".into());
    }
    for path in git::AI_PATHS {
        let from = inside(root, path)?;
        // links for Codex are created again by the sync
        if path != ".agents/skills" && from.exists() {
            copy_tree(&from, &dir.join(path))?;
        }
    }
    if dir.exists() { Ok(()) } else { Err("The project has no AI setup yet".into()) }
}

pub fn delete_template(name: &str) -> Res<()> {
    project::check_name(name)?;
    fs::remove_dir_all(folder("templates")?.join(name)).map_err(err)
}

/// An empty template or profile means none.
pub fn create(parent: &Path, name: &str, template: &str, profile: &str) -> Res<PathBuf> {
    project::check_name(name)?;
    let template = if template.is_empty() {
        None
    } else {
        project::check_name(template)?;
        Some(folder("templates")?.join(template))
    };
    let profile = if profile.is_empty() { None } else { Some(git::profile(profile)?) };
    let root = write_project(&parent.join(name), template.as_deref())?;
    if let Some(p) = profile {
        git::apply(&root, &p)?;
    }
    project::register(&root)?;
    Ok(root)
}

fn write_project(dir: &Path, template: Option<&Path>) -> Res<PathBuf> {
    fs::create_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    project::git(dir, &["init", "-q"])?;
    fs::write(dir.join(".gitignore"), ".env\n.env.*\n!.env.example\n.DS_Store\n").map_err(err)?;
    if let Some(template) = template {
        copy_tree(template, dir)?;
        for tool in sync::status(dir) {
            if tool.state == "stale" {
                sync::apply(dir, tool.key)?;
            }
        }
    }
    project::root_of(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::tests::repo;
    use serde_json::json;

    #[test]
    fn skills_copy_with_their_files_but_without_links() {
        let (a, b) = (repo(), repo());
        project::save_skill(&a.0, "s", "x", true).unwrap();
        fs::create_dir(a.0.join(".claude/skills/s/bin")).unwrap();
        fs::write(a.0.join(".claude/skills/s/bin/run.sh"), "y").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hosts", a.0.join(".claude/skills/s/link")).unwrap();
        copy_skill(&a.0, &b.0, "s").unwrap();
        assert!(b.0.join(".claude/skills/s/bin/run.sh").is_file());
        assert!(b.0.join(".claude/skills/s/link").symlink_metadata().is_err());
        assert!(copy_skill(&a.0, &b.0, "s").is_err());
    }

    #[test]
    fn template_carries_the_setup_to_a_new_project() {
        let (a, out) = (repo(), repo());
        project::save_skill(&a.0, "s", "x", true).unwrap();
        project::save_server(&a.0, "m", json!({"command": "npx"}), true).unwrap();
        sync::apply(&a.0, "codex").unwrap();
        fs::write(a.0.join("code.txt"), "x").unwrap();
        let template = out.0.join("template");
        write_template(&a.0, &template).unwrap();
        let root = write_project(&out.0.join("new"), Some(&template)).unwrap();
        assert_eq!(project::servers(&root).unwrap()[0].name, "m");
        assert!(!root.join("code.txt").exists());
        assert!(sync::status(&root).iter().any(|t| t.key == "codex" && t.state == "ok"));
        assert!(root.join(".agents/skills/s/SKILL.md").is_file());
        assert!(write_project(&root, None).is_err());
    }
}
