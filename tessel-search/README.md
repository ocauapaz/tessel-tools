# tessel-search

Fast code search, file listing and code map for AI coding agents, in one executable: an MCP
server for Claude Code, Codex and Cursor, and a command line. It is the search core of
Tessel, a Roblox Studio agent.

- **Any folder**, git or not: it lists the files that `.gitignore`, `.ignore` and
  `.git/info/exclude` keep, parent folders' rules included.
- **Any text file**: UTF-8 (with or without a BOM) and UTF-16 with a BOM. Binary files (a NUL
  in the first 8,000 bytes) are skipped; big files are memory-mapped.
- **`git grep -P` results**: Perl-compatible regular expressions (PCRE2 with JIT), the same
  output shape (`path`, then `line:text`, `line-text` for context), `count` and `files` modes.
- **Brain page**: a local page that draws a folder's files and the links between them, and shows
  each search and change as it happens (`tessel-search brain`).
- **Code map** of Luau, Lua, TypeScript, JavaScript, Python, Rust, Go, C#, Java, C and C++:
  functions, methods, classes, types and constants with their line, and each file's imports.
- **Kept current, not rescanned**: one background process per user keeps each folder's file list,
  text and trigram lists in memory for every client, and a file watcher updates them as files
  change. A client that connects has its folder indexed at once, before its first call. An answer
  never misses a change made before the call. On an NTFS drive of this PC the call empties the
  system's own queue of changes, which has each one before the program that made it goes on, and
  writes nothing to the folder. Elsewhere it writes a cookie file and waits for the watcher to
  report it (as watchman does); in a git checkout on such a Windows drive it touches one of two
  files it keeps open in `.git` instead, and closes them, which deletes them, after 30 seconds with
  no call.
- **Short way** (Windows): the background process reads each client's requests from the client's own
  pipe and writes the answers to it, so no line is copied by the program between them.
- **What the watcher does not tell**: a change to an ignore file outside the folder, such as one in a
  folder above it; text that a program adds to a file and keeps open, until it closes it; and an
  edit through a second hard link that is outside the folder. An answer can miss these three.

## Speed

Measured on a Windows 11 PC on a 13,000-file monorepo, through the MCP server, with the CPU busy
at about 77% from other work (0.1.0 was measured at 79%):

| Call | 0.1.0, p50 / p90 | 0.2.0, p50 / p90 |
|---|---|---|
| `search` whole folder, a word | 76 / 102 ms | **3.2 / 4.2 ms** |
| `search` whole folder, `function\s+\w+Grep` | 66 / 98 ms | **6.3 / 7.4 ms** |
| `search` whole folder, a lookbehind (the slowest of 11 patterns) | | 8.5 / 9.6 ms |
| `search` one project, 2 lines of context | 40 / 57 ms | **2.4 / 3.4 ms** |
| `search` `*.luau`, count | 50 / 67 ms | **4.9 / 5.8 ms** |
| `files` whole folder | 6.4 / 9.3 ms | **1.1 / 1.4 ms** |
| `map` whole folder, with a query | 20.7 / 43.7 ms | **3.7 / 4.7 ms** |
| `links` of a file | | 0.7 / 0.9 ms |

0.3.0 waits for the watcher in 0.06 ms where 0.2.0 took 0.49 ms (p50), and answers a JSON-RPC
batch with one such wait and its searches in parallel. 0.4.0 lets a program that keeps answers of
its own ask whether they still hold (`changes`, below). 0.5.0 takes 0.40 ms where 0.4.0 took 1.18 ms
(p50 of 20 kinds of calls, one after the other with no pause, on the CPU alone), and can search on
the graphics card (below).

The first index of that folder takes about 730 ms, once for every client. As one process per
search, on the same checkout with the CPU at about 80%, `git grep -P --untracked` took
1,416 / 1,468 ms and `rg --pcre2 --hidden` 789 / 824 ms.

It is fast because it does not start a process, walk the folders or read unchanged files again,
and because it knows which blocks of a text (2 KB or more, whole lines) hold each sequence of three
characters, and so reads only those that can match. Each new text has a filter of its own until 512 of them are enough to
build those lists again. A pattern with no literal text of three characters gets no help from
either and reads every file.

