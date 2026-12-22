# Connect the Tessel Studio bridge

This project is installed from the repository checkout. Do not install the
published `@chrrxs/robloxstudio-mcp` package or its Creator Store plugin; those
belong to a different project and may not match this server.

Tessel installs no Studio plugin. The bridge reaches Studio through Studio's
built-in MCP server: it sends its runtime chunk (`studio-plugin/TesselRuntime.luau`)
to each DataModel with the built-in `execute_luau`, and runs every Studio
operation there. Tessel removes the retired `BrogerPlugin.rbxmx` from Studio's
Plugins folder when its bridge starts.

## Build

Node.js 20 or newer is required. From the repository root:

```bash
npm install
npm run build:all
```

## Turn on Studio's MCP server

1. Open Roblox Studio and a place.
2. In the Assistant settings, turn on Studio's MCP server.
3. Keep Studio open. The bridge finds every open Studio through that server.

The bridge reads the server's address (`ws://127.0.0.1:13469/proxy`, or
`MCP_PROXY_HTTP_PORT`) and its token file
(`%LOCALAPPDATA%\Roblox\StudioMCP\auth.token`) on Windows. Other systems are not
supported yet.

## Connect an MCP client

The MCP client starts the Node server over stdio. Replace the example path with
the absolute path to your checkout.

### Codex CLI

```powershell
codex mcp add robloxstudio -- node C:\path\to\Tessel\packages\robloxstudio-mcp\dist\index.js
```

### Claude Code

```powershell
claude mcp add robloxstudio -- node C:\path\to\Tessel\packages\robloxstudio-mcp\dist\index.js
```

### JSON-configured clients

```json
{
  "mcpServers": {
    "robloxstudio-mcp": {
      "command": "node",
      "args": [
        "C:\\path\\to\\Tessel\\packages\\robloxstudio-mcp\\dist\\index.js"
      ]
    }
  }
}
```

Use an absolute Node executable path if the client cannot resolve `node`;
`where.exe node` on Windows prints it.

Add `--rojo-project <path>` (or set `TESSEL_ROJO_PROJECT`) to link the
connected place to a Rojo project automatically. See [Linking automatically
from an MCP client](../docs/rojo.md#linking-automatically-from-an-mcp-client).

[The Studio MCP server](../docs/mcp-server.md) lists what the tools can do.

## Verify

1. Start the MCP client.
2. Ask the client to call `get_connected_instances`.
3. Confirm that the result lists the open place.

## Optional: allow third-party Creator Store assets

To preview or insert public Creator Store assets that you do not own, enable
**Allow Loading Third Party Assets** under **Game Settings > Security**. Roblox
disables this setting by default.

## Limits

- While a playtest runs, Tessel reads the Edit DataModel but does not change it:
  stop the playtest before an edit operation. A Studio older than 0.752 cannot
  read it either.
- Breakpoints that Tessel sets stay in the bridge's memory only.

## Troubleshooting

### No Studio is connected

- Confirm that Studio is open and that its MCP server is on.
- Read the bridge log for a `[studio-native]` line. It says why the bridge
  cannot reach Studio: no token file, or nothing listens on the port.
- Confirm that the MCP client runs the local `dist/index.js`, not an npm package.
- Rebuild with `npm run build:all` and restart the MCP client.

### Playtest starts, but its server and client never connect

The bridge registers a playtest's peers itself, as `server` and a `client-N` for
each player, from the DataModels that Studio's MCP server lists. The bridge log
has a `[studio-peer]` line for every peer that registers and a
`[studio-peer-rejected]` line for every one it refuses. Quote those lines when
you report a problem. In Tessel, **Copy diagnostics** (under Roblox Studio at the
top right, or in Settings > App) copies the end of that log with Tessel's
version and the bridge's state, and **Show bridge log** opens the file.

## Security and configuration

The bridge binds to `127.0.0.1:58751` by default. Its write tools can modify the
open place. See the [configuration guide](../docs/configuration.md) for
authentication, custom ports, and network settings.