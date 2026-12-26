//! `install` and `uninstall`: copy the executable to a stable place and add (or remove) the MCP
//! server in the configuration of Claude Code, Codex and Cursor. Each file is checked whole
//! before it is written, backed up once, and replaced in one rename.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

const NAME: &str = "tessel-search";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    Claude,
    Codex,
    Cursor,
}

impl Client {
    const ALL: [Client; 3] = [Client::Claude, Client::Codex, Client::Cursor];

    fn parse(name: &str) -> Option<Client> {
        match name {
            "claude" => Some(Client::Claude),
            "codex" => Some(Client::Codex),
            "cursor" => Some(Client::Cursor),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Client::Claude => "Claude Code",
            Client::Codex => "Codex",
            Client::Cursor => "Cursor",
        }
    }

    /// The file that holds the client's MCP servers for every project.
    fn config(self, home: &Path) -> PathBuf {
        match self {
            Client::Claude => home.join(".claude.json"),
            Client::Codex => home.join(".codex").join("config.toml"),
            Client::Cursor => home.join(".cursor").join("mcp.json"),
        }
    }

    /// Whether the client looks installed for this user.
    fn present(self, home: &Path) -> bool {
        match self {
            Client::Claude => home.join(".claude.json").exists() || home.join(".claude").is_dir(),
            Client::Codex => home.join(".codex").is_dir(),
            Client::Cursor => home.join(".cursor").is_dir(),
        }
    }
}

pub struct Options {
    pub clients: Vec<Client>,
    pub dry_run: bool,
    pub copy: bool,
}

/// Reads `[--client claude|codex|cursor]... [--dry-run] [--no-copy]`.
pub fn options(args: &[String]) -> Result<Options, String> {
    let mut options = Options {
        clients: Vec::new(),
        dry_run: false,
        copy: true,
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--dry-run" => options.dry_run = true,
            "--no-copy" => options.copy = false,
            "--client" => {
                let name = rest
                    .next()
                    .ok_or("--client needs claude, codex or cursor")?;
                let client = Client::parse(name)
                    .ok_or_else(|| format!("Unknown client {name}: claude, codex or cursor"))?;
                if !options.clients.contains(&client) {
                    options.clients.push(client);
                }
            }
            other => return Err(format!("Unknown option {other}")),
        }
    }
    Ok(options)
}

/// The user's home folder.
pub fn home() -> Result<PathBuf, String> {
    let from = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let found = if cfg!(windows) {
        from("USERPROFILE").or_else(|| from("HOME"))
    } else {
        from("HOME")
    };
    found
        .map(PathBuf::from)
        .ok_or_else(|| "The home folder is not known: HOME is not set.".to_string())
}

/// Where `install` copies the executable, so the file a user downloaded can go.
pub fn installed_exe(home: &Path) -> PathBuf {
    home.join(".tessel-search")
        .join("bin")
        .join(format!("{NAME}{}", std::env::consts::EXE_SUFFIX))
}

/// What one client's step did, for the report.
fn line(client: Client, file: &Path, what: &str) -> String {
    format!("{}: {what} ({})", client.label(), file.display())
}

pub fn install(home: &Path, current_exe: &Path, options: &Options) -> Result<String, String> {
    let clients = chosen(home, options);
    if clients.is_empty() {
        return Err(
            "Found no Claude Code, Codex or Cursor for this user; name one with --client."
                .to_string(),
        );
    }
    let mut report = Vec::new();
    let exe = if options.copy {
        let target = installed_exe(home);
        if !options.dry_run && !same_file(current_exe, &target) {
            fs::create_dir_all(target.parent().expect("the target has a folder"))
                .map_err(|error| error.to_string())?;
            replace_exe(current_exe, &target)?;
        }
        report.push(format!("Executable: {}", target.display()));
        target
    } else {
        current_exe.to_path_buf()
    };
    let command = exe.to_string_lossy().to_string();
    for client in clients {
        let file = client.config(home);
        let changed = match client {
            Client::Claude => edit_json(&file, options.dry_run, |config| {
                add_json(config, &command, true)
            })?,
            Client::Cursor => edit_json(&file, options.dry_run, |config| {
                add_json(config, &command, false)
            })?,
            Client::Codex => edit_text(&file, options.dry_run, |text| add_toml(text, &command))?,
        };
        report.push(line(
            client,
            &file,
            if changed { "added" } else { "already set" },
        ));
    }
    report.push("Restart the clients so they start the server.".to_string());
    if options.dry_run {
        report.push("Dry run: nothing was written.".to_string());
    }
    Ok(report.join("\n"))
}