The text in memory costs up to 256 MB for the one process, whatever the number of clients (8 MB
at most per file); it used 164 MB after the runs above. Files with the same text, as in two
checkouts of one repository, hold it once. It stops after 30 minutes with no client and no open
page.

## Search on the graphics card

On Windows with a strong NVIDIA card, a search of much text can run on the card. It is off until
you switch it on:

```powershell
tessel-search gpu on       # tries the card at once and says what it found
tessel-search gpu status   # the card, its memory, and how many searches it answered
tessel-search gpu off      # gives the memory back at once
```

- **What it needs**: an RTX 30 card or later with 8 GB, 250 GB/s of memory bandwidth (an RTX 4060
  has it, an RTX 3050 does not) and a driver from 580 on. Nothing else is to install. Any other PC
  keeps the search on the CPU.
- **Its memory**: at most 512 MB of the card, and never more than an eighth of it. It takes memory
  only while a quarter of the card stays free after that, and it gives all back when less than an
  eighth is free, when a program runs in full screen, on battery, when another session has the
  screen, and after 10 minutes without a search (2 on a card that draws no screen). It then starts
  again by itself at a later search. While the card is loaded, a second `tessel-search` process has
  about 160 MB of RAM. It ends with the card.
- **Which searches**: the background process gives the card what the card does faster. A search of
  little text, a pattern that is in very many lines of most files, and a folder with much text that
  no search has read yet stay on the CPU. So does each search that the card cannot answer at that
  moment.
- **Same results**: the card says in which lines a match is, or where one can be, and the CPU
  checks each line that is not certain with PCRE2. Two differences are left. PCRE2 can give up on
  a line ("match limit"), and the CPU search then ends with an error. The card needs no PCRE2 for
  most patterns, and there the answer is the true lines. And for some rare patterns, nearly all with
  an anchor or a `\b` inside a lookbehind (`(?<=\Z-?^)`), PCRE2's compiled code, which the CPU search
  uses, finds other lines than PCRE2's own interpreter. The card agrees with the interpreter.

The card runs in a process of its own, so a fault of the driver does not end the search. In these
cases the card stays off until you run `tessel-search gpu on` again, and only `gpu status` says so:

- The background process, or the whole PC, was ended while the card started (0.2 to 0.5 s): that can
  have been the card's fault, so the next process does not try it.
- The card or its driver was not good enough. After you update an old driver, run `gpu on` once.
- The background process saw three faults of the card, with less than an hour from one to the next.
  Here a new background process tries the card again too.

## Same results as ripgrep and git grep

`tests/parity.rs` checks that a search finds the same lines as `rg --pcre2 --hidden` in a folder
outside git and as `git grep -P --untracked -I` in a checkout, on a fixture with ignore files,
hidden files, a binary file, CRLF line ends, a UTF-8 BOM and UTF-16 text.
`TESSEL_SEARCH_PARITY_ROOT=<folder> cargo test --test parity` runs the ripgrep check on a real
folder too (it passes on the 14,000-file checkout above). The one difference on purpose: a UTF-8
BOM is not text, so `^import` matches the first line of a file that starts with a BOM, as in
ripgrep; `git grep` sees the BOM's bytes there. `git grep` also reads UTF-16 as binary, where
tessel-search and ripgrep decode it. And `git grep -P` loses lines that tessel-search finds where a
class can be absent and the pattern has another way (`items?[0-9]{0,2}|end` finds no `end`): a fault
of PCRE2 10.46, which tessel-search goes around.

## Install

1. Download `tessel-search.exe` (or build it: `cargo build --release`).
2. Run:

   ```powershell
   .\tessel-search.exe install
   ```

   It copies itself to `~/.tessel-search/bin` and adds the MCP server to each client it finds
   for your user: Claude Code (`~/.claude.json`), Codex (`~/.codex/config.toml`) and Cursor
   (`~/.cursor/mcp.json`). It backs up each file it changes once (`<file>.tessel-search.bak`),
   and leaves a file it cannot parse as it is. `--client claude|codex|cursor` picks the clients,
   `--dry-run` shows what it would do, and `--no-copy` points the clients at the executable where
   it is.
