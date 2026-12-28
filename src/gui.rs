use crate::project::{self, Res, err};
use crate::{account, check, connections, git, groups, library, secrets, sync};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;
use std::{env, thread};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_updater::{Error, Update, UpdaterExt};

pub fn run() -> Res<()> {
    #[cfg(windows)]
    leave_console();
    if cfg!(unix) && !std::io::stdin().is_terminal() {
        load_shell_path();
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            overview, places, ssh_keys, create_ssh_key, public_key, pick_folder, clone, find, add, forget, create, load, set_ssh_key, set_profile,
            save_profile, delete_profile, network, commit_ai, save_skill, delete_skill, save_server, delete_server,
            copy_item, save_template, delete_template, save_file, share_rules, set_secret, delete_secret, write_env,
            sync_tool, test_server, start_tool, existing_servers, save_mcp_profile, delete_mcp_profile, choose_mcp,
            login_connection, assign, account_status, account_connect, account_poll, account_disconnect, account_changes,
            account_sync, save_group, get_repos, set_url, version, check_update, install_update
        ])
        .run(tauri::generate_context!())
        .map_err(err)
}

/// One binary is CLI and window, so Windows opens a console with the window. Close it if it is ours alone.
#[cfg(windows)]
fn leave_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        fn FreeConsole() -> i32;
        fn SetStdHandle(which: u32, handle: *mut std::ffi::c_void) -> i32;
    }
    let mut list = [0u32; 2];
    // SAFETY: the buffer has the given length, both calls have no other requirements
    unsafe {
        if GetConsoleProcessList(list.as_mut_ptr(), 2) == 1 {
            FreeConsole();
            // input, output and error still point to the closed console, and starting a program that inherits them fails
            for which in [-10i32, -11, -12] {
                SetStdHandle(which as u32, std::ptr::null_mut());
            }
        }
    }
}

/// Apps opened from Finder get a short PATH without npx, claude and friends.
fn load_shell_path() {
    let shell = env::var("SHELL").unwrap_or("/bin/sh".into());
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let out = project::command(&shell).args(["-ilc", "printf '\n%s' \"$PATH\""]).stdin(Stdio::null()).output();
        let _ = send.send(out);
    });
    // a slow shell profile must not block the window
    let Ok(Ok(out)) = receive.recv_timeout(Duration::from_secs(5)) else { return };
    if let Some(path) = String::from_utf8_lossy(&out.stdout).lines().last().filter(|p| p.contains('/')) {
        // SAFETY: the helper thread has finished and the app has not started others yet
        unsafe { env::set_var("PATH", path) };
    }
}

#[derive(Serialize)]
struct Overview {
    groups: Vec<Group>,
    projects: Vec<(PathBuf, Res<git::State>)>,
    profiles: Vec<git::Profile>,
    templates: Vec<String>,
    mcp: Connections,
}

#[derive(Serialize)]
struct Connections {
    path: PathBuf,
    servers: Vec<project::Server>,
    /// Names of servers that log in through Claude Code.
    logins: Vec<String>,
    credentials: Vec<secrets::Credential>,
    profiles: Vec<connections::Profile>,
}

#[tauri::command(async)]
fn overview() -> Res<Overview> {
    let path = connections::root()?;
    let servers = project::servers(&path)?;
    Ok(Overview {
        groups: groups_here()?,
        projects: git::states(project::projects()?),
        profiles: git::profiles()?,
        templates: library::templates()?,
        mcp: Connections {
            logins: servers.iter().filter(|s| connections::uses_login(&s.config)).map(|s| s.name.clone()).collect(),
            servers,
            credentials: secrets::list(&path)?,
            profiles: connections::profiles()?,
            path,
        },
    })
}

#[derive(Serialize)]
struct Group {
    name: String,
    path: PathBuf,
    /// Folder and project path, null if it is not here.
    repos: Vec<(String, Option<PathBuf>)>,
}

fn groups_here() -> Res<Vec<Group>> {
    let projects = project::projects()?;
    let repos = |g: &groups::Group| {
        g.repos.keys().map(|f| (f.clone(), projects.iter().find(|p| **p == g.path.join(f)).cloned())).collect()
    };
    Ok(groups::groups()?.into_iter().map(|g| Group { repos: repos(&g), name: g.name, path: g.path }).collect())
}

