let pending = 0;
// Every call lights the bar at the top, except while the user is choosing a folder.
async function invoke(command, args) {
  if (command === "pick_folder") return window.__TAURI__.core.invoke(command, args);
  document.body.classList.toggle("busy", ++pending > 0);
  try { return await window.__TAURI__.core.invoke(command, args); }
  finally { document.body.classList.toggle("busy", --pending > 0); }
}
const $ = (id) => document.getElementById(id);
const base = (path) => path.split(/[\\/]/).pop();

// Shortest end of the path that no other project shares.
function label(path) {
  const parts = path.split(/[\\/]/);
  for (let n = 1; n < parts.length; n++) {
    const end = parts.slice(-n).join("/");
    if (!overview.projects.some(([p]) => p !== path && `/${p.replaceAll("\\", "/")}`.endsWith(`/${end}`))) return end;
  }
  return path;
}

let loaded = "home"; // the page `current` and `places` belong to
let page = "home"; // a key of PAGES or a project path
let tab = "Overview";
let overview = { groups: [], projects: [], profiles: [], templates: [], mcp: { servers: [], logins: [], credentials: [], profiles: [] } };
let current = null; // result of `load`
let places = null;
let account = null; // { server, login, list, skipped, groups, error }
let waiting = 0; // changes in the account or here, for the menu
let connecting = null; // code and address while the browser is asked
const tests = {}; // `${path}\n${server}` → { ok, text }

// ---------- helpers ----------

function h(tag, props = {}, ...children) {
  const el = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (key.startsWith("on") || key in el) el[key] = value;
    else el.setAttribute(key, value);
  }
  el.append(...children.flat(Infinity).filter((c) => c != null));
  return el;
}

// A Git graph that draws itself. CSS shows it only after a moment, so short waits do not flicker.
function loader(text) {
  const el = h("div", { className: "loader", role: "status" });
  el.innerHTML = `<svg viewBox="0 0 240 90" aria-hidden="true">
    <defs><linearGradient id="flow" gradientUnits="userSpaceOnUse" x1="0" x2="240">
      <stop offset="0" stop-color="#1d7a80"/><stop offset=".5" stop-color="#e08a4f"/><stop offset="1" stop-color="#8fb8b5"/>
    </linearGradient></defs>
    ${["M12 60H228", "M50 60C75 60 70 20 98 20H142C170 20 165 60 190 60"].map((d) =>
      `<path class="rail" d="${d}"/><path class="draw" pathLength="1" d="${d}"/><path class="spark" pathLength="1" d="${d}"/>`).join("")}
    ${[[12, 60], [50, 60], [98, 20], [120, 60], [142, 20], [190, 60], [228, 60]].map(([x, y]) =>
      `<circle cx="${x}" cy="${y}" r="6"/>`).join("")}
  </svg>`;
  el.append(h("p", { className: "muted" }, text));
  return el;
}

let toastTimer;
function toast(text) {
  $("toast").textContent = text;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => ($("toast").textContent = ""), 8000);
}

const message = (e) => e.message ?? String(e);

// Wraps a button action: disables the button while running, shows errors.
const act = (fn) => async (event) => {
  const button = event.currentTarget;
  button.disabled = button.ariaBusy = true;
  try { await fn(); } catch (e) { toast(message(e)); } finally { button.disabled = button.ariaBusy = false; }
};
const button = (label, fn, cls = "") => h("button", { className: cls, onclick: act(fn) }, label);

function openDialog(title, fields, label, submit, danger = false) {
  const error = h("p", { className: "error", role: "alert" });
  const ok = h("button", { className: danger ? "danger" : "primary" }, label);
  const form = h("form", {
    onsubmit: async (event) => {
      event.preventDefault();
      error.textContent = "";
      ok.disabled = ok.ariaBusy = true;
      const wait = loader(`${label} …`);
      form.append(wait);
      try {
        const next = await submit();
        $("dialog").close();
        if (typeof next === "function") next();
      }
      catch (e) { error.textContent = message(e); }
      finally { ok.disabled = ok.ariaBusy = false; wait.remove(); }
    },
  }, h("h2", {}, title), fields, error,
    h("div", { className: "actions" },
      h("button", { type: "button", onclick: () => $("dialog").close() }, "Cancel"), ok));
  $("dialog").replaceChildren(form);
  $("dialog").ariaLabel = title;
  $("dialog").showModal();
}

const confirmDelete = (title, text, run) =>
  openDialog(title, [h("p", {}, text)], "Delete", async () => { await run(); await refresh(); }, true);

const input = (props = {}) => h("input", { required: true, spellcheck: false, autocomplete: "off", ...props });
const select = (options, value, props = {}) => {
  const el = h("select", props, options.map(([v, text]) => h("option", { value: v }, text)));
  if (value != null) el.value = value;
  return el;
};
const field = (label, el) => h("label", {}, label, el);

function folderField(label) {
  const el = input({ readOnly: true, placeholder: "Click to choose a folder" });
  el.onclick = async () => (el.value = (await invoke("pick_folder")) ?? el.value);
  el.onkeydown = (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); el.onclick(); } };
  return [el, field(label, el)];
}

const row = (title, sub, ...rest) => h("div", { className: "row" },
  h("div", {}, h("div", {}, title), sub ? h("div", { className: "muted" }, sub) : null),
  h("div", { className: "group" }, rest));
const state = (cls, text) => h("span", { className: cls }, text);
const rows = (items, empty) =>
  items.length ? h("div", { className: "rows" }, items) : h("p", { className: "muted" }, empty);
const bar = (text, ...buttons) =>
  h("div", { className: "bar" }, h("span", { className: "muted" }, text), h("div", { className: "group" }, buttons));
const h3 = (text) => h("h3", {}, text);

// Rust results arrive as {Ok: …} or {Err: …}.
const view = (result, fn) => "Err" in result ? h("p", { className: "error" }, result.Err) : fn(result.Ok);

// ---------- navigation ----------

let shown = "";

// `quiet` redraws only if something changed, so a click that focuses the window is not lost.
async function refresh(quiet = false) {
  const wanted = page;
  const data = await Promise.all([
    invoke("overview"),
    wanted === "library" ? invoke("places") : null,
    wanted in PAGES ? null : invoke("load", { path: wanted }),
    wanted === "account" ? readAccount() : null,
  ]);
  if (wanted !== page) return; // the user moved on meanwhile
  const next = JSON.stringify([wanted, data]);
  if (quiet && next === shown) return;
  shown = next;
  overview = data[0];
  places = data[1];
  current = data[2];
  if (data[3]) account = data[3];
  loaded = wanted;
  render();
}

async function go(target, targetTab = "Overview") {
  page = target;
  tab = targetTab;
  $("main").append(loader(`${PAGES[target]?.[0] ?? base(target)} is loading …`));
  try { await refresh(); }
  catch (e) {
    if (page === target) { page = loaded; render(); }
    throw e;
  }
}

// ---------- dialogs: projects ----------

const profileOptions = (none) => [["", none], ...overview.profiles.map((p) => [p.name, p.name])];

async function cloneDialog() {
  const keys = await invoke("ssh_keys");
  const url = input({ placeholder: "git@gitlab.com:team/project.git" });
  const key = select([["", "Git default"], ...keys.map((k) => [k, base(k)])], keys[0] ?? "");
  const keyField = field("SSH key", key);
  const profile = select(profileOptions("No profile, choose an SSH key"), overview.profiles[0]?.name ?? "");
  const update = () => (keyField.hidden = profile.value !== "");
  profile.onchange = update;
  update();
  const [parent, parentField] = folderField("Clone into");
  openDialog("Clone repo", [field("Repository URL", url), field("Git profile", profile), keyField, parentField],
    "Clone", async () => {
      if (!parent.value) throw "Please choose a folder.";
      const path = await invoke("clone", { url: url.value.trim(), parent: parent.value, key: key.value, profile: profile.value });
      await go(path);
      if (current?.findings.some((f) => f.risky)) { tab = "Security"; render(); }
    });
}

