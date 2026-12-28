<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="ui/logo-dark.svg">
    <img src="ui/logo-light.svg" alt="Trovma" height="72">
  </picture>
</h1>

Open a repo, and Git access, AI tools and credentials are right.

Trovma manages your projects with the right SSH key, the right skills and MCP servers, and the right accounts.
The setup lives in the repo, secrets stay in the keychain. The window and the command line are one program.

![All projects](docs/screenshots/projects.png)

## Features

**Git**
- Clone repos with a specific SSH key
- Git profiles made of SSH key, name and email. With an account, every computer has the same profiles and its own key for each
- Create an SSH key for a profile and copy its public part for GitLab or GitHub
- Find and add every repo below a folder
- See the state of all projects, fetch, pull and push
- Assign Git and MCP profiles to a whole folder at once, with a suggestion based on its name
- Make a folder of repos a group. With an account, your other computers get missing repos with one click
- Change the address of a repo that moved, on every computer

**AI tools**
- Manage Claude skills and MCP servers per project
- Generate the same setup for Codex and Cursor
- Edit `CLAUDE.md`, `AGENTS.md`, permissions and hooks
- Your own library of skills and MCP servers, templates for new projects
- Start Claude Code, Codex and Cursor with the matching credentials

**MCP profiles**
- Several accounts at the same service, for example `stripe-personal` and `stripe-clients`
- Decide per project which connections Claude Code loads
- Import existing connections from Claude Code

**Credentials and security**
- Values are stored in the keychain, separate per clone. The repo only holds the names
- Fill `.env` from the keychain
- Show what a repo could run through its AI configuration
- Test MCP servers with one click

| Project | MCP profiles |
|---|---|
| ![Project](docs/screenshots/project.png) | ![MCP profiles](docs/screenshots/mcp-profiles.png) |

## Install

Ready-made packages are on the [releases page](https://github.com/4lxndr/trovma/releases).

| System | File |
|---|---|
| macOS, Apple silicon | `…_aarch64.dmg` |
| macOS, Intel | `…_x64.dmg` |
| Linux, x86_64 | `….AppImage` |
| Windows, x86_64 | `…-setup.exe` |

Trovma needs `git`. You install the AI tools yourself.

Trovma checks for updates when it starts. If there is a new version, a button at the bottom left installs it.

The packages are not signed with an Apple or Microsoft certificate. On macOS, try to open the app once, then allow it
in System Settings under “Privacy & Security”. Windows shows a SmartScreen warning.

Trovma is developed and used on macOS. Linux and Windows are still experimental. On Windows, skills are not linked
for Codex.

## Command line

    trovma                          open the window
    trovma clone <url> --profile Work
    trovma add ~/Projects           add every repo below it
    trovma list                     Git state of all projects
    trovma mcp use Clients          MCP profile for this repo
    trovma claude                   start Claude Code with credentials
    trovma help                     all commands

On macOS the program is at `Trovma.app/Contents/MacOS/trovma`.

## What lives where

| What | Where | In the repo |
|---|---|---|
| Skills | `.claude/skills/` | yes |
| MCP servers | `.mcp.json`, tokens as `${NAME}` | yes |
| Setup for Codex and Cursor | `.codex/config.toml`, `.agents/skills/`, `.cursor/mcp.json` | yes |
| Rules, permissions, hooks | `CLAUDE.md`, `AGENTS.md`, `.claude/settings.json` | yes |
| Credentials | your keychain | no |
| SSH key, name, email, chosen MCP profile | local Git configuration | no |
| Profiles, connections, groups, library, templates | config folder, on macOS `~/Library/Application Support/trovma/` | no |

Credentials and MCP profiles apply when you start the AI tool through Trovma. Trovma only runs commands from a repo
when you test an MCP server or start an AI tool.
