//! Translates `.mcp.json` and `.claude/skills` for Codex and Cursor.
use crate::project::{self, Res, err, expand, inside, map_strings};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::fs;
use std::path::Path;
use toml_edit::{Array, DocumentMut, Item, Table, value};

const CODEX: &str = ".codex/config.toml";
const CURSOR: &str = ".cursor/mcp.json";

#[derive(Serialize)]
pub struct Tool {
    pub key: &'static str,
    pub label: &'static str,
    /// "off", "stale", "ok" or "error"
    pub state: &'static str,
    pub notes: Vec<String>,
}

/// File text the tool should have, plus what could not be translated.
type Plan = (String, Vec<String>);

pub fn status(root: &Path) -> Vec<Tool> {
    [("codex", "Codex", CODEX), ("cursor", "Cursor", CURSOR)]
        .map(|(key, label, file)| {
            let (state, notes) = state(root, key, file).unwrap_or_else(|e| ("error", vec![e]));
            Tool { key, label, state, notes }
        })
        .into()
}

fn state(root: &Path, key: &str, file: &str) -> Res<(&'static str, Vec<String>)> {
    let current = project::read_file(root, file)?;
    let on = current.is_some() || (key == "codex" && root.join(".agents/skills").exists());
    let (wanted, notes) = plan(root, key, current.as_deref())?;
    let same = current.as_deref().unwrap_or_default() == wanted && (key != "codex" || missing_links(root)?.is_empty());
    Ok((if !on { "off" } else if same { "ok" } else { "stale" }, notes))
}

pub fn apply(root: &Path, key: &str) -> Res<Vec<String>> {
    let file = match key {
        "codex" => CODEX,
        "cursor" => CURSOR,
        _ => return Err(format!("Unknown tool: {key}")),
    };
    let (text, notes) = plan(root, key, project::read_file(root, file)?.as_deref())?;
    let path = inside(root, file)?;
    fs::create_dir_all(path.parent().unwrap()).map_err(err)?;
    fs::write(path, text).map_err(err)?;
    if key == "codex" {
        link_skills(root)?;
    }
    Ok(notes)
}

/// Removes a deleted server from the tools that have it.
pub fn remove_server(root: &Path, name: &str) -> Res<()> {
    if let Some(text) = project::read_file(root, CODEX)? {
        let mut doc: DocumentMut = text.parse().map_err(|e| format!("{CODEX}: {e}"))?;
        if doc.get_mut("mcp_servers").and_then(Item::as_table_like_mut).and_then(|t| t.remove(name)).is_some() {
            fs::write(inside(root, CODEX)?, doc.to_string()).map_err(err)?;
        }
    }
    if let Some(text) = project::read_file(root, CURSOR)? {
        let mut doc = cursor_doc(&text)?;
        if doc["mcpServers"].as_object_mut().and_then(|s| s.shift_remove(name)).is_some() {
            fs::write(inside(root, CURSOR)?, pretty(&doc)?).map_err(err)?;
        }
    }
    Ok(())
}

fn plan(root: &Path, key: &str, current: Option<&str>) -> Res<Plan> {
    let servers = project::servers(root)?;
    let servers = servers.iter().map(|s| (s.name.as_str(), &s.config));
    if key == "codex" { codex(servers, current) } else { cursor(servers, current) }
}

// ---------- Cursor ----------

fn pretty(doc: &Value) -> Res<String> {
    Ok(serde_json::to_string_pretty(doc).map_err(err)? + "\n")
}

fn cursor_doc(text: &str) -> Res<Value> {
    let mut doc: Map<String, Value> = serde_json::from_str(text).map_err(|e| format!("{CURSOR}: {e}"))?;
    if !doc.entry("mcpServers").or_insert(json!({})).is_object() {
        return Err(format!("{CURSOR}: “mcpServers” must be an object"));
    }
    Ok(doc.into())
}

fn cursor<'a>(servers: impl Iterator<Item = (&'a str, &'a Value)>, current: Option<&str>) -> Res<Plan> {
    let mut doc = cursor_doc(current.unwrap_or("{}"))?;
    let mut notes = vec![];
    for (name, config) in servers {
        doc["mcpServers"][name] = map_strings(config, &mut |s| {
            expand(s, |var, default| {
                Some(match default {
                    _ if var == "CLAUDE_PROJECT_DIR" => "${workspaceFolder}".into(),
                    None => format!("${{env:{var}}}"),
                    Some(d) => {
                        notes.push(format!("{name}: {var} is fixed to its default “{d}”"));
                        d.into()
                    }
                })
            })
        });
    }
    Ok((pretty(&doc)?, notes))
}

// ---------- Codex ----------

const MANAGED: [&str; 8] =
    ["command", "args", "env", "env_vars", "url", "bearer_token_env_var", "http_headers", "env_http_headers"];