3. Restart the clients. Close Claude Code before the first install: it rewrites `~/.claude.json`
   while it runs. A later install, with the server already registered, needs nothing closed: it
   replaces the executable in place and stops the background process, and the clients start the
   new one. You can also add the server with Claude Code's own command:

   ```powershell
   claude mcp add --scope user tessel-search -- "$HOME\.tessel-search\bin\tessel-search.exe" mcp
   ```

`tessel-search uninstall` removes the server from the clients' files; delete
`~/.tessel-search` to remove the executable.

## MCP tools

The server works in the folder the client starts it in, or the folder `--root <folder>` names;
each call can name another folder with `root` (an absolute path). Paths in arguments and results
are relative to the root. A folder that is too wide (a drive, the home folder or one above it, a
system folder) is never indexed: the call says to give `root`. Results longer than 40,000
characters are cut at a line. A search then tells how many more files match: the exact number, or
"N or more" in a folder with more than 256 MB of text to read for it. The other tools tell how many
lines are left out.

| Tool | Arguments |
|---|---|
| `search` | `pattern` (PCRE2), `path`, `glob` (`*.rs`, `src/**/*.ts`, `*.{c,h}`; a first `/` names the root: `/*.rs`), `output` (`lines`, `count`, `files`), `context` (0 to 20), `ignore_case`, `fixed_strings`, `root` |
| `map` | `path`, `query` (symbols or files whose name holds it, any case), `glob`, `root` |
| `files` | `path`, `glob`, `root` |
| `links` | `path` (a file): what it requires and what requires it; `root` |

`tools/call` also takes `changes` (`root`), which `tools/list` does not name, because it is for a
program and not for a model. It answers a number once the watcher has reported every change made
before the call. Two equal numbers mean that nothing in the folder changed between them, `.git`
and ignored files included, so what the program worked out from the folder still holds. A folder
with no watcher gives another number each time. With `since`, an earlier number, the answer is
JSON: `count`, and `changed`, each path that changed past it, or null where they are not all
known (it keeps the last 512). In a worktree the git folder of its repository is watched too, and
its paths are named under `.git/`. With `refs: true` the answer is JSON: `count`, and `refs`, the
changes among them that can alter what git says of commits, refs and settings, which an edit of a
file does not.

## Command line

```text
tessel-search files [folder]
tessel-search search <pattern> [folder] [--count | --files] [-C <lines>]
tessel-search map [folder]
tessel-search brain [folder]   # opens the brain page
tessel-search stop             # stops the background process
tessel-search gpu on | off | status   # search on the graphics card too
```

`files`, `search` and `map` walk the folder on each run; only the background process keeps an index.

## The brain page

`tessel-search brain [folder]` opens `http://127.0.0.1:58790` in the browser. It draws the folder
as a neural network: each project is a lobe, each folder a cluster of neurons, each file a neuron,
and each `require` or `import` a fibre between two neurons. Neurons fire at random while the page
is idle. A search, a map or a file change fires its files as it happens, and the spark runs along
their fibres. The legend lists the biggest projects: a click turns the network toward one.

The page is served to this computer only: the background process listens on 127.0.0.1 and refuses
a request from any other site. `TESSEL_SEARCH_PORT` changes the port.

## Build and test

```bash
cargo build --release      # target/release/tessel-search(.exe)
bash .ci/ci.sh             # fmt, clippy (library alone and with the executable), tests
```

The library builds without the executable (`default-features = false`); Tessel's Node addon
uses it that way.

The kernels for the graphics card are `src/gpu/kernels/search.cu`. The repository also has them
compiled, as `search.ptx`, so a build needs nothing from NVIDIA. No CI has a card. After a change
to that part, on a PC with one:

```bash
cargo test --release -- --ignored --test-threads=1              # the engine, and the search with it
cargo run --release --example gpu_lab -- check                  # the kernels; its first lines say how to compile them
cargo run --release --example gpu_mcp -- target/release/tessel-search.exe <folder>
```

The last one asks two background processes the same questions, one with the card and one without,
compares the answers and prints the times. Only the background process on the default port uses
the card. `TESSEL_SEARCH_GPU_FILE`, an absolute path, names another file for the switch than
`~/.tessel-search/gpu`, and lets one on another port use the card, for tests.

## License

AGPL-3.0-or-later (`LICENSE`). The executable contains PCRE2 and Rust crates under their own
licenses: see `THIRD_PARTY_NOTICES.md`.