function createDialog() {
  const name = input({ placeholder: "my-project" });
  const template = select([["", "No template"], ...overview.templates.map((t) => [t, t])]);
  const profile = select(profileOptions("No profile"), overview.profiles[0]?.name ?? "");
  const [parent, parentField] = folderField("Create in");
  openDialog("New project", [field("Name", name), field("Template", template), field("Git profile", profile), parentField],
    "Create", async () => {
      if (!parent.value) throw "Please choose a folder.";
      await go(await invoke("create", { parent: parent.value, name: name.value, template: template.value, profile: profile.value }));
    });
}

async function addFolder() {
  const path = await invoke("pick_folder");
  if (!path) return;
  const wait = loader(`Searching for Git repos in ${base(path)} …`);
  $("main").append(wait);
  const found = await invoke("find", { path }).finally(() => wait.remove());
  // a repo itself, or a folder inside one
  if (!found.length || found[0].path === path) return go(await invoke("add", { path }));
  const fresh = found.filter((f) => !f.known);
  if (!fresh.length) return toast(`All ${found.length} repos below ${base(path)} are already added.`);
  const [boxes, list] = pathList(path, fresh.map((f) => [f.path, !f.nested, f.nested ? "inside another repo" : ""]));
  const [assign, profileFields] = profileChoice(path);
  const known = found.length - fresh.length;
  openDialog(`${fresh.length} new repos found`, [
    known ? h("p", { className: "muted" }, `Already added: ${known}`) : null,
    ...list, ...profileFields,
  ].filter(Boolean), "Add", async () => {
    const chosen = checkedNames(boxes);
    if (!chosen.length) throw "Please select at least one repo.";
    for (const p of chosen) await invoke("add", { path: p });
    try { await assign(chosen); } finally { await go("home"); }
  });
}

// Checkboxes for paths below `folder`, items are [path, checked, note].
function pathList(folder, items) {
  const boxes = items.map(([value, checked]) => h("input", { type: "checkbox", value, checked }));
  const all = h("input", { type: "checkbox" });
  const update = () => {
    const n = checkedNames(boxes).length;
    all.checked = n === boxes.length;
    all.indeterminate = n > 0 && n < boxes.length;
  };
  all.onchange = () => boxes.forEach((b) => (b.checked = all.checked));
  boxes.forEach((b) => (b.onchange = update));
  update();
  return [boxes, [
    h("label", { className: "check" }, all, "Select all"),
    h("div", { className: "checks" }, items.map(([path, , note], i) => h("label", { className: "check" }, boxes[i],
      h("span", {}, path.startsWith(`${folder}/`) ? path.slice(folder.length + 1) : path, note ? state("muted", ` · ${note}`) : null)))),
  ]];
}

// The profile a folder is named after: “Studio” or x@studio.example fits everything below _studio.
function namedProfile(folder, profiles) {
  const plain = (s) => s.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase();
  for (const part of folder.split(/[\\/]/).reverse()) {
    const words = plain(part).split(/[^\p{L}\p{N}]+/u).filter(Boolean);
    const fits = (name) => { const own = plain(name).replace(/[^\p{L}\p{N}]/gu, ""); return !!own && (words.includes(own) || words.join("") === own); };
    const found = profiles.find((p) => fits(p.name)) ?? profiles.find((p) => p.email && fits(p.email.split("@")[1].split(".")[0]));
    if (found) return found.name;
  }
}

// By folder name, else what most assigned projects in the folder use.
function guessProfile(folder, profiles, key) {
  const used = overview.projects.filter(([p, g]) => p.startsWith(`${folder}/`) && g.Ok?.[key]).map(([, g]) => g.Ok[key]);
  return namedProfile(folder, profiles)
    ?? profiles.find((p) => used.filter((name) => name === p.name).length > used.length / 2)?.name;
}
const guesses = (folder) => [guessProfile(folder, overview.profiles, "profile"), guessProfile(folder, overview.mcp.profiles, "mcp_profile")];

// Projects below `folder` without a profile, except those in a subfolder named after another profile.
const unassigned = (folder) => overview.projects.filter(([path, g]) =>
  path.startsWith(`${folder}/`) && g.Ok && !profileText(g.Ok) && [overview.profiles, overview.mcp.profiles].every((profiles) => {
    const named = namedProfile(path.slice(0, path.lastIndexOf("/")), profiles);
    return !named || named === namedProfile(folder, profiles);
  })).map(([path]) => path);

// Returns a function that assigns the chosen profiles to paths, and the fields for a dialog.
function profileChoice(folder) {
  const names = (list) => list.map((p) => [`=${p.name}`, p.name]);
  const gitProfile = select([["", "Do not change"], ...names(overview.profiles)]);
  const mcpProfile = select([["", "Do not change"], ...names(overview.mcp.profiles), ["=", "No profile"]]);
  [gitProfile, mcpProfile].forEach((el, i) => { const guess = guesses(folder)[i]; if (guess) el.value = `=${guess}`; });
  const value = (el) => (el.value ? el.value.slice(1) : null);
  return [async (paths) => {
    if (gitProfile.value || mcpProfile.value) await invoke("assign", { paths, gitProfile: value(gitProfile), mcpProfile: value(mcpProfile) });
    return !!(gitProfile.value || mcpProfile.value);
  }, [
    overview.profiles.length ? field("Git profile", gitProfile) : null,
    overview.mcp.profiles.length ? field("MCP profile", mcpProfile) : null,
  ]];
}

const profileText = (g) => [g?.profile && `Git: ${g.profile}`, g?.mcp_profile && `MCP: ${g.mcp_profile}`].filter(Boolean).join(" · ");

const emailText = (g) => g?.email && (g.email_global ? `${g.email} (Git default)` : g.email);

function assignDialog(folder) {
  if (!overview.profiles.length && !overview.mcp.profiles.length) throw "Create a Git profile or MCP profile first.";
  const inside = overview.projects.filter(([p]) => p.startsWith(`${folder}/`));
  const open = unassigned(folder);
  const [boxes, list] = pathList(folder, inside.map(([p, g]) => [p, open.includes(p), profileText(g.Ok) || emailText(g.Ok)]));
  const [assign, fields] = profileChoice(folder);
  openDialog(`Profile for everything below ${base(folder)}`, [
    ...fields,
    h("p", { className: "muted" }, "A Git profile replaces SSH key, name and email. Projects that already have a profile, or sit in a folder named after another one, are not preselected."),
    ...list,
  ].filter(Boolean), "Assign", async () => {
    const chosen = checkedNames(boxes);
    if (!chosen.length) throw "Please select at least one project.";
    try { if (!(await assign(chosen))) throw "Please select a profile."; } finally { await refresh(); }
    toast(chosen.length === 1 ? "1 project assigned" : `${chosen.length} projects assigned`);
  });
}

// Projects by folder; a repo inside another project is listed with that project.
function folders() {
  const paths = overview.projects.map(([p]) => p);
  const groups = new Map();
  for (const project of overview.projects) {
    const outer = paths.filter((p) => project[0] === p || project[0].startsWith(`${p}/`)).sort((a, b) => a.length - b.length)[0];
    const folder = outer.slice(0, outer.lastIndexOf("/"));
    groups.set(folder, [...(groups.get(folder) ?? []), project]);
  }
  for (const { path } of overview.groups) if (!groups.has(path)) groups.set(path, []);
  return [...groups].sort(([a], [b]) => a.localeCompare(b));
}