fn codex<'a>(servers: impl Iterator<Item = (&'a str, &'a Value)>, current: Option<&str>) -> Res<Plan> {
    let mut doc: DocumentMut = current.unwrap_or("").parse().map_err(|e| format!("{CODEX}: {e}"))?;
    let mut notes = vec![];
    for (name, config) in servers {
        let new = match codex_server(name, config, &mut notes) {
            Ok(new) => new,
            Err(e) => {
                notes.push(format!("{name} is missing in Codex: {e}"));
                continue;
            }
        };
        let all = doc.entry("mcp_servers").or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            t.into()
        });
        let all = all.as_table_like_mut().ok_or_else(|| format!("{CODEX}: mcp_servers is not a table"))?;
        let entry = all.entry(name).or_insert_with(|| Table::new().into());
        let entry = entry.as_table_like_mut().ok_or_else(|| format!("{CODEX}: {name} is not a table"))?;
        // keep keys Trovma does not manage, such as enabled_tools
        for key in MANAGED {
            match new.get(key) {
                Some(item) => drop(entry.insert(key, item.clone())),
                None => drop(entry.remove(key)),
            }
        }
    }
    Ok((doc.to_string(), notes))
}

/// Codex has no `${NAME}`: it only passes variables on by name.
fn codex_server(name: &str, config: &Value, notes: &mut Vec<String>) -> Res<Table> {
    if config["type"] == "sse" || config["type"] == "ws" || config["headersHelper"].is_string() {
        return Err("Codex does not support this connection type".into());
    }
    let mut fixed = |s: &str, place: &str| -> Res<String> {
        let mut missing = None;
        let out = expand(s, |var, default| {
            match default {
                Some(d) => notes.push(format!("{name}: {var} is fixed to its default “{d}”")),
                None => missing = Some(var.to_string()),
            }
            default.map(String::from)
        });
        match missing {
            Some(var) => Err(format!("${{{var}}} does not work there in “{place}”")),
            None => Ok(out),
        }
    };
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), String::from);
    let mut t = Table::new();
    for key in ["command", "url"] {
        if let Some(s) = config[key].as_str() {
            t[key] = value(fixed(s, key)?);
        }
    }
    if let Some(args) = config["args"].as_array() {
        t["args"] = value(args.iter().map(|a| fixed(&text(a), "args")).collect::<Res<Array>>()?);
    }
    let mut env = toml_edit::InlineTable::new();
    let mut env_vars = Array::new();
    for (key, v) in config["env"].as_object().into_iter().flatten() {
        let v = text(v);
        if v == format!("${{{key}}}") {
            env_vars.push(key.as_str());
        } else {
            env.insert(key, fixed(&v, key)?.into());
        }
    }
    let (mut plain, mut from_env) = (toml_edit::InlineTable::new(), toml_edit::InlineTable::new());
    for (key, v) in config["headers"].as_object().into_iter().flatten() {
        let v = text(v);
        let bearer = v.strip_prefix("Bearer ").and_then(only_var);
        match (only_var(&v), bearer) {
            (Some(var), _) => drop(from_env.insert(key, var.into())),
            (_, Some(var)) if key.eq_ignore_ascii_case("authorization") => t["bearer_token_env_var"] = value(var),
            _ => drop(plain.insert(key, fixed(&v, key)?.into())),
        }
    }
    if !env_vars.is_empty() {
        t["env_vars"] = value(env_vars);
    }
    for (key, table) in [("env", env), ("http_headers", plain), ("env_http_headers", from_env)] {
        if !table.is_empty() {
            t[key] = value(table);
        }
    }
    Ok(t)
}

fn only_var(s: &str) -> Option<&str> {
    s.strip_prefix("${")?.strip_suffix('}').filter(|v| project::check_var(v).is_ok())
}

// ---------- skills for Codex ----------

fn missing_links(root: &Path) -> Res<Vec<String>> {
    let mut names = vec![];
    for skill in project::skills(root)? {
        if inside(root, &format!(".agents/skills/{}", skill.name)).is_err() || !root.join(".agents/skills").join(&skill.name).exists() {
            names.push(skill.name);
        }
    }
    Ok(names)
}

fn link_skills(root: &Path) -> Res<()> {
    let dir = inside(root, ".agents/skills")?;
    // links to skills that were deleted
    for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let ours = fs::read_link(entry.path()).is_ok_and(|t| t.starts_with("../../.claude/skills"));
        if ours && !entry.path().exists() {
            fs::remove_file(entry.path()).map_err(err)?;
        }
    }
    for name in missing_links(root)? {
        fs::create_dir_all(&dir).map_err(err)?;
        link(&format!("../../.claude/skills/{name}"), &dir.join(name))?;
    }
    Ok(())
}

#[cfg(unix)]
fn link(target: &str, at: &Path) -> Res<()> {
    std::os::unix::fs::symlink(target, at).map_err(err)
}