/// Puts the new executable in place of the old one. Windows refuses to write over a program that
/// runs, and lets it be renamed: the old one steps aside and is deleted by a later install.
fn replace_exe(new: &Path, target: &Path) -> Result<(), String> {
    let failed = |error: std::io::Error| {
        format!(
            "Could not copy the executable to {}: {error}.",
            target.display()
        )
    };
    let coming = target.with_extension("new");
    fs::copy(new, &coming).map_err(failed)?;
    if target.exists() {
        let aside = |n: u32| target.with_extension(format!("old-{n}"));
        let free = (0..1000).map(aside).find(|old| {
            // One that still runs stays until it has ended.
            let _ = fs::remove_file(old);
            !old.exists()
        });
        let free = free.ok_or_else(|| failed(std::io::ErrorKind::AlreadyExists.into()))?;
        fs::rename(target, free).map_err(failed)?;
    }
    fs::rename(&coming, target).map_err(failed)
}

pub fn uninstall(home: &Path, options: &Options) -> Result<String, String> {
    let mut report = Vec::new();
    for client in chosen(home, options) {
        let file = client.config(home);
        if !file.exists() {
            continue;
        }
        let changed = match client {
            Client::Claude | Client::Cursor => edit_json(&file, options.dry_run, remove_json)?,
            Client::Codex => edit_text(&file, options.dry_run, |text| {
                let kept = remove_toml(text);
                (kept != text).then_some(kept)
            })?,
        };
        report.push(line(
            client,
            &file,
            if changed { "removed" } else { "not set" },
        ));
    }
    if report.is_empty() {
        report.push("No client had the server.".to_string());
    }
    if options.dry_run {
        report.push("Dry run: nothing was written.".to_string());
    }
    Ok(report.join("\n"))
}

fn chosen(home: &Path, options: &Options) -> Vec<Client> {
    if options.clients.is_empty() {
        Client::ALL
            .into_iter()
            .filter(|client| client.present(home))
            .collect()
    } else {
        options.clients.clone()
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The server's entry in a JSON config: Claude Code's names its transport.
fn entry(command: &str, typed: bool) -> Value {
    let mut entry = Map::new();
    if typed {
        entry.insert("type".to_string(), json!("stdio"));
    }
    entry.insert("command".to_string(), json!(command));
    entry.insert("args".to_string(), json!(["mcp"]));
    Value::Object(entry)
}

/// Sets `mcpServers.tessel-search`; None when it already holds the same entry.
fn add_json(config: &mut Value, command: &str, typed: bool) -> Result<bool, String> {
    let Some(object) = config.as_object_mut() else {
        return Err("The file does not hold a JSON object.".to_string());
    };
    let servers = object
        .entry("mcpServers")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(servers) = servers.as_object_mut() else {
        return Err("Its mcpServers is not an object.".to_string());
    };
    let wanted = entry(command, typed);
    if servers.get(NAME) == Some(&wanted) {
        return Ok(false);
    }
    servers.insert(NAME.to_string(), wanted);
    Ok(true)
}

fn remove_json(config: &mut Value) -> Result<bool, String> {
    Ok(config
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .is_some_and(|servers| servers.remove(NAME).is_some()))
}

/// Reads a JSON file (none or empty is `{}`), lets `change` edit it, and writes it back when it
/// changed. A file that does not parse is left as it is.
fn edit_json(
    file: &Path,
    dry_run: bool,
    change: impl FnOnce(&mut Value) -> Result<bool, String>,
) -> Result<bool, String> {
    let text = read(file)?;
    let mut config: Value = if text.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|error| {
            format!(
                "{} is not valid JSON ({error}); it was not changed.",
                file.display()
            )
        })?
    };
    let changed = change(&mut config).map_err(|error| format!("{}: {error}", file.display()))?;
    if changed && !dry_run {
        let mut written =
            serde_json::to_string_pretty(&config).map_err(|error| error.to_string())?;
        written.push('\n');
        write(file, &written)?;
    }
    Ok(changed)
}

fn edit_text(
    file: &Path,
    dry_run: bool,
    change: impl FnOnce(&str) -> Option<String>,
) -> Result<bool, String> {
    let text = read(file)?;
    let Some(written) = change(&text) else {
        return Ok(false);
    };
    if !dry_run {
        write(file, &written)?;
    }
    Ok(true)
}

fn read(file: &Path) -> Result<String, String> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(format!("Could not read {}: {error}", file.display())),
    }
}

