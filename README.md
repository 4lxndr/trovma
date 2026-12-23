# idee (working title)

Clone repos with a specific SSH key and manage Claude skills, MCP servers and credentials per project.
One program for both: `idee` opens the window, `idee help` shows the commands.

| What | Where | In the repo |
|---|---|---|
| Skills | `.claude/skills/` | yes |
| MCP servers | `.mcp.json`, tokens as `${NAME}` | yes |
| Credentials | your keychain | no |
| SSH key choice | local Git configuration | no |

Claude only gets the credentials through `idee claude` or “Start Claude”.
