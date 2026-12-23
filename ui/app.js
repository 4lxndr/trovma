const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);
const base = (path) => path.split(/[\\/]/).pop();

let list = [];
let current = null; // result of `load`
let tab = "Overview";

function h(tag, props = {}, ...children) {
  const el = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (key.startsWith("on") || key in el) el[key] = value;
    else el.setAttribute(key, value);
  }
  el.append(...children.flat().filter((c) => c != null));
  return el;
}

let toastTimer;
function toast(text) {
  $("toast").textContent = text;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => ($("toast").textContent = ""), 6000);
}

// Wraps a button action: disables the button while running, shows errors.
const act = (fn) => async (event) => {
  const button = event.currentTarget;
  button.disabled = true;
  try { await fn(); } catch (e) { toast(String(e)); } finally { button.disabled = false; }
};

function openDialog(title, fields, label, submit, danger = false) {
  const error = h("p", { className: "error", role: "alert" });
  const ok = h("button", { className: danger ? "danger" : "primary" }, label);
  const form = h("form", {
    onsubmit: async (event) => {
      event.preventDefault();
      error.textContent = "";
      ok.disabled = true;
      try { await submit(); $("dialog").close(); }
      catch (e) { error.textContent = e.message ?? String(e); }
      finally { ok.disabled = false; }
    },
  }, h("h2", {}, title), fields, error,
    h("div", { className: "actions" },
      h("button", { type: "button", onclick: () => $("dialog").close() }, "Cancel"), ok));
  $("dialog").replaceChildren(form);
  $("dialog").showModal();
}

const confirmDelete = (title, text, run) =>
  openDialog(title, [h("p", {}, text)], "Delete", async () => { await run(); await reload(); }, true);

// ---------- projects ----------

async function reload() { await show(current.path); }

async function show(path) {
  if (current?.path !== path) tab = "Overview";
  current = await invoke("load", { path });
  render();
}

async function refreshList(path) {
  list = await invoke("projects");
  if (path ?? list[0]) await show(path ?? list[0]);
  else render();
}

async function cloneDialog() {
  const keys = await invoke("ssh_keys");
  const url = h("input", { required: true, placeholder: "git@gitlab.com:team/project.git", spellcheck: false });
  const key = h("select", { required: true }, keys.map((k) => h("option", { value: k }, base(k))));
  const parent = h("input", { required: true, readOnly: true, placeholder: "Choose folder", onclick: pick });
  async function pick() { parent.value = (await invoke("pick_folder")) ?? parent.value; }
  openDialog("Clone repo", [
    h("label", {}, "Repository URL", url),
    h("label", {}, "SSH key", key),
    h("label", {}, "Clone into", parent),
    h("p", {}, h("button", { type: "button", onclick: pick }, "Choose folder")),
  ], "Clone", async () => {
    if (!parent.value) throw "Please choose a folder.";
    await refreshList(await invoke("clone", { url: url.value.trim(), parent: parent.value, key: key.value }));
  });
}

async function addFolder() {
  const path = await invoke("pick_folder");
  if (path) await refreshList(await invoke("add", { path }));
}

// ---------- editors ----------

function skillDialog(skill) {
  const name = h("input", { required: true, value: skill?.name ?? "", readOnly: !!skill, spellcheck: false });
  const content = h("textarea", {
    spellcheck: false,
    value: skill?.content ?? "---\nname: my-skill\ndescription: When Claude should use this skill\n---\n\nInstructions for Claude.\n",
  });
  openDialog(skill ? `Skill ${skill.name}` : "New skill",
    [h("label", {}, "Name", name), h("label", {}, "SKILL.md", content)], "Save", async () => {
      await invoke("save_skill", { path: current.path, name: name.value, content: content.value, create: !skill });
      await reload();
    });
}

const TEMPLATES = {
  "Local program": { command: "npx", args: ["-y", "package-name"], env: { API_TOKEN: "${API_TOKEN}" } },
  "HTTP": { type: "http", url: "https://example.com/mcp", headers: { Authorization: "Bearer ${API_TOKEN}" } },
};

function serverDialog(server) {
  const text = (config) => JSON.stringify(config, null, 2);
  const name = h("input", { required: true, value: server?.name ?? "", readOnly: !!server, spellcheck: false });
  const config = h("textarea", { spellcheck: false, value: text(server?.config ?? TEMPLATES["Local program"]) });
  const kind = h("select", { onchange: () => (config.value = text(TEMPLATES[kind.value])) },
    Object.keys(TEMPLATES).map((k) => h("option", {}, k)));
  openDialog(server ? `MCP server ${server.name}` : "New MCP server", [
    h("label", {}, "Name", name),
    server ? null : h("label", {}, "Template", kind),
    h("label", {}, "Configuration", config),
    h("p", { className: "muted" }, "This file ends up in the repo. Write tokens as placeholders, for example ${API_TOKEN}."),
  ].filter(Boolean), "Save", async () => {
    let parsed;
    try { parsed = JSON.parse(config.value); } catch (e) { throw `Not valid JSON: ${e.message}`; }
    await invoke("save_server", { path: current.path, name: name.value, config: parsed, create: !server });
    await reload();
  });
}

function secretDialog(name) {
  const value = h("input", { type: "password", required: true, autocomplete: "off" });
  openDialog(name, [
    h("label", {}, "Value", value),
    h("p", { className: "muted" }, "Stored only in your keychain, not in the repo."),
  ], "Save", async () => {
    await invoke("set_secret", { path: current.path, name, value: value.value });
    await reload();
  });
}

// ---------- views ----------