/// Backs the file up once (`<file>.tessel-search.bak`), then replaces it in one rename.
fn write(file: &Path, text: &str) -> Result<(), String> {
    let folder = file.parent().expect("a config file has a folder");
    fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    let name = file
        .file_name()
        .expect("a config file has a name")
        .to_string_lossy();
    let backup = folder.join(format!("{name}.{NAME}.bak"));
    if file.exists() && !backup.exists() {
        fs::copy(file, &backup)
            .map_err(|error| format!("Could not back up {}: {error}", file.display()))?;
    }
    let temporary = folder.join(format!("{name}.{NAME}.tmp"));
    fs::write(&temporary, text)
        .and_then(|()| fs::rename(&temporary, file))
        .map_err(|error| {
            let _ = fs::remove_file(&temporary);
            format!("Could not write {}: {error}", file.display())
        })
}

const TOML_HEADER: &str = "[mcp_servers.tessel-search]";

/// Whether a TOML line opens the server's table or one of its sub-tables.
fn our_table(line: &str) -> bool {
    let line = line.trim();
    line == TOML_HEADER
        || line.starts_with("[mcp_servers.tessel-search.")
        || line == "[mcp_servers.\"tessel-search\"]"
        || line.starts_with("[mcp_servers.\"tessel-search\".")
}

