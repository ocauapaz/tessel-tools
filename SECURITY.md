# Security

Tessel Tools lets an AI agent change a Roblox place, run Luau in Studio, change
files and run shell commands. Reports about anything that lets it do more than
the user approved are welcome, for example:

- a file tool reaching a path outside its root folder, or inside `.git`;
- a way for another program or a web page to drive the local HTTP bridge;
- a refused shell command that still runs.

## Known limitations

- Studio's built-in MCP server and the bridge trust programs that already run
  as you on the same computer.
- The command rules of `shell` guard against an agent's mistakes; they are not
  a sandbox. Turn the tool off with `--no-shell` when you do not want it.

## Reporting

Report vulnerabilities privately with GitHub's **Report a vulnerability**
button on this repository's Security tab, not in a public issue. Include the
version, the steps to reproduce, and what an attacker gains.