const NEW_KEY = "+";
const keyOptions = (keys) => [["", "Git default"], [NEW_KEY, "Create a new key"], ...keys.map((k) => [k, base(k)])];

// Makes the key if the user chose that. It is selected afterwards, so a second try does not make another one.
// True if the selected key was made here.
async function newKey(el, profile, email) {
  if (el?.value === NEW_KEY) {
    const name = profile.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^_|_$/g, "") || "git";
    const path = el.dataset.created = await invoke("create_ssh_key", { name, comment: email });
    el.append(h("option", { value: path }, base(path)));
    el.value = path;
  }
  return !!el?.dataset.created && el.value === el.dataset.created;
}

// keys: [profile, path]
async function keyDialog(keys) {
  const texts = await Promise.all(keys.map(([, key]) => invoke("public_key", { key })));
  openDialog(keys.length === 1 ? `Public key of ${keys[0][0]}` : "Your new public keys", [
    h("p", { className: "muted" }, "Add it to your account at GitLab, GitHub or another Git server, under “SSH keys”. The private key stays on this computer."),
    ...keys.map(([profile, path], i) => {
      const text = h("textarea", { className: "key", readOnly: true, value: texts[i], rows: 3 });
      return h("div", {}, field(`${profile} · ${base(path)}`, text), h("button", {
        type: "button",
        onclick: (e) => { text.select(); e.currentTarget.textContent = document.execCommand("copy") ? "✓ Copied" : "Please copy the selected text"; },
      }, "Copy"));
    }),
  ], "Done", async () => {});
}

async function profileDialog(profile) {
  const keys = await invoke("ssh_keys");
  const name = input({ value: profile?.name ?? "", readOnly: !!profile, placeholder: "Work" });
  const user = input({ value: profile?.user ?? "" });
  const email = input({ value: profile?.email ?? "", type: "email" });
  const key = select(keyOptions(keys), profile?.ssh_key ?? "");
  openDialog(profile ? `Profile ${profile.name}` : "New Git profile", [
    field("Profile name", name), field("Name in commits", user), field("Email in commits", email), field("SSH key on this computer", key),
    profile ? h("p", { className: "muted" }, "Projects with this profile are updated right away.") : null,
  ].filter(Boolean), "Save", async () => {
    const created = await newKey(key, name.value, email.value);
    await invoke("save_profile", { profile: { name: name.value, user: user.value, email: email.value, ssh_key: key.value } });
    await refresh();
    if (created) return () => keyDialog([[name.value, key.value]]).catch((e) => toast(message(e)));
  });
}

function commitDialog(changes) {
  const text = input({ value: "Update AI setup" });
  openDialog("Commit AI setup", [
    h("p", { className: "muted" }, "Only these files go into the commit, everything else is left alone:"),
    h("ul", { className: "files mono" }, changes.map((c) => h("li", {}, c.file))),
    field("Message", text),
  ], "Commit", async () => { await invoke("commit_ai", { path: page, message: text.value }); await refresh(); });
}

// ---------- dialogs: contents ----------

function skillDialog(path, skill) {
  const name = input({ value: skill?.name ?? "", readOnly: !!skill });
  const content = h("textarea", {
    spellcheck: false,
    value: skill?.content ?? "---\nname: my-skill\ndescription: When to use the skill\n---\n\nInstructions for the AI.\n",
  });
  openDialog(skill ? `Skill ${skill.name}` : "New skill", [field("Name", name), field("SKILL.md", content)], "Save",
    async () => {
      await invoke("save_skill", { path, name: name.value, content: content.value, create: !skill });
      await refresh();
    });
}

const SERVER_TEMPLATES = {
  "Local program": { command: "npx", args: ["-y", "package-name"], env: { API_TOKEN: "${API_TOKEN}" } },
  "HTTP with token": { type: "http", url: "https://example.com/mcp", headers: { Authorization: "Bearer ${API_TOKEN}" } },
  "HTTP with browser sign-in": { type: "http", url: "https://mcp.stripe.com" },
};

// `existing` are servers from Claude Code: [name, project, config]
function serverDialog(path, server, existing = []) {
  const personal = path === overview.mcp.path;
  const text = (config) => JSON.stringify(config, null, 2);
  const name = input({ value: server?.name ?? "", readOnly: !!server });
  const config = h("textarea", { spellcheck: false, value: text(server?.config ?? SERVER_TEMPLATES["Local program"]) });
  const kind = select([...Object.keys(SERVER_TEMPLATES).map((k) => [k, k]),
    ...existing.map(([n, place], i) => [String(i), `From Claude Code: ${n} (${place ? base(place) : "global"})`])]);
  kind.onchange = () => {
    const [found, , foundConfig] = existing[kind.value] ?? [];
    if (found) name.value = found;
    config.value = text(foundConfig ?? SERVER_TEMPLATES[kind.value]);
  };
  const title = personal ? "Connection" : "MCP server";
  openDialog(server ? `${title} ${server.name}` : personal ? "New connection" : "New MCP server", [
    server ? null : field("Template", kind),
    field("Name", name),
    field("Configuration", config),
    h("p", { className: "muted" }, personal
      ? "The name separates the accounts, for example stripe-personal and stripe-clients. If you import a connection unchanged, your sign-in stays valid. With a new name you sign in once more. Write tokens as placeholders such as ${STRIPE_CLIENTS_KEY}."
      : "This file ends up in the repo. Write tokens as placeholders, for example ${API_TOKEN}."),
  ].filter(Boolean), "Save", async () => {
    let parsed;
    try { parsed = JSON.parse(config.value); } catch (e) { throw `Not valid JSON: ${e.message}`; }
    await invoke("save_server", { path, name: name.value, config: parsed, create: !server });
    await refresh();
  });
}

async function importDialog(kind) {
  const p = await invoke("places");
  const items = kind === "skill"
    ? [...p.library_skills.map((s) => [p.library, s.name, "Library"]), ...p.global_skills.map((s) => [p.home, s.name, "Global"])]
    : p.library_servers.map((s) => [p.library, s.name, "Library"]);
  if (!items.length) throw "Your library is still empty. Add something there or choose “To library” in a project.";
  const choice = select(items.map(([, name, from], i) => [String(i), `${name} (${from})`]));
  openDialog(kind === "skill" ? "Import skill" : "Import MCP server", [field("Selection", choice)], "Import", async () => {
    const [from, name] = items[choice.value];
    await invoke("copy_item", { kind, from, to: page, name });
    await refresh();
  });
}

async function toLibrary(kind, from, name) {
  const library = places?.library ?? (await invoke("places")).library;
  await invoke("copy_item", { kind, from, to: library, name });
  toast(`${name} is now in your library`);
  if (page === "library") await refresh();
}

function secretDialog(name, path = page) {
  const value = input({ type: "password" });
  openDialog(name, [
    field("Value", value),
    h("p", { className: "muted" }, "Stored only in your keychain, not in the repo."),
  ], "Save", async () => { await invoke("set_secret", { path, name, value: value.value }); await refresh(); });
}

const FILE_START = {
  "CLAUDE.md": "# Rules for this project\n\n- \n",
  "AGENTS.md": "# Rules for this project\n\n- \n",
  ".claude/settings.json": JSON.stringify({ permissions: { allow: [], ask: [], deny: ["Read(./.env)"] }, hooks: {} }, null, 2) + "\n",
};