#[derive(Serialize)]
struct Places {
    library: PathBuf,
    home: PathBuf,
    library_skills: Vec<project::Skill>,
    library_servers: Vec<project::Server>,
    global_skills: Vec<project::Skill>,
    plugins: Vec<(String, bool)>,
}

#[tauri::command(async)]
fn places() -> Res<Places> {
    let library = library::root()?;
    let home = dirs::home_dir().ok_or("No home folder")?;
    Ok(Places {
        library_skills: project::skills(&library)?,
        library_servers: project::servers(&library)?,
        global_skills: project::skills(&home)?,
        plugins: library::plugins()?,
        library,
        home,
    })
}

#[derive(Serialize)]
struct Project {
    path: PathBuf,
    ssh_key: Option<String>,
    url: Option<String>,
    git: Res<git::State>,
    ai_changes: Res<Vec<git::Change>>,
    skills: Res<Vec<project::Skill>>,
    servers: Res<Vec<project::Server>>,
    credentials: Res<Vec<secrets::Credential>>,
    mcp: Res<connections::Choice>,
    tools: Vec<sync::Tool>,
    findings: Vec<check::Finding>,
    files: BTreeMap<&'static str, Res<Option<String>>>,
}

#[tauri::command(async)]
fn load(path: PathBuf) -> Project {
    Project {
        ssh_key: project::ssh_key(&path),
        url: groups::origin(&path),
        git: git::state(&path),
        ai_changes: git::ai_changes(&path),
        skills: project::skills(&path),
        servers: project::servers(&path),
        credentials: secrets::list(&path),
        mcp: connections::choice(&path),
        tools: sync::status(&path),
        findings: check::scan(&path),
        files: project::EDITABLE.map(|f| (f, project::read_file(&path, f))).into(),
        path,
    }
}

#[tauri::command(async)]
fn ssh_keys() -> Vec<String> {
    project::ssh_keys()
}

#[tauri::command(async)]
fn create_ssh_key(name: String, comment: String) -> Res<String> {
    project::create_ssh_key(&name, &comment)
}

#[tauri::command(async)]
fn public_key(key: String) -> Res<String> {
    project::public_key(&key)
}

#[tauri::command(async)]
fn pick_folder(app: tauri::AppHandle) -> Option<PathBuf> {
    app.dialog().file().blocking_pick_folder()?.into_path().ok().map(project::slashes)
}

/// `profile` wins over `key`.
#[tauri::command(async)]
fn clone(url: String, parent: PathBuf, key: String, profile: String) -> Res<PathBuf> {
    let profile = if profile.is_empty() { None } else { Some(git::profile(&profile)?) };
    let key = profile.as_ref().map_or(key, |p| p.ssh_key.clone());
    let root = project::clone(&url, &parent.join(crate::default_dest(&url)), &key, false)?;
    if let Some(p) = profile {
        git::apply(&root, &p)?;
    }
    project::register(&root)?;
    Ok(root)
}

#[tauri::command(async)]
fn find(path: PathBuf) -> Res<Vec<project::Found>> {
    project::find(&path)
}

#[tauri::command(async)]
fn add(path: PathBuf) -> Res<PathBuf> {
    let root = project::root_of(&path)?;
    project::register(&root)?;
    Ok(root)
}

#[tauri::command(async)]
fn forget(path: PathBuf) -> Res<()> {
    project::unregister(&path)
}

#[tauri::command(async)]
fn create(parent: PathBuf, name: String, template: String, profile: String) -> Res<PathBuf> {
    library::create(&parent, &name, &template, &profile)
}

#[tauri::command(async)]
fn set_ssh_key(path: PathBuf, key: String) -> Res<()> {
    git::set_key(&path, &key)
}

#[tauri::command(async)]
fn set_profile(path: PathBuf, name: String) -> Res<()> {
    git::apply(&path, &git::profile(&name)?)
}

#[tauri::command(async)]
fn save_profile(profile: git::Profile) -> Res<()> {
    git::save_profile(profile)
}

#[tauri::command(async)]
fn delete_profile(name: String) -> Res<()> {
    git::delete_profile(&name)
}

