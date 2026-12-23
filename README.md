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

## How long each tool takes

The time from the request to the whole answer, as the MCP client sees it. p50 is
the middle call; 9 of 10 calls are faster than p90. Your computer and your project
change the numbers.

### Code tools

Version 3.2.0 in this repository (282 files), 12 to 187 calls each, on a busy
Ryzen 5 5600G with Windows 11 and Node.js 24.

| Call | p50 | p90 |
|---|---|---|
| `shell`: `echo ok` | 0.6 ms | 1.2 ms |
| `read_file`: 40 lines | 1.5 ms | 3.5 ms |
| `read_file`: 1,000 lines | 4.2 ms | 6.5 ms |
| `write_file`: 200 lines | 5.8 ms | 8.5 ms |
| `edit_file`: one replacement | 6.7 ms | 8.8 ms |
| `shell`: a PowerShell cmdlet | 39 ms | 43 ms |
| `shell`: `git log -1` | 86 ms | 90 ms |
| `code_map`: find a name | 93 ms | 123 ms |
| `git`: `log` | 95 ms | 107 ms |
| `code_map`: outline a file | 97 ms | 107 ms |
| `git`: `status` | 115 ms | 135 ms |
| `shell`: `node -e "1"` | 134 ms | 197 ms |
| `search_code`: one folder | 155 ms | 176 ms |
| `search_code`: the whole repository | 158 ms | 173 ms |
| `shell`: `git status; git log; git diff` | 222 ms | 227 ms |

In a repository of 15,000 files:

| Call | p50 | p90 |
|---|---|---|
| `search_code`: one folder | 135 ms | 156 ms |
| `git`: `status` | 290 ms | 399 ms |
| `code_map`: find a name | 540 ms | 1.0 s |
| `search_code`: the whole repository | 1.6 s | 1.8 s |

- Give `search_code` a `path` in a large repository: it is about 12 times faster.
- The server takes 1 to 2 seconds to start, once per session.
- On Windows a few PowerShells wait ready for `shell`. Many PowerShell commands with
  no pause between them use those up, and the next one waits for a new PowerShell
  (about 0.8 s).

### Studio tools

About 12,600 successful calls in real use through the Tessel app, which drives
Studio with the same tools (13 to 23 December 2026). Only tools with 40 calls or
more are listed.

| Tool | p50 | p90 |
|---|---|---|
| `get_roblox_docs` | 10 ms | 59 ms |
| `get_script_source` | 36 ms | 77 ms |
| `get_project_structure` | 40 ms | 94 ms |
| `execute_luau` | 42 ms | 2.8 s |
| `get_instance_properties` | 44 ms | 86 ms |
| `selection` | 45 ms | 60 ms |
| `build_instances` | 52 ms | 2.6 s |
| `set_properties` | 53 ms | 2.8 s |
| `get_runtime_logs` | 60 ms | 107 ms |
| `inspect_ui` | 75 ms | 363 ms |
| `grep_scripts` | 82 ms | 211 ms |
| `get_simulation_state` | 82 ms | 201 ms |
| `search_objects` | 84 ms | 167 ms |
| `set_script_source` | 130 ms | 204 ms |
| `simulate_keyboard_input` | 157 ms | 763 ms |
| `get_place_info` | 248 ms | 412 ms |
| `eval_server_runtime` | 389 ms | 15 s |
| `search_assets` | 483 ms | 617 ms |
| `simulate_mouse_input` | 565 ms | 667 ms |
| `interact_ui` | 569 ms | 647 ms |
| `eval_client_runtime` | 667 ms | 3.7 s |
| `capture_screenshot` (Studio with a window) | 1.6 s | 2.9 s |
| `solo_playtest` | 4.7 s | 10 s |
| `manage_instance` | 11 s | 24 s |

The time of `execute_luau`, `eval_server_runtime` and `eval_client_runtime` holds the
time your own code runs or waits. `solo_playtest` and `manage_instance` wait for
Studio to start a playtest or open a place.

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