function fileDialog(name, content) {
  const text = h("textarea", { spellcheck: false, value: content ?? FILE_START[name] });
  openDialog(name, [field("Content", text)], "Save", async () => {
    await invoke("save_file", { path: page, name, content: text.value });
    await refresh();
  });
}

function testDialog(server, path = page) {
  const target = server.config.url ?? [server.config.command, ...(server.config.args ?? [])].join(" ");
  openDialog(`Test ${server.name}`, [
    h("p", {}, server.config.url
      ? "Trovma contacts this address with your credentials:"
      : "Trovma briefly starts this program on your computer, with your credentials:"),
    h("p", { className: "mono" }, target),
    h("p", { className: "muted" }, "Only do this with repos you trust."),
  ], "Test", async () => {
    const key = `${path}\n${server.name}`;
    try { tests[key] = { ok: true, text: await invoke("test_server", { path, name: server.name }) }; }
    catch (e) { tests[key] = { ok: false, text: message(e) }; }
    render();
  });
}

// ---------- MCP connections and profiles ----------

const personalServer = (name) => overview.mcp.servers.find((s) => s.name === name);
const personalSecrets = (server) =>
  overview.mcp.credentials.filter((c) => new RegExp(`\\$\\{${c.name}[:}]`).test(JSON.stringify(server.config)));

function connectionState(name) {
  const server = personalServer(name);
  if (!server) return state("bad", "No longer exists");
  if (!server.program_found) return serverState(server);
  if (personalSecrets(server).some((c) => c.required && c.source === "missing")) return state("bad", "Token missing");
  const result = tests[`${overview.mcp.path}\n${name}`];
  if (result) return state(result.ok ? "ok" : "bad", result.ok ? "✓ Connected" : "Connection fails");
  return state("muted", overview.mcp.logins.includes(name) ? "Browser sign-in" : "✓ Set up");
}

async function connectionDialog() {
  serverDialog(overview.mcp.path, null, await invoke("existing_servers"));
}

async function testConnection(server) {
  if (!overview.mcp.logins.includes(server.name)) return testDialog(server, overview.mcp.path);
  const key = `${overview.mcp.path}\n${server.name}`;
  try { tests[key] = { ok: true, text: await invoke("test_server", { path: overview.mcp.path, name: server.name }) }; }
  catch (e) { tests[key] = { ok: false, text: message(e) }; }
  render();
}

const login = (name) => button("Sign in", async () => {
  await invoke("login_connection", { name });
  toast("The terminal and browser guide you through the sign-in. Make sure the right account is active there.");
});

const connectionRows = () => rows(overview.mcp.servers.map((s) => {
  const result = tests[`${overview.mcp.path}\n${s.name}`];
  return h("div", { className: "item" },
    row(s.name, s.config.url ?? [s.config.command, ...(s.config.args ?? [])].join(" "), connectionState(s.name),
      overview.mcp.logins.includes(s.name) ? login(s.name) : null,
      personalSecrets(s).map((c) => h("button", { onclick: () => secretDialog(c.name, overview.mcp.path), title: c.name },
        c.source === "keychain" ? "Change token" : "Add token")),
      button("Test", () => testConnection(s)),
      h("button", { onclick: () => serverDialog(overview.mcp.path, s) }, "Edit"),
      h("button", {
        className: "danger",
        onclick: () => confirmDelete(`Delete connection ${s.name}?`, "A stored token is deleted too. A sign-in in Claude Code stays.",
          () => invoke("delete_server", { path: overview.mcp.path, name: s.name })),
      }, "Delete")),
    result ? h("p", { className: `log ${result.ok ? "ok" : "bad"}` }, `${result.ok ? "✓" : "✗"} ${result.text}`) : null);
}), "No connection yet. Create one or import one you already use in Claude Code.");

const connectionBoxes = (names, chosen) => names.map((n) => h("input", { type: "checkbox", value: n, checked: chosen.includes(n) }));
const checkList = (boxes) => h("div", { className: "checks" }, boxes.map((b) => h("label", { className: "check" }, b, h("span", {}, b.value))));
const checkedNames = (boxes) => boxes.filter((b) => b.checked).map((b) => b.value);

function mcpProfileDialog(profile) {
  const name = input({ value: profile?.name ?? "", readOnly: !!profile, placeholder: "Client projects" });
  const boxes = connectionBoxes(overview.mcp.servers.map((s) => s.name), profile?.connections ?? []);
  const only = h("input", { type: "checkbox", checked: profile?.only ?? false });
  openDialog(profile ? `MCP profile ${profile.name}` : "New MCP profile", [
    field("Name", name),
    h("p", {}, "Connections"),
    boxes.length ? checkList(boxes) : h("p", { className: "muted" }, "Create a connection first."),
    h("label", { className: "check" }, only, h("span", {}, "Load only these ",
      state("muted", "(no MCP servers from the repo, global ones, plugins or claude.ai)"))),
  ], "Save", async () => {
    await invoke("save_mcp_profile", { profile: { name: name.value.trim(), connections: checkedNames(boxes), only: only.checked } });
    await refresh();
  });
}

const mcpProfileRows = () => rows(overview.mcp.profiles.map((p) => row(p.name,
  `${p.connections.join(", ") || "No connections"}${p.only ? " · only these" : ""}`,
  h("button", { onclick: () => mcpProfileDialog(p) }, "Edit"),
  h("button", {
    className: "danger",
    onclick: () => confirmDelete(`Delete MCP profile ${p.name}?`, "The connections stay.", () => invoke("delete_mcp_profile", { name: p.name })),
  }, "Delete"))), "No MCP profile yet.");

const chooseMcp = async (profile, extra) => { await invoke("choose_mcp", { path: page, profile, extra }); await refresh(); };

function extraDialog(choice) {
  const fixed = overview.mcp.profiles.find((p) => p.name === choice.profile)?.connections ?? [];
  const boxes = connectionBoxes(overview.mcp.servers.map((s) => s.name).filter((n) => !fixed.includes(n)), choice.extra);
  openDialog("Connections for this project", [
    fixed.length ? h("p", { className: "muted" }, `From the profile: ${fixed.join(", ")}`) : null,
    boxes.length ? checkList(boxes) : h("p", { className: "muted" }, "No other connections. Create new ones under “MCP profiles”."),
  ].filter(Boolean), "Apply", () => chooseMcp(choice.profile ?? "", checkedNames(boxes)));
}

function projectMcp() {
  const profiles = overview.mcp.profiles.map((p) => [p.name, p.name]);
  const picker = (value) => select([["", "No profile"], ...profiles], value, {
    "aria-label": "MCP profile",
    onchange: async (e) => {
      try { await chooseMcp(e.target.value, current.mcp.Ok?.extra ?? []); toast("Applies from the next “Start Claude”"); }
      catch (x) { toast(message(x)); await refresh(); }
    },
  });
  if ("Err" in current.mcp) return h("div", { className: "rows" }, row("MCP profile", current.mcp.Err, picker(""),
    button("Reset", () => chooseMcp("", []))));
  const choice = current.mcp.Ok;
  return h("div", { className: "rows" },
    row("MCP profile", choice.only ? "Other MCP servers are not loaded, not even those from the repo" : "Bundles connections, for example for client projects",
      profiles.length ? picker(choice.profile ?? "") : button("Set up", () => go("mcp"))),
    choice.active.map((n) => row(n, choice.extra.includes(n) ? "Only for this project" : `From profile ${choice.profile}`, connectionState(n))),
    row("Other connections", "Only for this project", h("button", { onclick: () => extraDialog(choice) }, "Select")));
}

// ---------- project tabs ----------

