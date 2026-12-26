//! Starting the background process so that it outlives the client that started it.

use std::process::{Command, Stdio};

/// Starts this executable as the background process, with no window and none of our handles.
pub fn start_background() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut command = Command::new(&exe);
    command
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(folder) = exe.parent() {
        // Not the client's folder, which the process would keep open.
        command.current_dir(folder);
    }
    detached(&mut command).map_err(|error| {
        format!(
            "Could not start {} in the background: {error}",
            exe.display()
        )
    })
}

#[cfg(windows)]
fn detached(command: &mut Command) -> std::io::Result<()> {
    use std::os::windows::io::{AsRawHandle, RawHandle};
    use std::os::windows::process::CommandExt;

    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const HANDLE_FLAG_INHERIT: u32 = 1;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetHandleInformation(handle: RawHandle, mask: u32, flags: u32) -> i32;
    }

    // A client that waits for our output to end would wait for the background process too, if it
    // inherited our end of the pipes.
    for handle in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        // SAFETY: a standard handle of this process; one that is not valid only fails the call.
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    }
    let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    // Out of the client's job, which can end every process in it with the client. A job that
    // refuses that starts it inside.
    command
        .creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .or_else(|_| command.creation_flags(flags).spawn())
        .map(drop)
}

#[cfg(unix)]
fn detached(command: &mut Command) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    command.process_group(0).spawn().map(drop)
}

/// Puts this process ahead of the machine's batch work: its work comes in bursts of a few
/// milliseconds that someone waits for, and a build on every core made each wait many times longer.
pub fn answer_first() {
    #[cfg(windows)]
    {
        use std::os::windows::io::RawHandle;

        const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x0000_8000;

        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> RawHandle;
            fn SetPriorityClass(process: RawHandle, class: u32) -> i32;
        }
        // SAFETY: the pseudo handle of this process is always valid, and needs no closing.
        unsafe { SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) };
    }
}

/// Opens an address in the user's browser.
pub fn open_browser(address: &str) -> Result<(), String> {
    let mut command = if cfg!(windows) {
        let mut command = Command::new("rundll32");
        command.arg("url.dll,FileProtocolHandler");
        command
    } else if cfg!(target_os = "macos") {
        Command::new("open")
    } else {
        Command::new("xdg-open")
    };
    command
        .arg(address)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|error| format!("Could not open a browser: {error}. Open {address} yourself."))
}