#[tauri::command(async)]
fn network(path: PathBuf, op: String) -> Res<()> {
    git::network(&path, &op)
}

#[tauri::command(async)]
fn commit_ai(path: PathBuf, message: String) -> Res<()> {
    git::commit_ai(&path, &message)
}

#[tauri::command(async)]
fn save_skill(path: PathBuf, name: String, content: String, create: bool) -> Res<()> {
    project::save_skill(&path, &name, &content, create)
}

#[tauri::command(async)]
fn delete_skill(path: PathBuf, name: String) -> Res<()> {
    project::delete_skill(&path, &name)
}

#[tauri::command(async)]
fn save_server(path: PathBuf, name: String, config: Value, create: bool) -> Res<()> {
    if path == connections::root()? {
        return connections::save(&path, &name, config, create);
    }
    project::save_server(&path, &name, config, create)
}

#[tauri::command(async)]
fn delete_server(path: PathBuf, name: String) -> Res<()> {
    if path == connections::root()? {
        return connections::delete(&path, &name);
    }
    project::delete_server(&path, &name)?;
    sync::remove_server(&path, &name)
}

#[tauri::command(async)]
fn copy_item(kind: String, from: PathBuf, to: PathBuf, name: String) -> Res<()> {
    match kind.as_str() {
        "skill" => library::copy_skill(&from, &to, &name),
        _ => library::copy_server(&from, &to, &name),
    }
}

#[tauri::command(async)]
fn save_template(path: PathBuf, name: String) -> Res<()> {
    library::save_template(&path, &name)
}

#[tauri::command(async)]
fn delete_template(name: String) -> Res<()> {
    library::delete_template(&name)
}

#[tauri::command(async)]
fn save_file(path: PathBuf, name: String, content: String) -> Res<()> {
    project::save_file(&path, &name, &content)
}

#[tauri::command(async)]
fn share_rules(path: PathBuf) -> Res<()> {
    project::share_rules(&path)
}

#[tauri::command(async)]
fn set_secret(path: PathBuf, name: String, value: String) -> Res<()> {
    secrets::set(&path, &name, &value)
}

#[tauri::command(async)]
fn delete_secret(path: PathBuf, name: String) -> Res<()> {
    secrets::delete(&path, &name)
}

#[tauri::command(async)]
fn write_env(path: PathBuf) -> Res<usize> {
    secrets::write_env(&path)
}

#[tauri::command(async)]
fn sync_tool(path: PathBuf, tool: String) -> Res<Vec<String>> {
    sync::apply(&path, &tool)
}

#[tauri::command(async)]
fn test_server(path: PathBuf, name: String) -> Res<String> {
    if path == connections::root()? {
        let server = project::servers(&path)?.into_iter().find(|s| s.name == name);
        if server.is_some_and(|s| connections::uses_login(&s.config)) {
            return connections::test_login(&name);
        }
    }
    check::test_server(&path, &name)
}

#[tauri::command(async)]
fn existing_servers() -> Res<Vec<(String, String, Value)>> {
    connections::existing()
}

#[tauri::command(async)]
fn save_mcp_profile(profile: connections::Profile) -> Res<()> {
    connections::save_profile(profile)
}

#[tauri::command(async)]
fn delete_mcp_profile(name: String) -> Res<()> {
    connections::delete_profile(&name)
}

#[tauri::command(async)]
fn choose_mcp(path: PathBuf, profile: String, extra: Vec<String>) -> Res<()> {
    connections::choose(&path, &profile, &extra)
}

/// `None` leaves that profile as it is, an empty MCP profile removes it.
#[tauri::command(async)]
fn assign(paths: Vec<PathBuf>, git_profile: Option<String>, mcp_profile: Option<String>) -> Res<()> {
    let git_profile = git_profile.map(|name| git::profile(&name)).transpose()?;
    let one = |path: &Path| {
        if let Some(p) = &git_profile {
            git::apply(path, p)?;
        }
        mcp_profile.as_deref().map_or(Ok(()), |name| connections::set_profile(path, name))
    };
    // one broken project must not stop the others
    let failed: Vec<String> =
        paths.iter().filter_map(|p| one(p).err().map(|e| format!("{}: {e}", p.display()))).collect();
    if failed.is_empty() { Ok(()) } else { Err(format!("Not assigned:\n{}", failed.join("\n"))) }
}

