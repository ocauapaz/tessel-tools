# Tessel Tools

An MCP server that gives AI coding agents (Claude Code, Codex, Cursor or any
other MCP client) two sets of tools:

- **Roblox Studio tools**: read and change the DataModel, read and edit scripts
  with revision checks, build many instances as one undo step, start playtests,
  read runtime logs, inspect and click UI, take screenshots, search and insert
  Creator Store assets, run the profilers, and more.
- **Code tools** for the folder you work in: `read_file`, `search_code`,
  `code_map`, `edit_file`, `write_file`, `git` (status, diff, log, show) and
  `shell`.

The server reaches Studio through Studio's own built-in MCP server. It installs
no Studio plugin.

## Requirements

- Node.js 20 or newer, and git.
- For the Studio tools: Roblox Studio on Windows, with its MCP server turned on
  (Assistant settings). The code tools work on every system.

## Build

```bash
git clone https://github.com/ocauapaz/tessel-tools.git
cd tessel-tools
npm install
npm run build:all
```

`build:all` also builds the runtime chunk that the server sends to Studio
(`studio-plugin/TesselRuntime.luau`). See
[studio-plugin/INSTALLATION.md](studio-plugin/INSTALLATION.md) for the Studio side.

## Connect a client

Replace the path with the absolute path of your clone.

```bash
# Claude Code
claude mcp add tessel-tools -- node /path/to/tessel-tools/packages/robloxstudio-mcp/dist/tessel-tools.js

# Codex CLI
codex mcp add tessel-tools -- node /path/to/tessel-tools/packages/robloxstudio-mcp/dist/tessel-tools.js
```

JSON-configured clients:

```json
{
  "mcpServers": {
    "tessel-tools": {
      "command": "node",
      "args": ["/path/to/tessel-tools/packages/robloxstudio-mcp/dist/tessel-tools.js"]
    }
  }
}
```

Options:

| Option | What it does |
|---|---|
| `--root <folder>` | The folder the code tools work in. Default: `TESSEL_TOOLS_ROOT`, else the folder the client starts the server in. |
| `--no-shell` | Leaves the `shell` tool out. |
| `--rojo-project <file>` | Links the connected place to a Rojo project on first use. |

`packages/robloxstudio-mcp/dist/index.js` starts the same server with the Studio
tools only.

## Safety

- The file tools reach only the root folder, also through links, and never
  touch `.git`.
- `edit_file` changes a file only when each `old_text` occurs exactly once, and
  applies all of its replacements or none. Writes are atomic.
- `shell` runs commands with your own permissions. Your MCP client asks before
  each call unless you allow the tool. A few commands are always refused: a
  force push, staging every file at once, skipping git hooks, deletes that
  follow a link out of their folder, and deletes of your home folder, a whole
  drive or a system folder. Use `--no-shell` to turn the tool off.
- The HTTP bridge listens on 127.0.0.1 only and needs a token
  (`~/.tessel-mcp/auth-token`).

## Credits and licence

Tessel Tools is a modified version of [Roqer](https://github.com/S4US/Roqer) by
S4US, and its Studio bridge began as a fork of
[chrrxs/robloxstudio-mcp](https://github.com/chrrxs/robloxstudio-mcp). Do not
install the published `@chrrxs/robloxstudio-mcp` package with this project: it
is a different server.

Licensed under the GNU Affero General Public License, version 3 or later. See
[LICENSE](LICENSE), [NOTICE.md](NOTICE.md) and
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