function gitText(g) {
  const parts = [g.changed ? `${g.changed} changed` : "No changes"];
  if (!g.upstream) parts.push("not pushed yet");
  if (g.ahead) parts.push(`${g.ahead} to push`);
  if (g.behind) parts.push(`${g.behind} to pull`);
  return parts.join(" · ");
}

const network = (path, op, done) => async () => {
  await invoke("network", { path, op });
  await refresh();
  toast(done);
};

function secretState(c) {
  if (c.source === "keychain") return state("ok", "✓ In the keychain");
  if (c.source === "env") return state("ok", "✓ From the environment");
  return c.required ? state("bad", "Missing") : state("muted", "Optional");
}

const INSTALL = { npx: "brew install node", node: "brew install node", uvx: "brew install uv", uv: "brew install uv", docker: "install Docker Desktop" };

function serverState(s) {
  if (s.plaintext.length) return state("warn", `Plain text in the repo: ${s.plaintext.join(", ")}`);
  if (!s.program_found) return state("bad", `${s.program} is missing${INSTALL[s.program] ? `: ${INSTALL[s.program]}` : ""}`);
  return state("ok", s.program ? `✓ ${s.program} found` : "✓ HTTP");
}

const credentialRows = (items) => rows(items.map((c) => row(c.name, c.dotenv ? "from .env.example" : null, secretState(c),
  h("button", { onclick: () => secretDialog(c.name) }, c.source === "keychain" ? "Change" : "Add"),
  c.source === "keychain" ? h("button", {
    className: "danger",
    onclick: () => confirmDelete(`Delete ${c.name}?`, "The value is removed from your keychain.",
      () => invoke("delete_secret", { path: page, name: c.name })),
  }, "Delete") : null)),
  "No credentials needed. They appear here once an MCP server uses placeholders such as ${API_TOKEN} or there is an .env.example.");

const skillRows = (path, skills, empty, editable = true) => rows(skills.map((s) => row(s.name, s.description,
  editable ? h("button", { onclick: () => skillDialog(path, s) }, "Edit") : null,
  page === "library" && editable ? null : button("To library", () => toLibrary("skill", path, s.name)),
  editable ? h("button", {
    className: "danger",
    onclick: () => confirmDelete(`Delete skill ${s.name}?`, `The whole folder .claude/skills/${s.name} is removed.`,
      () => invoke("delete_skill", { path, name: s.name })),
  }, "Delete") : null)), empty);

const serverRows = (path, servers, empty) => h("div", {}, servers.length ? h("div", { className: "rows" }, servers.map((s) => {
  const result = tests[`${path}\n${s.name}`];
  return h("div", { className: "item" },
    row(s.name, s.config.url ?? [s.config.command, ...(s.config.args ?? [])].join(" "), serverState(s),
      page === "library" ? null : h("button", { onclick: () => testDialog(s) }, "Test"),
      h("button", { onclick: () => serverDialog(path, s) }, "Edit"),
      page === "library" ? null : button("To library", () => toLibrary("server", path, s.name)),
      h("button", {
        className: "danger",
        onclick: () => confirmDelete(`Delete MCP server ${s.name}?`,
          "The entry is removed from .mcp.json, and from Codex and Cursor.", () => invoke("delete_server", { path, name: s.name })),
      }, "Delete")),
    result ? h("p", { className: `log ${result.ok ? "ok" : "bad"}` }, `${result.ok ? "✓" : "✗"} ${result.text}`) : null);
})) : h("p", { className: "muted" }, empty));

const TOOL_STATE = {
  off: ["muted", "Not set up", "Set up"], stale: ["warn", "Outdated", "Sync"],
  ok: ["ok", "✓ Up to date", null], error: ["bad", "Error", null],
};

function overviewTab() {
  const keySelect = h("select", { "aria-label": "SSH key" });
  keySelect.onchange = async () => {
    try { await invoke("set_ssh_key", { path: page, key: keySelect.value }); toast("SSH key saved"); }
    catch (e) { toast(message(e)); }
    await refresh();
  };
  const key = current.ssh_key;
  invoke("ssh_keys").then((keys) => {
    keySelect.append(...(key ? [] : [h("option", { value: "", disabled: true }, "Git default")]),
      ...(key && !keys.includes(key) ? [key, ...keys] : keys).map((k) => h("option", { value: k }, base(k))));
    keySelect.value = key ?? "";
  });
  const profile = (g) => select([...(g.profile ? [] : [["", "No profile"]]), ...overview.profiles.map((p) => [p.name, p.name])],
    overview.profiles.some((p) => p.name === g.profile) ? g.profile : "", {
      "aria-label": "Git profile",
      onchange: async (e) => {
        try { await invoke("set_profile", { path: page, name: e.target.value }); toast("Profile now applies to this repo"); }
        catch (x) { toast(message(x)); }
        await refresh();
      },
    });
  const missing = current.credentials.Ok?.filter((c) => c.required && c.source === "missing") ?? [];
  const broken = current.servers.Ok?.filter((s) => !s.program_found || s.plaintext.length) ?? [];
  const stale = current.tools.filter((t) => t.state === "stale" || t.state === "error");
  const todo = [
    ...missing.map((c) => row(c.name, "Credential missing", h("button", { onclick: () => secretDialog(c.name) }, "Add"))),
    ...broken.map((s) => row(s.name, "MCP server", serverState(s))),
    ...["skills", "servers", "credentials"].filter((k) => current[k].Err).map((k) => row("Error", current[k].Err)).slice(0, 1),
    ...stale.map((t) => row(t.label, t.state === "error" ? t.notes[0] : "Setup is outdated",
      t.state === "stale" ? button("Sync", () => syncTool(t.key)) : null)),
  ];
  return h("div", {},
    h3("Git"),
    view(current.git, (g) => h("div", { className: "rows" },
      row(g.branch, gitText(g),
        button("Fetch", network(page, "fetch", "Fetched")),
        button("Pull", network(page, "pull", "Up to date")),
        button("Push", network(page, "push", "Pushed"))),
      view(current.ai_changes, (c) => row("AI setup", c.length ? `${c.length} files changed` : "Everything committed",
        c.length ? h("button", { onclick: () => commitDialog(c) }, "Commit") : null)),
      row("Git profile", g.email ? `Commits as ${emailText(g)}` : "No email set",
        overview.profiles.length ? profile(g) : h("button", { onclick: act(() => profileDialog()) }, "Create profile")),
      row("SSH key", "Only applies to this repo", keySelect),
      row("Repository address", current.url?.replace(/:\/\/[^/@]*@/, "://") ?? "None yet", h("button", { onclick: urlDialog }, "Change")))),
    h3("To do"),
    todo.length ? h("div", { className: "rows" }, todo) : h("p", { className: "ok" }, "✓ Everything is set up"),
    h3("Project"),
    h("div", { className: "rows" }, row("Save as template", "Skills, MCP servers and rules for new projects",
      h("button", { onclick: templateDialog }, "Save")),
      row("Remove from Trovma", "The folder stays as it is", h("button", {
        onclick: () => openDialog("Remove project?", [h("p", {}, "Only the entry in Trovma goes away. Files and credentials stay.")],
          "Remove", async () => { await invoke("forget", { path: page }); await go("home"); }),
      }, "Remove"))));
}

function templateDialog() {
  const name = input({ value: base(page) });
  openDialog("Save as template", [field("Template name", name)], "Save", async () => {
    await invoke("save_template", { path: page, name: name.value });
    await refresh();
    toast("Template saved");
  });
}

async function syncTool(tool) {
  const notes = await invoke("sync_tool", { path: page, tool });
  await refresh();
  toast(notes.length ? `Written, with notes:\n${notes.join("\n")}` : "Written");
}