#[tauri::command(async)]
fn account_status() -> Res<account::Status> {
    account::status()
}

/// Opens the browser and returns the code it shows, and the address in case it did not open.
#[tauri::command(async)]
fn account_connect() -> Res<(String, String)> {
    account::connect()
}

/// True once the browser has approved the device.
#[tauri::command(async)]
fn account_poll() -> Res<bool> {
    account::poll()
}

#[tauri::command(async)]
fn account_disconnect() -> Res<()> {
    account::disconnect()
}

#[tauri::command(async)]
fn account_changes() -> Res<account::Changes> {
    account::changes()
}

#[tauri::command(async)]
fn account_sync(choices: Vec<account::Pick>) -> Res<Vec<String>> {
    account::sync(choices)
}

/// Returns why the account does not know about it yet; the group itself is saved.
fn share(group: &str) -> Vec<String> {
    account::share(group).unwrap_or_else(|e| vec![e])
}

#[tauri::command(async)]
fn save_group(path: PathBuf, name: String, folders: Vec<String>) -> Res<Vec<String>> {
    groups::save(&path, &name, &folders)?;
    Ok(share(name.trim()))
}

#[tauri::command(async)]
fn get_repos(name: String, path: Option<PathBuf>, folders: Vec<String>) -> Res<Vec<String>> {
    account::get(&name, path.as_deref(), &folders)
}

#[tauri::command(async)]
fn set_url(path: PathBuf, url: String) -> Res<Vec<String>> {
    git::set_url(&path, url.trim())?;
    for g in groups::groups()? {
        if let Some(folder) = g.repos.keys().find(|f| g.path.join(f) == path) {
            if let Some(url) = groups::shareable(url.trim()) {
                groups::set(&groups::key(&g.name, folder), Some(&url))?;
            }
            return Ok(share(&g.name));
        }
    }
    Ok(vec![])
}

#[tauri::command]
fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

async fn find_update(app: &tauri::AppHandle) -> Res<Option<Update>> {
    // outside a bundle the updater would replace the folder of the binary, such as ~/.cargo/bin
    if cfg!(target_os = "macos") && !env::current_exe().map_err(err)?.to_string_lossy().contains(".app/Contents/MacOS/") {
        return Err("Updates only work in the installed app".into());
    }
    if cfg!(target_os = "linux") && env::var_os("APPIMAGE").is_none() {
        return Err("Updates only work in the AppImage".into());
    }
    match app.updater().map_err(err)?.check().await {
        Err(Error::ReleaseNotFound) => Err("No release found".into()),
        found => found.map_err(err),
    }
}

/// Version and notes of a newer release.
#[tauri::command]
async fn check_update(app: tauri::AppHandle) -> Res<Option<(String, String)>> {
    Ok(find_update(&app).await?.map(|u| (u.version, u.body.unwrap_or_default())))
}

/// The plugin installs only what is signed with our key. Restarts the app.
#[tauri::command]
async fn install_update(app: tauri::AppHandle) -> Res<()> {
    let update = find_update(&app).await?.ok_or("Trovma is up to date")?;
    update.download_and_install(|_, _| {}, || {}).await.map_err(err)?;
    app.restart()
}

/// The login needs a terminal, and opens the browser from there.
#[tauri::command(async)]
fn login_connection(name: String) -> Res<()> {
    project::check_name(&name)?;
    in_terminal(&connections::root()?, &["mcp", "login", &name])
}

#[tauri::command(async)]
fn start_tool(path: PathBuf, tool: String) -> Res<()> {
    if !crate::TOOLS.iter().any(|t| t.0 == tool) {
        return Err(format!("Unknown tool: {tool}"));
    }
    in_terminal(&path, &[&tool])
}

/// Opens a terminal that runs `trovma <args>`.
#[cfg(windows)]
fn in_terminal(path: &Path, args: &[&str]) -> Res<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_CONSOLE: u32 = 0x10;
    let exe = env::current_exe().map_err(err)?;
    Command::new(exe).args(args).current_dir(path).creation_flags(CREATE_NEW_CONSOLE).spawn().map(drop).map_err(err)
}

