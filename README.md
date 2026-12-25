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

The time from the request to the whole answer. p50 is the middle call; 9 of 10 calls
are faster than p90. Your computer and your project change the numbers.

### Code tools

Version 3.2.0. Each call stands beside the same work done by Claude Code's own tool.
Claude Code 2.1.358 with default settings made both calls in turn, half a second
apart, in five sessions, and the times are the ones it counts itself (`duration_ms`
in its telemetry). 30 calls each, on a Ryzen 5 5600G with Windows 11 and Node.js 24,
with other programs open (CPU at 9 to 89%). Claude Code has no tool like `code_map`.

In this repository (282 files):

| Call | Tessel Tools p50 | p90 | Claude Code tool | p50 | p90 |
|---|---|---|---|---|---|
| `read_file`: 40 lines | 3 ms | 5 ms | Read | 17 ms | 33 ms |
| `read_file`: 1,000 lines | 3 ms | 5 ms | Read | 17 ms | 34 ms |
| `write_file`: 200 lines | 8 ms | 17 ms | Write | 33 ms | 80 ms |
| `edit_file`: one replacement | 9 ms | 18 ms | Edit | 32 ms | 60 ms |
| `search_code`: one folder | 97 ms | 185 ms | Grep | 50 ms | 77 ms |
| `search_code`: the whole repository | 114 ms | 202 ms | Grep | 49 ms | 96 ms |
| `code_map`: find a name | 65 ms | 119 ms | none | | |
| `code_map`: outline a file | 72 ms | 122 ms | none | | |
| `git`: `status` | 74 ms | 131 ms | Bash | 219 ms | 569 ms |
| `git`: `log` | 64 ms | 116 ms | Bash | 202 ms | 470 ms |
| `shell`: `echo ok` | 2 ms | 4 ms | Bash | 110 ms | 162 ms |
| `shell`: `Get-ChildItem -Name` | 38 ms | 71 ms | Bash, `ls` | 177 ms | 339 ms |
| `shell`: `git log -1` | 65 ms | 143 ms | Bash | 206 ms | 450 ms |
| `shell`: `git status; git log; git diff` | 119 ms | 249 ms | Bash | 409 ms | 953 ms |
| `shell`: `node -e "1"` | 84 ms | 151 ms | Bash | 228 ms | 437 ms |

In a repository of 15,000 files:

| Call | Tessel Tools p50 | p90 | Claude Code tool | p50 | p90 |
|---|---|---|---|---|---|
| `search_code`: one folder | 180 ms | 394 ms | Grep | 70 ms | 141 ms |
| `search_code`: the whole repository | 3.8 s | 7.9 s | Grep | 830 ms | 1.3 s |
| `code_map`: find a name | 351 ms | 798 ms | none | | |
| `git`: `status` | 151 ms | 322 ms | Bash | 310 ms | 661 ms |

- Claude Code's Grep is faster than `search_code`, which asks git grep. Give `search_code`
  a `path` in a large repository: it is many times faster.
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