const FILE_INFO = {
  "CLAUDE.md": "Rules for Claude Code",
  "AGENTS.md": "Rules for Codex and Cursor",
  ".claude/settings.json": "Permissions and hooks for Claude Code",
};

const TABS = {
  "Overview": overviewTab,
  "Skills": () => h("div", {},
    bar("Stored in .claude/skills", button("From library", () => importDialog("skill")),
      button("New skill", () => skillDialog(page), "primary")),
    view(current.skills, (s) => skillRows(page, s, "No skills in this repo yet."))),
  "MCP servers": () => h("div", {},
    h3("Your connections"),
    h("p", { className: "muted" }, "Only on your side, not in the repo. They apply when you start Claude through Trovma, not yet for Codex and Cursor."),
    projectMcp(),
    h3("In the repo, for the whole team"),
    bar("Stored in .mcp.json", button("From library", () => importDialog("server")),
      button("New server", () => serverDialog(page), "primary")),
    view(current.servers, (s) => serverRows(page, s, "No MCP servers in this repo yet."))),
  "Credentials": () => h("div", {},
    view(current.credentials, (c) => h("div", {},
      c.some((x) => x.dotenv) ? bar("The repo only holds the names", h("button", {
        onclick: () => openDialog("Write .env?", [h("p", {},
          "The keychain values are then in plain text in .env on your disk. Other lines of the file are kept.")],
        "Write", async () => toast(`${await invoke("write_env", { path: page })} values written to .env`)),
      }, "Write .env")) : null,
      credentialRows(c)))),
  "Rules": () => h("div", {},
    h("div", { className: "rows" }, Object.entries(FILE_INFO).map(([name, info]) => {
      const file = current.files[name];
      return "Err" in file ? row(name, file.Err)
        : row(name, info, state(file.Ok == null ? "muted" : "ok", file.Ok == null ? "Does not exist" : "✓ Exists"),
          h("button", { onclick: () => fileDialog(name, file.Ok) }, file.Ok == null ? "Create" : "Edit"));
    })),
    current.files["CLAUDE.md"].Ok != null && current.files["AGENTS.md"].Ok === null ? h("div", {}, h3("For all AI tools"),
      h("div", { className: "rows" }, row("Share rules",
        "Moves the content to AGENTS.md and includes it in CLAUDE.md, so all tools read the same rules.",
        button("Share", async () => { await invoke("share_rules", { path: page }); await refresh(); })))) : null),
  "AI tools": () => h("div", {},
    h("p", { className: "muted" }, "You maintain skills and MCP servers once. Trovma writes them in the format of the other tools."),
    h("div", { className: "rows" }, row("Claude Code", "Reads .mcp.json and .claude directly", state("ok", "✓ Up to date")),
      current.tools.map((t) => {
        const [cls, text, action] = TOOL_STATE[t.state];
        return h("div", { className: "item" }, row(t.label, null, state(cls, text), action ? button(action, () => syncTool(t.key)) : null),
          t.notes.length && t.state !== "off" ? h("p", { className: "log muted" }, t.notes.join("\n")) : null);
      })),
    h("p", { className: "muted" }, "Codex only reads a project's configuration once you have marked the project as trusted there.")),
  "Security": () => h("div", {},
    h("p", { className: "muted" }, "This is what the repo could trigger on your computer. Trovma only reads for this, it runs nothing. Scripts in skill folders and regular code are not checked."),
    rows(current.findings.map((f) => h("div", { className: "row" }, h("div", {},
      h("div", { className: "mono" }, f.text), h("div", { className: "muted" }, f.place)),
      state(f.risky ? "warn" : "muted", f.risky ? "Review" : "Info"))), "Nothing found.")),
};

// ---------- pages ----------

const projectRows = (projects, extra = () => null, more = []) => rows(projects.map(([path, g]) => row(label(path),
  g.Err ?? [g.Ok.branch, gitText(g.Ok), emailText(g.Ok), profileText(g.Ok)].filter(Boolean).join(" · "),
  extra(path),
  g.Ok?.behind ? button("Pull", network(path, "pull", "Up to date")) : null,
  g.Ok?.ahead ? button("Push", network(path, "push", "Pushed")) : null,
  button("Open", () => go(path)))).concat(more),
"No project yet. Clone a repo, create one or add an existing folder.");

// ---------- groups ----------

// Repos right in the folder, by folder name. Only these can be in its group.
const children = (folder, projects) => projects.map(([p]) => p).filter((p) => p === `${folder}/${base(p)}`).map(base);

// What the account knows about a group and this computer does not have yet.
function news(group) {
  const changes = (account?.list ?? []).filter((c) => c.kind === "repo" && c.way === "pull" && c.theirs && c.key.startsWith(`${group.name}/`))
    .map((c) => ({ ...c, folder: c.key.slice(group.name.length + 1) }));
  const there = new Set(children(group.path, overview.projects));
  const missing = [...group.repos.filter(([, path]) => !path).map(([folder]) => folder),
    ...changes.filter((c) => !c.mine && !there.has(c.folder)).map((c) => c.folder)];
  return { missing: [...new Set(missing)].sort(), moved: changes.filter((c) => c.mine) };
}

// The account is read again, so the list does not offer what was just done.
async function afterGroup(problems, done) {
  account = await readAccount();
  await refresh();
  toast(problems.length ? problems.join("\n") : done);
}

const saveGroup = async (path, name, folders, done) => afterGroup(await invoke("save_group", { path, name, folders }), done);

async function getRepos(name, folders, path = null) {
  const wait = loader(`Getting ${folders.length === 1 ? folders[0] : `${folders.length} repos`} …`);
  $("main").append(wait);
  const problems = await invoke("get_repos", { name, path, folders }).finally(() => wait.remove());
  await afterGroup(problems, folders.length === 1 ? `${folders[0]} is here` : `${folders.length} repos are here`);
}

function groupDialog(folder, projects, group) {
  const name = input({ value: group?.name ?? base(folder).replace(/^[_.]+/, ""), readOnly: !!group });
  const members = new Map(group?.repos);
  const all = [...new Set([...children(folder, projects), ...members.keys()])].sort();
  const [boxes, list] = pathList(folder, all.map((f) => [f, !group || members.has(f), group && members.get(f) === null ? "not here" : ""]));
  openDialog(group ? `Group ${group.name}` : `Group from ${base(folder)}`, [
    field("Name", name),
    h("p", { className: "muted" }, "The repos of a group lie side by side in one folder. With an account, your other computers can get what is missing. Repos that leave the group keep their folder."),
    ...list,
  ], "Save", async () => {
    const chosen = checkedNames(boxes);
    if (!group && !chosen.length) throw "Please select at least one repo.";
    await saveGroup(folder, name.value, chosen, "Group saved");
  });
}

function getGroupDialog(name, folders) {
  const [path, pathField] = folderField("Folder where the repos lie side by side");
  const [boxes, list] = pathList("", folders.map((f) => [f, true]));
  openDialog(`Get ${name}`, [pathField, h("p", { className: "muted" }, "Repos that are in this folder already are only added."), ...list], "Get", async () => {
    const chosen = checkedNames(boxes);
    if (!path.value) throw "Please choose a folder.";
    if (!chosen.length) throw "Please select at least one repo.";
    openFolders.add(path.value);
    await getRepos(name, chosen, path.value);
  });
}

function urlDialog() {
  const url = input({ value: current.url ?? "", placeholder: "git@gitlab.com:team/project.git" });
  openDialog("Repository address", [
    field("Address of origin", url),
    h("p", { className: "muted" }, "For a repo that was renamed or moved. If it is in a group, your other computers are offered the new address."),
  ], "Save", async () => afterGroup(await invoke("set_url", { path: page, url: url.value }), "Address changed"));
}