const row = (title, sub, ...rest) =>
  h("div", { className: "row" }, h("div", {}, h("div", {}, title), sub ? h("div", { className: "muted" }, sub) : null), rest);
const state = (cls, text) => h("span", { className: cls }, text);
const rows = (items, empty) =>
  items.length ? h("div", { className: "rows" }, items) : h("p", { className: "muted" }, empty);

// Rust results arrive as {Ok: …} or {Err: …}.
const view = (result, fn) => result.Err ? h("p", { className: "error" }, result.Err) : fn(result.Ok);

function secretState(c) {
  if (c.source === "keychain") return state("ok", "✓ In the keychain");
  if (c.source === "env") return state("ok", "✓ From the environment");
  return c.required ? state("bad", "Missing") : state("muted", "Optional");
}

function serverState(s) {
  if (s.plaintext.length) return state("warn", `Plain text in the repo: ${s.plaintext.join(", ")}`);
  if (!s.program_found) return state("bad", `${s.program} not found`);
  return state("ok", s.program ? `✓ ${s.program} found` : "✓ HTTP");
}

const credentialRows = (items) => rows(items.map((c) => row(c.name, null, secretState(c),
  h("button", { onclick: () => secretDialog(c.name) }, c.source === "keychain" ? "Change" : "Add"),
  c.source === "keychain" ? h("button", {
    className: "danger",
    onclick: () => confirmDelete(`Delete ${c.name}?`, "The value is removed from your keychain.",
      () => invoke("delete_secret", { path: current.path, name: c.name })),
  }, "Delete") : null)), "No credentials needed. They appear here once an MCP server uses placeholders such as ${API_TOKEN}.");

const TABS = {
  "Overview": () => {
    const keySelect = h("select", {
      "aria-label": "SSH key",
      onchange: async () => {
        try { await invoke("set_ssh_key", { path: current.path, key: keySelect.value }); toast("SSH key saved"); }
        catch (e) { toast(String(e)); }
        await reload();
      },
    });
    invoke("ssh_keys").then((keys) => {
      const known = !current.ssh_key || keys.includes(current.ssh_key) ? keys : [current.ssh_key, ...keys];
      keySelect.append(...(current.ssh_key ? [] : [h("option", { value: "", disabled: true }, "Git default")]),
        ...known.map((k) => h("option", { value: k }, base(k))));
      keySelect.value = current.ssh_key ?? "";
    });
    return h("div", {},
      h("div", { className: "rows" }, row("SSH key", "Only applies to this repo", keySelect),
        current.skills.Ok ? row("Skills", null, state("muted", String(current.skills.Ok.length))) : null),
      h("h3", {}, "MCP servers"),
      view(current.servers, (s) => rows(s.map((x) => row(x.name, null, serverState(x))), "No MCP servers yet.")),
      h("h3", {}, "Credentials"), view(current.credentials, credentialRows));
  },
  "Skills": () => h("div", {},
    h("div", { className: "bar" }, h("span", { className: "muted" }, "Stored in .claude/skills"),
      h("button", { className: "primary", onclick: () => skillDialog() }, "New skill")),
    view(current.skills, (skills) => rows(skills.map((s) => row(s.name, s.description,
      h("button", { onclick: () => skillDialog(s) }, "Edit"),
      h("button", {
        className: "danger",
        onclick: () => confirmDelete(`Delete skill ${s.name}?`, `The whole folder .claude/skills/${s.name} is removed.`,
          () => invoke("delete_skill", { path: current.path, name: s.name })),
      }, "Delete"))), "No skills in this repo yet."))),
  "MCP servers": () => h("div", {},
    h("div", { className: "bar" }, h("span", { className: "muted" }, "Stored in .mcp.json"),
      h("button", { className: "primary", onclick: () => serverDialog() }, "New server")),
    view(current.servers, (servers) => rows(servers.map((s) => row(s.name,
      s.config.url ?? [s.config.command, ...(s.config.args ?? [])].join(" "), serverState(s),
      h("button", { onclick: () => serverDialog(s) }, "Edit"),
      h("button", {
        className: "danger",
        onclick: () => confirmDelete(`Delete MCP server ${s.name}?`, "The entry is removed from .mcp.json.",
          () => invoke("delete_server", { path: current.path, name: s.name })),
      }, "Delete"))), "No MCP servers in this repo yet."))),
  "Credentials": () => view(current.credentials, credentialRows),
};

function render() {
  $("projects").replaceChildren(...list.map((path) => h("button", {
    title: path, "aria-current": String(path === current?.path), onclick: act(() => show(path)),
  }, base(path))));
  if (!current) {
    $("main").replaceChildren(h("div", { className: "empty" }, h("h2", {}, "No project yet"),
      h("p", { className: "muted" }, "Clone a repo with one of your SSH keys or add an existing folder.")));
    return;
  }
  $("main").replaceChildren(
    h("header", {}, h("div", {}, h("h2", {}, base(current.path)), h("div", { className: "muted path" }, current.path)),
      h("button", { className: "primary", onclick: act(() => invoke("start_claude", { path: current.path })) }, "Start Claude")),
    h("div", { role: "tablist" }, Object.keys(TABS).map((name) => h("button", {
      role: "tab", "aria-selected": String(name === tab), onclick: () => { tab = name; render(); },
    }, name))),
    h("section", { role: "tabpanel", "aria-label": tab }, TABS[tab]()));
}

$("clone").onclick = act(cloneDialog);
$("add").onclick = act(addFolder);
window.addEventListener("focus", () => { if (current && !$("dialog").open) reload(); });
refreshList().catch((e) => { render(); toast(String(e)); });