/// The text without the server's tables.
fn remove_toml(text: &str) -> String {
    let mut kept = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            inside = our_table(trimmed);
        }
        if !inside {
            kept.push(line);
        }
    }
    while kept.last().is_some_and(|line| line.trim().is_empty()) {
        kept.pop();
    }
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// The text with the server's table at its end; None when it already holds that table.
fn add_toml(text: &str, command: &str) -> Option<String> {
    // A TOML literal string holds a Windows path as it is; one with a quote needs a basic string.
    let quoted = if command.contains('\'') {
        format!("\"{}\"", command.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        format!("'{command}'")
    };
    let table = format!("{TOML_HEADER}\ncommand = {quoted}\nargs = [\"mcp\"]\n");
    let rest = remove_toml(text);
    let written = if rest.is_empty() {
        table
    } else {
        format!("{rest}\n{table}")
    };
    (written.replace("\r\n", "\n") != text.replace("\r\n", "\n")).then_some(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Home {
            let root = std::env::temp_dir()
                .join(format!("tessel-search-home-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).expect("home");
            Home(root)
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn all(copy: bool) -> Options {
        Options {
            clients: Vec::new(),
            dry_run: false,
            copy,
        }
    }

    #[test]
    fn install_adds_the_server_to_each_client_found_and_keeps_the_rest() {
        let home = Home::new("install");
        let exe = home.0.join("download").join("tessel-search.exe");
        fs::create_dir_all(exe.parent().expect("folder")).expect("folder");
        fs::write(&exe, b"exe").expect("exe");
        fs::write(
            home.0.join(".claude.json"),
            r#"{"numStartups":3,"mcpServers":{"other":{"command":"x"}}}"#,
        )
        .expect("claude");
        fs::create_dir_all(home.0.join(".codex")).expect("codex");
        fs::write(
            home.0.join(".codex/config.toml"),
            "model = \"o3\"\n\n[mcp_servers.other]\ncommand = \"y\"\n",
        )
        .expect("codex");

        let report = install(&home.0, &exe, &all(true)).expect("install");
        assert!(report.contains("Claude Code: added"), "{report}");
        assert!(report.contains("Codex: added"), "{report}");
        assert!(!report.contains("Cursor"), "{report}");
        let target = installed_exe(&home.0);
        assert_eq!(fs::read(&target).expect("copied"), b"exe");
        let command = target.to_string_lossy().to_string();

        let claude: Value =
            serde_json::from_str(&fs::read_to_string(home.0.join(".claude.json")).expect("read"))
                .expect("json");
        assert_eq!(claude["numStartups"], 3);
        assert_eq!(claude["mcpServers"]["other"]["command"], "x");
        assert_eq!(
            claude["mcpServers"]["tessel-search"],
            json!({ "type": "stdio", "command": command, "args": ["mcp"] })
        );
        assert!(home.0.join(".claude.json.tessel-search.bak").exists());
        let codex = fs::read_to_string(home.0.join(".codex/config.toml")).expect("read");
        assert_eq!(
            codex,
            format!("model = \"o3\"\n\n[mcp_servers.other]\ncommand = \"y\"\n\n[mcp_servers.tessel-search]\ncommand = '{command}'\nargs = [\"mcp\"]\n")
        );

        // A second install changes nothing; uninstall takes out only the server.
        let again = install(&home.0, &exe, &all(true)).expect("install");
        assert!(again.contains("Claude Code: already set"), "{again}");
        assert!(again.contains("Codex: already set"), "{again}");
        let removed = uninstall(&home.0, &all(true)).expect("uninstall");
        assert!(removed.contains("Claude Code: removed"), "{removed}");
        let codex = fs::read_to_string(home.0.join(".codex/config.toml")).expect("read");
        assert_eq!(
            codex,
            "model = \"o3\"\n\n[mcp_servers.other]\ncommand = \"y\"\n"
        );
        let claude: Value =
            serde_json::from_str(&fs::read_to_string(home.0.join(".claude.json")).expect("read"))
                .expect("json");
        assert!(claude["mcpServers"].get("tessel-search").is_none());
        assert_eq!(claude["mcpServers"]["other"]["command"], "x");
    }

    #[test]
    fn a_named_client_gets_a_new_config_and_a_broken_one_is_left_alone() {
        let home = Home::new("named");
        let exe = home.0.join("tessel-search.exe");
        fs::write(&exe, b"exe").expect("exe");
        let cursor = Options {
            clients: vec![Client::Cursor],
            dry_run: false,
            copy: false,
        };
        install(&home.0, &exe, &cursor).expect("install");
        let written: Value = serde_json::from_str(
            &fs::read_to_string(home.0.join(".cursor/mcp.json")).expect("read"),
        )
        .expect("json");
        assert_eq!(
            written["mcpServers"]["tessel-search"]["command"],
            exe.to_string_lossy().as_ref()
        );

        fs::write(home.0.join(".cursor/mcp.json"), "{ broken").expect("broken");
        let error = install(&home.0, &exe, &cursor).expect_err("an error");
        assert!(error.contains("is not valid JSON"), "{error}");
        assert_eq!(
            fs::read_to_string(home.0.join(".cursor/mcp.json")).expect("read"),
            "{ broken"
        );
    }

    #[test]
    fn an_update_takes_the_place_of_a_program_that_runs() {
        let home = Home::new("update");
        let target = home
            .0
            .join(format!("sleeper{}", std::env::consts::EXE_SUFFIX));
        fs::copy(std::env::current_exe().expect("exe"), &target).expect("copy");
        let mut running = std::process::Command::new(&target)
            .args([
                "--exact",
                "install::tests::sleeps_when_asked",
                "--nocapture",
            ])
            .env("TESSEL_SEARCH_TEST_SLEEP", "1")
            .spawn()
            .expect("start");
        let new = home.0.join("new-version");
        fs::write(&new, b"new").expect("new");
        let replaced = replace_exe(&new, &target);
        let _ = running.kill();
        let _ = running.wait();
        replaced.expect("replace");
        assert_eq!(fs::read(&target).expect("read"), b"new");
        fs::write(&new, b"newer").expect("new");
        replace_exe(&new, &target).expect("replace again");
        assert_eq!(fs::read(&target).expect("read"), b"newer");
    }

    /// The program the test above runs; nothing in a normal run.
    #[test]
    fn sleeps_when_asked() {
        if std::env::var_os("TESSEL_SEARCH_TEST_SLEEP").is_some() {
            std::thread::sleep(std::time::Duration::from_secs(20));
        }
    }

    #[test]
    fn a_dry_run_writes_nothing_and_no_client_is_an_error() {
        let home = Home::new("dry");
        let exe = home.0.join("tessel-search.exe");
        fs::write(&exe, b"exe").expect("exe");
        assert!(install(&home.0, &exe, &all(true)).is_err());
        fs::create_dir_all(home.0.join(".cursor")).expect("cursor");
        let dry = Options {
            clients: Vec::new(),
            dry_run: true,
            copy: true,
        };
        let report = install(&home.0, &exe, &dry).expect("install");
        assert!(report.contains("Cursor: added"), "{report}");
        assert!(!home.0.join(".cursor/mcp.json").exists());
        assert!(!installed_exe(&home.0).exists());
    }

    #[test]
    fn codex_tables_and_sub_tables_of_the_server_are_replaced() {
        let text = "[mcp_servers.tessel-search]\ncommand = 'old'\n[mcp_servers.tessel-search.env]\nA = \"1\"\n[profiles.x]\nmodel = \"y\"\n";
        assert_eq!(remove_toml(text), "[profiles.x]\nmodel = \"y\"\n");
        let added = add_toml(text, "C:\\Tools\\it's\\tessel-search.exe").expect("changed");
        assert!(added.ends_with(
            "[mcp_servers.tessel-search]\ncommand = \"C:\\\\Tools\\\\it's\\\\tessel-search.exe\"\nargs = [\"mcp\"]\n"
        ));
        assert!(add_toml(&added, "C:\\Tools\\it's\\tessel-search.exe").is_none());
    }
}