// ---------- account ----------

async function readAccount() {
  const status = await invoke("account_status");
  if (!status.login) { waiting = 0; return status; }
  try {
    const [changes, keys] = await Promise.all([invoke("account_changes"), invoke("ssh_keys")]);
    waiting = changes.list.length;
    return { ...status, ...changes, keys };
  } catch (e) { return { ...status, error: message(e) }; }
}

const KIND = { git_profile: "Git profile", mcp_server: "MCP connection", mcp_profile: "MCP profile", assignment: "Project", repo: "Repo in a group" };

function describe(kind, v) {
  if (v === null) return "Deleted";
  if (kind === "git_profile") return `${v.user} · ${v.email}`;
  if (kind === "mcp_server") return JSON.stringify(v); // everything that would run or be contacted
  if (kind === "repo") return v.url;
  if (kind === "mcp_profile") return `${v.connections.join(", ") || "No connections"}${v.only ? " · only these" : ""}`;
  return [`Git: ${v.git ?? "none"}`, `MCP: ${v.mcp ?? "none"}`, v.extra.length && `Extra: ${v.extra.join(", ")}`].filter(Boolean).join(" · ");
}

const NO_KEY = "?";

// Every computer has its own key for a profile. The account only knows a file name, which is preselected if it exists here.
function keyChoice(c) {
  if (c.kind !== "git_profile" || c.mine !== null || c.theirs === null) return null;
  const same = ["", ...account.keys].find((k) => base(k) === base(c.theirs.ssh_key));
  return select([...(same == null ? [[NO_KEY, "Choose SSH key"]] : []), ...keyOptions(account.keys)],
    same ?? NO_KEY, { ariaLabel: `SSH key on this computer for ${c.key}` });
}

function accountPage() {
  if (!account.login) {
    return h("div", { className: "page" },
      h("p", {}, "Keep profiles, MCP connections and project assignments in an account, use them on every computer and edit them on the website."),
      h("p", { className: "muted" }, "Tokens and private SSH keys stay on this computer. Your account learns names, emails, repository addresses, the folder names in your groups and the configuration of your connections."),
      connecting
        ? h("div", {}, h("p", {}, "Compare this code with the one in your browser and confirm it there:"), h("p", { className: "code" }, connecting[0]),
          h("p", { className: "muted" }, "If your browser does not open, go to ", h("span", { className: "path" }, connecting[1])),
          h("button", { onclick: () => { connecting = null; render(); } }, "Cancel"))
        : button("Connect", connectAccount, "primary"));
  }
  const picks = [];
  const group = (way, title, hint, control) => {
    const list = (account.list ?? []).filter((c) => c.way === way);
    return list.length ? [h3(`${title} (${list.length})`), hint ? h("p", { className: "muted" }, hint) : null, h("div", { className: "rows" }, list.map((c) => {
      const el = control(c), key = keyChoice(c);
      picks.push([c, el, key]);
      return h("div", { className: "row" }, h("div", {}, h("div", {}, c.key), h("div", { className: "muted" }, KIND[c.kind], way === "pull" ? ` · changed by ${c.by}` : null),
        way === "conflict" ? [h("div", { className: "mono" }, `Here: ${describe(c.kind, c.mine)}`), h("div", { className: "mono" }, `Account (${c.by}): ${describe(c.kind, c.theirs)}`)]
          : h("div", { className: "mono" }, describe(c.kind, way === "pull" ? c.theirs : c.mine))), key, el);
    }))] : null;
  };
  const tick = (checked) => (c) => h("input", { type: "checkbox", checked: checked(c), ariaLabel: `Sync ${c.key}` });
  const groups = [
    group("conflict", "Changed on both sides", "Choose which version should stay. Undecided entries are left alone.",
      (c) => select([["", "Decide later"], ["mine", "Keep mine"], ["theirs", "Use account"]], "", { ariaLabel: `Version of ${c.key}` })),
    group("pull", "From your account", "An MCP connection can start programs and receives your tokens. Read it before you tick it.", tick((c) => c.kind !== "mcp_server")),
    group("push", "From this computer", null, tick(() => true)),
  ];
  const sync = async () => {
    const chosen = picks.filter(([, el]) => (el.type === "checkbox" ? el.checked : el.value))
      .map(([c, el, key]) => ({ c, theirs: el.type === "checkbox" ? c.way === "pull" : el.value === "theirs", key }));
    const open = chosen.find(({ theirs, key }) => theirs && key?.value === NO_KEY);
    if (open) throw `Please choose an SSH key for ${open.c.key}.`;
    if (!chosen.length) throw "Please select at least one entry.";
    const created = [];
    for (const { c, theirs, key } of chosen) if (theirs && await newKey(key, c.key, c.theirs.email)) created.push([c.key, key.value]);
    const choices = chosen.map(({ c, theirs, key }) => ({ kind: c.kind, key: c.key, version: c.version, theirs, ssh_key: key?.value }));
    const problems = await invoke("account_sync", { choices });
    await refresh();
    toast(problems.length ? `Not synced:\n${problems.join("\n")}` : `${choices.length} synced`);
    if (created.length) await keyDialog(created);
  };
  return h("div", { className: "page" },
    h("div", { className: "bar sticky" }, h("span", { className: "muted" }, `Connected as ${account.login}`), h("div", { className: "group" },
      button("Disconnect", async () => { await invoke("account_disconnect"); await refresh(); }, "danger"), button("Check again", refresh),
      picks.length ? button("Sync", sync, "primary") : null)),
    account.error ? h("p", { className: "error" }, account.error) : null,
    account.list && !account.list.length ? h("p", { className: "ok" }, "✓ This computer and your account are the same") : null,
    groups,
    account.skipped?.length ? [h3("Not synced"), rows(account.skipped.map(([key, why]) => row(key, why)))] : null);
}

async function connectAccount() {
  const mine = connecting = await invoke("account_connect");
  render();
  // in the background, so the page stays usable
  (async () => {
    while (connecting === mine) {
      await new Promise((r) => setTimeout(r, 2000));
      if (connecting !== mine) return;
      if (await window.__TAURI__.core.invoke("account_poll")) {
        connecting = null;
        await go("account");
      }
    }
  })().catch((e) => { if (connecting === mine) { connecting = null; render(); } toast(message(e)); });
}

const openFolders = new Set();

function folderGroup([folder, projects]) {
  const group = overview.groups.find((g) => g.path === folder);
  const { missing, moved } = group ? news(group) : { missing: [], moved: [] };
  const members = group?.repos.map(([f]) => f) ?? [];
  const single = children(folder, projects);
  const list = projectRows(projects, (path) => {
    if (!group || path !== `${folder}/${base(path)}`) return null;
    const change = moved.find((c) => c.folder === base(path));
    if (change) return [state("warn", `Moved to ${change.theirs.url}`), button("Use new address", async () => afterGroup(await invoke("account_sync", {
      choices: [{ kind: change.kind, key: change.key, version: change.version, theirs: true }],
    }), "Address changed"))];
    return members.includes(base(path)) ? null
      : button("Add to group", () => saveGroup(folder, group.name, [...members, base(path)], `Added to ${group.name}`));
  }, missing.map((f) => row(f, "Not on this computer", button("Get", () => getRepos(group.name, [f]), "primary"))));
  list.hidden = !openFolders.has(folder);
  const names = [...new Set(guesses(folder).filter(Boolean))].join(" + ");
  const open = names ? unassigned(folder).length : 0;
  return h("section", { className: "folder" },
    h("div", { className: "bar" },
      h("h3", {}, h("button", {
        className: "toggle", "aria-expanded": String(!list.hidden),
        onclick: (e) => {
          list.hidden = !list.hidden;
          openFolders[list.hidden ? "delete" : "add"](folder);
          e.currentTarget.setAttribute("aria-expanded", String(!list.hidden));
        },
      }, `${group?.name ?? base(folder)} · ${projects.length} `, h("span", { className: "muted path" }, `(${folder})`))),
      h("div", { className: "group" },
        missing.length ? button(`Get ${missing.length} missing`, () => getRepos(group.name, missing), "primary") : null,
        group || single.length ? button(group ? "Edit group" : "Make group", () => groupDialog(folder, projects, group)) : null,
        projects.length ? button(open ? `Assign ${names} to ${open}` : "Assign profile", () => assignDialog(folder)) : null)),
    list);
}

