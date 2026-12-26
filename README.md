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

The code tools are fast because of [tessel-search](tessel-search/README.md), a small
Rust program that keeps your folder's files in memory. The release package holds it
for Windows (x64). In a clone, or on another system, build it with
[Rust](https://rustup.rs) and put it in the package:

```bash
cd tessel-search && cargo build --release && cd ..
npm run stage:search
```

Without it every code tool still works and gives the same answers, with git: about
0.1 to 0.5 s for each search, map and git call.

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

Each call stands beside the same work done by Claude Code's own tool. Claude Code
2.1.358 with default settings made both calls in turn, half a second apart, in five
sessions, and the times are the ones it counts itself (`duration_ms` in its telemetry).
30 calls each, on a Ryzen 5 5600G with Windows 11 and Node.js 24, with other programs
open (CPU at 38 to 89%). Claude Code has no tool like `code_map`.

"With no search program" is the p50 on a system the package carries no search program for.

In this repository (about 300 files):

| Call | Tessel Tools p50 | p90 | With no search program | Claude Code tool | p50 | p90 |
|---|---|---|---|---|---|---|
| `read_file`: 40 lines | 3 ms | 4 ms | 3 ms | Read | 19 ms | 23 ms |
| `read_file`: 1,000 lines | 4 ms | 6 ms | 3 ms | Read | 19 ms | 40 ms |
| `write_file`: 200 lines | 9 ms | 15 ms | 8 ms | Write | 38 ms | 86 ms |
| `edit_file`: one replacement | 10 ms | 44 ms | 9 ms | Edit | 39 ms | 57 ms |
| `search_code`: one folder | 4 ms | 7 ms | 104 ms | Grep | 53 ms | 133 ms |
| `search_code`: the whole repository | 5 ms | 13 ms | 126 ms | Grep | 54 ms | 186 ms |
| `code_map`: find a name | 3 ms | 8 ms | 75 ms | none | | |
| `code_map`: find a name, half a second after an edit | 3 ms | 5 ms | 74 ms | none | | |
| `code_map`: outline a file | 6 ms | 11 ms | 74 ms | none | | |
| `git`: `status` | 3 ms | 6 ms | 83 ms | Bash | 252 ms | 336 ms |
| `git`: `status`, half a second after an edit | 3 ms | 6 ms | 83 ms | Bash | 253 ms | 866 ms |
| `git`: `log` | 3 ms | 6 ms | 70 ms | Bash | 221 ms | 441 ms |
| `shell`: `echo ok` | 2 ms | 3 ms | 3 ms | Bash | 122 ms | 312 ms |
| `shell`: `Get-ChildItem -Name` | 38 ms | 88 ms | 41 ms | Bash, `ls` | 185 ms | 378 ms |
| `shell`: `git log -1` | 76 ms | 206 ms | 75 ms | Bash | 246 ms | 995 ms |
| `shell`: `git status; git log; git diff` | 100 ms | 166 ms | 151 ms | Bash | 514 ms | 1.7 s |
| `shell`: `node -e "1"` | 91 ms | 152 ms | 89 ms | Bash | 259 ms | 397 ms |

In a repository of 15,000 files:

| Call | Tessel Tools p50 | p90 | With no search program | Claude Code tool | p50 | p90 |
|---|---|---|---|---|---|---|
| `search_code`: one folder | 4 ms | 34 ms | 468 ms | Grep | 139 ms | 258 ms |
| `search_code`: the whole repository | 11 ms | 40 ms | 3.9 s | Grep | 830 ms | 1.3 s |
| `code_map`: find a name | 6 ms | 32 ms | 783 ms | none | | |
| `code_map`: find a name, half a second after an edit | 7 ms | 9 ms | 722 ms | none | | |
| `code_map`: outline a file | 33 ms | 89 ms | 739 ms | none | | |
| `git`: `status` | 4 ms | 19 ms | 221 ms | Bash | 405 ms | 1.4 s |
| `git`: `status`, half a second after an edit | 3 ms | 330 ms | 204 ms | Bash | 385 ms | 1.9 s |
| `git`: `log` | 3 ms | 24 ms | 86 ms | Bash | 303 ms | 1.4 s |

- An answer of git is kept while nothing in the folder changes. After a change git is asked
  again in the background, but only the last three questions. Any other one, such as the
  `git log -1` above, waits for git, and so does a call sent right with the edit.
- The first code tool call of a session starts the search program, which reads the folder
  once (about a second for 15,000 files). Until then git answers.
- The search program stays in the background for all your sessions and ends after 30
  minutes with no client. It holds up to 256 MB of your files' text in memory.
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