/// Opens a terminal that runs `trovma <args>`, so the script holds no secret.
#[cfg(unix)]
fn in_terminal(path: &Path, args: &[&str]) -> Res<()> {
    use crate::project::sh_quote;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    // inside an AppImage the binary's own path is gone once the window closes
    let exe = env::var_os("APPIMAGE").map(PathBuf::from).map_or_else(env::current_exe, Ok).map_err(err)?;
    let script = env::temp_dir().join(format!("trovma-{}.command", uuid::Uuid::new_v4()));
    let quote = |p: &Path| sh_quote(&p.display().to_string());
    // a login shell, so the tools from the user's PATH are found
    let run = format!("cd {} && exec {} {}", quote(path), quote(&exe), args.join(" "));
    let text = format!("#!/bin/sh\nrm -- \"$0\"\nexec \"${{SHELL:-/bin/sh}}\" -ilc {}\n", sh_quote(&run));
    fs::write(&script, text).map_err(err)?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).map_err(err)?;
    if cfg!(target_os = "macos") {
        let status = Command::new("open").args(["-a", "Terminal"]).arg(&script).status();
        return if status.map_err(err)?.success() { Ok(()) } else { Err("Terminal does not start".into()) };
    }
    let terminals = [("x-terminal-emulator", "-e"), ("gnome-terminal", "--"), ("konsole", "-e"), ("xterm", "-e")];
    if terminals.iter().any(|(name, option)| project::command(name).arg(option).arg(&script).spawn().is_ok()) {
        return Ok(());
    }
    let _ = fs::remove_file(&script);
    Err("No terminal found".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use serde_json::json;

    #[test]
    fn assign_reports_failures_and_still_does_the_rest() {
        let r = project::tests::repo();
        project::git(&r.0, &["config", "trovma.mcp", "Old"]).unwrap();
        project::git(&r.0, &["config", "trovma.connections", "a b"]).unwrap();
        let e = assign(vec!["/does/not/exist".into(), r.0.clone()], None, Some(String::new())).unwrap_err();
        assert!(e.contains("/does/not/exist") && !e.contains(&r.0.display().to_string()));
        assert_eq!(connections::choice(&r.0).unwrap().active, ["a", "b"]);
        assert_eq!(git::state(&r.0).unwrap().mcp_profile, None);
    }

    /// `start` gives the inner test a console of its own, like a double click on the app.
    #[cfg(windows)]
    #[test]
    fn programs_start_without_the_console() {
        let exe = env::current_exe().unwrap();
        let status = Command::new("cmd").args(["/c", "start", "", "/wait"]).arg(exe)
            .args(["--exact", "gui::tests::inner_start_without_the_console", "--ignored"]).status().unwrap();
        assert!(status.success());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "started by programs_start_without_the_console"]
    fn inner_start_without_the_console() {
        leave_console();
        project::command("hostname").status().unwrap();
    }

    /// The shape `ui/app.js` relies on.
    #[test]
    fn load_has_the_shape_the_ui_reads() {
        let r = project::tests::repo();
        project::save_server(&r.0, "s", json!({"command": "sh", "env": {"TROVMA_X": "${TROVMA_X}"}}), true).unwrap();
        fs::write(r.0.join("AGENTS.md"), "x").unwrap();
        let v = serde_json::to_value(load(r.0.clone())).unwrap();
        for (path, want) in [
            ("/servers/Ok/0/program_found", json!(true)),
            ("/servers/Ok/0/plaintext", json!([])),
            ("/credentials/Ok/0", json!({"name": "TROVMA_X", "required": true, "source": "missing", "dotenv": false})),
            ("/git/Ok/upstream", json!(false)),
            ("/ai_changes/Ok/0", json!({"file": ".mcp.json", "new": true})),
            ("/tools/0/state", json!("off")),
            ("/findings/0/risky", json!(true)),
            ("/files/AGENTS.md", json!({"Ok": "x"})),
            ("/files/CLAUDE.md", json!({"Ok": null})),
            ("/ssh_key", json!(null)),
            ("/mcp/Ok/active", json!([])),
        ] {
            assert_eq!(v.pointer(path), Some(&want), "{path}");
        }
    }
}