// Groups of the account without a folder here.
const otherGroups = () => Object.entries(account?.groups ?? {}).map(([name, folders]) => h("section", { className: "folder" },
  bar(`${name} · ${folders.length} repos in your account, not on this computer`, button("Get", () => getGroupDialog(name, folders), "primary"))));

const PAGES = {
  home: ["All projects", () => h("div", {},
    h("header", {}, h("h2", {}, "All projects"), overview.projects.length ? button("Fetch all", async () => {
      const queue = overview.projects.map(([path]) => path);
      const failed = [];
      // a few at a time, Git servers reject many SSH connections at once
      await Promise.all(Array.from({ length: 6 }, async () => {
        for (let path; (path = queue.shift());) await invoke("network", { path, op: "fetch" }).catch(() => failed.push(label(path)));
      }));
      account = await readAccount();
      await refresh();
      toast(failed.length ? `Not reachable: ${failed.join(", ")}` : "All projects fetched");
    }) : null),
    h("div", { className: "page" }, folders().map(folderGroup), otherGroups(),
    overview.projects.length || overview.groups.length ? null : projectRows([])))],
  library: ["Library", () => h("div", {},
    h("header", {}, h("h2", {}, "Library")),
    h("div", { className: "page" },
      bar("Skills for all your projects", button("New skill", () => skillDialog(places.library), "primary")),
      skillRows(places.library, places.library_skills, "No skills collected yet."),
      h3("MCP servers"),
      bar("MCP servers for all your projects", button("New server", () => serverDialog(places.library), "primary")),
      serverRows(places.library, places.library_servers, "No MCP servers collected yet."),
      h3("Templates"),
      rows(overview.templates.map((t) => row(t, null, h("button", {
        className: "danger",
        onclick: () => confirmDelete(`Delete template ${t}?`, "Projects created from it stay.", () => invoke("delete_template", { name: t })),
      }, "Delete"))), "No templates yet. You can save one from a project's overview."),
      h3(`Installed globally (${places.global_skills.length})`),
      skillRows(places.home, places.global_skills, "No skills in ~/.claude/skills.", false),
      h3(`Claude plugins (${places.plugins.length})`),
      rows(places.plugins.map(([name, on]) => row(name, null, state(on ? "ok" : "muted", on ? "✓ Active" : "Off"))), "No plugins."))) ],
  mcp: ["MCP profiles", () => h("div", {},
    h("header", {}, h("h2", {}, "MCP profiles")),
    h("div", { className: "page" },
      bar("A connection is an MCP server with a specific account", button("New connection", connectionDialog, "primary")),
      connectionRows(),
      h3("Profiles"),
      bar("A profile decides which connections a project uses", h("button", { onclick: () => mcpProfileDialog() }, "New profile")),
      mcpProfileRows()))],
  profiles: ["Git profiles", () => h("div", {},
    h("header", {}, h("h2", {}, "Git profiles"), button("New profile", () => profileDialog(), "primary")),
    h("div", { className: "page" },
      h("p", { className: "muted" }, "A profile bundles SSH key, name and email, so you commit with the right address everywhere."),
      rows(overview.profiles.map((p) => row(p.name, `${p.user} · ${p.email} · ${p.ssh_key ? base(p.ssh_key) : "Default key"}`,
        p.ssh_key ? button("Public key", () => keyDialog([[p.name, p.ssh_key]])) : null,
        button("Edit", () => profileDialog(p)),
        h("button", {
          className: "danger",
          onclick: () => confirmDelete(`Delete profile ${p.name}?`, "Projects keep their key, name and email.", () => invoke("delete_profile", { name: p.name })),
        }, "Delete"))), "No profile yet.")))],
  account: ["Account", () => h("div", {}, h("header", {}, h("h2", {}, "Account")), accountPage())],
};

function projectPage() {
  const risky = current.findings.filter((f) => f.risky).length;
  return h("div", {},
    h("header", {}, h("div", {}, h("h2", {}, base(page)), h("div", { className: "muted path" }, page)),
      h("div", { className: "group" },
        button("Cursor", () => invoke("start_tool", { path: page, tool: "cursor" })),
        button("Codex", () => invoke("start_tool", { path: page, tool: "codex" })),
        button("Start Claude", () => invoke("start_tool", { path: page, tool: "claude" }), "primary"))),
    h("div", { role: "tablist" }, Object.keys(TABS).map((name) => h("button", {
      role: "tab", "aria-selected": String(name === tab), onclick: () => { tab = name; render(); },
    }, name === "Security" && risky ? `${name} (${risky})` : name))),
    h("section", { role: "tabpanel", "aria-label": tab }, TABS[tab]()));
}

const scrolls = {};
let drawn = "home";
const KEEP = "nav button, [role=tab], .toggle";

function render() {
  const open = current ? "home" : page; // a project belongs to the list
  const focused = document.activeElement?.matches(KEEP) && document.activeElement.textContent;
  $("pages").replaceChildren(...Object.entries(PAGES).map(([key, [label]]) => h("button", {
    "aria-current": String(key === open), onclick: act(() => go(key)),
  }, key === "account" && waiting ? `${label} (${waiting})` : label)));
  scrolls[drawn] = $("main").scrollTop;
  $("main").replaceChildren(current ? projectPage() : PAGES[page][1]());
  $("main").scrollTop = scrolls[page] ?? 0;
  drawn = page;
  // drawing again must not throw keyboard users out of the menu or the tabs
  if (focused) [...document.querySelectorAll(KEEP)].find((el) => el.textContent === focused)?.focus({ preventScroll: true });
}

$("clone").onclick = act(cloneDialog);
$("create").onclick = act(createDialog);
$("add").onclick = act(addFolder);
window.addEventListener("focus", () => { if (!$("dialog").open) refresh(true).catch((e) => toast(message(e))); });
$("main").append(loader("Trovma is checking your projects …"));
refresh().catch((e) => { render(); toast(message(e)); })
  .then(readAccount).then((found) => { if (page !== "account") { account = found; if (waiting || Object.keys(found.groups ?? {}).length) render(); } }).catch(() => {}); // offline

// ---------- updates ----------

async function checkUpdate() {
  const found = await invoke("check_update");
  if (!found) return false;
  const [version, notes] = found;
  $("update").className = "primary";
  $("update").textContent = `Update to ${version}`;
  $("update").onclick = () => openDialog(`Update to version ${version}`, [
    notes ? h("p", { className: "log" }, notes) : null,
    h("p", { className: "muted" }, "Trovma downloads the update, verifies the signature and restarts."),
  ].filter(Boolean), "Install", () => invoke("install_update"));
  return true;
}

invoke("version").then((v) => ($("update").textContent = `Version ${v}`));
$("update").title = "Check for updates";
$("update").onclick = act(async () => { if (!(await checkUpdate())) toast("Trovma is up to date."); });
checkUpdate().catch(() => {}); // offline or not set up: the button still tells why