// shortcut: no links on Windows, copy the folders once Windows is supported
#[cfg(not(unix))]
fn link(_: &str, _: &Path) -> Res<()> {
    Err("Skills are not linked for Codex on this system yet".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::tests::repo;

    fn setup() -> crate::project::tests::Tmp {
        let r = repo();
        let stdio = json!({"command": "npx", "args": ["-y", "x"], "env": {"TOKEN": "${TOKEN}", "LEVEL": "${LEVEL:-info}"}});
        let http = json!({"type": "http", "url": "https://e.x/mcp", "headers": {"Authorization": "Bearer ${T}", "X-A": "${A}", "X-B": "b"}});
        let odd = json!({"command": "x", "args": ["--token=${T}"]});
        for (name, config) in [("a", stdio), ("b", http), ("c", odd)] {
            project::save_server(&r.0, name, config, true).unwrap();
        }
        project::save_skill(&r.0, "s", "x", true).unwrap();
        r
    }
    fn of(root: &Path, key: &str) -> &'static str {
        status(root).iter().find(|t| t.key == key).unwrap().state
    }

    #[test]
    fn codex_gets_names_instead_of_placeholders() {
        let r = setup();
        fs::create_dir(r.0.join(".codex")).unwrap();
        fs::write(r.0.join(CODEX), "# my comment\nmodel = \"m\"\n\n[mcp_servers.a]\ncommand = \"old\"\nenabled_tools = [\"t\"]\n").unwrap();
        assert_eq!(of(&r.0, "codex"), "stale");
        let notes = apply(&r.0, "codex").unwrap();
        assert!(notes.iter().any(|n| n.starts_with("c is missing")) && notes.iter().any(|n| n.contains("LEVEL")));
        let text = fs::read_to_string(r.0.join(CODEX)).unwrap();
        assert!(text.contains("# my comment") && !text.contains("${"), "{text}");
        let doc: DocumentMut = text.parse().unwrap();
        let (a, b) = (&doc["mcp_servers"]["a"], &doc["mcp_servers"]["b"]);
        assert_eq!(a["command"].as_str(), Some("npx"));
        assert_eq!(a["env_vars"][0].as_str(), Some("TOKEN"));
        assert_eq!(a["env"]["LEVEL"].as_str(), Some("info"));
        assert_eq!(a["enabled_tools"][0].as_str(), Some("t"));
        assert_eq!(b["bearer_token_env_var"].as_str(), Some("T"));
        assert_eq!(b["env_http_headers"]["X-A"].as_str(), Some("A"));
        assert_eq!(b["http_headers"]["X-B"].as_str(), Some("b"));
        assert!(doc["mcp_servers"].get("c").is_none());
        assert_eq!(of(&r.0, "codex"), "ok");
    }

    #[test]
    fn skill_links_follow_the_skills() {
        let r = setup();
        assert_eq!(of(&r.0, "codex"), "off");
        apply(&r.0, "codex").unwrap();
        assert!(r.0.join(".agents/skills/s/SKILL.md").is_file());
        project::save_skill(&r.0, "t", "x", true).unwrap();
        project::delete_skill(&r.0, "s").unwrap();
        assert_eq!(of(&r.0, "codex"), "stale");
        apply(&r.0, "codex").unwrap();
        assert!(r.0.join(".agents/skills/s").symlink_metadata().is_err());
        assert_eq!(of(&r.0, "codex"), "ok");
    }

    #[test]
    fn cursor_gets_its_own_syntax_and_keeps_foreign_servers() {
        let r = setup();
        fs::create_dir(r.0.join(".cursor")).unwrap();
        fs::write(r.0.join(CURSOR), r#"{"mcpServers":{"mine":{"command":"x"}}}"#).unwrap();
        apply(&r.0, "cursor").unwrap();
        let doc = cursor_doc(&fs::read_to_string(r.0.join(CURSOR)).unwrap()).unwrap();
        assert_eq!(doc["mcpServers"]["a"]["env"], json!({"TOKEN": "${env:TOKEN}", "LEVEL": "info"}));
        assert_eq!(doc["mcpServers"]["mine"]["command"], "x");
        assert_eq!(of(&r.0, "cursor"), "ok");
        remove_server(&r.0, "a").unwrap();
        assert!(!fs::read_to_string(r.0.join(CURSOR)).unwrap().contains("env:TOKEN"));
    }

    #[test]
    fn broken_target_files_stay_untouched() {
        let r = setup();
        for (key, file) in [("codex", CODEX), ("cursor", CURSOR)] {
            fs::create_dir_all(r.0.join(file).parent().unwrap()).unwrap();
            fs::write(r.0.join(file), "{ broken").unwrap();
            assert_eq!(of(&r.0, key), "error");
            assert!(apply(&r.0, key).is_err());
            assert_eq!(fs::read_to_string(r.0.join(file)).unwrap(), "{ broken");
        }
    }
}
