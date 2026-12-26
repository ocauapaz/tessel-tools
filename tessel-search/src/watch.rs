//! The changes of a folder, read by the thread that asks for them.
//!
//! Windows puts the report of a change in the watch's queue before the call that made the change
//! returns. Only the thread that asks empties this queue, so once it is empty every change made before
//! the question is known: nothing is written to the folder, and no other thread has to wake first. An
//! empty queue takes half a microsecond, where a marker took 100 and a cookie file 500.
//!
//! This holds for a drive of this machine alone (a network drive reports later), it was proven on NTFS,
//! and a driver between the two can hold reports back: so a watch opens only on NTFS and only where two
//! changes made at its start show at once. Elsewhere the index keeps to its cookies.

#[cfg(not(windows))]
pub use elsewhere::Watch;
#[cfg(windows)]
pub use native::Watch;

/// A path that changed.
#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    /// From the watched folder, with `/` separators.
    pub path: String,
    /// Made, removed or renamed; else the content or the times of a file changed, or a folder's.
    pub made: bool,
}

/// The reports in a buffer of `FILE_NOTIFY_EXTENDED_INFORMATION` records.
#[cfg(any(windows, test))]
fn reports(mut buffer: &[u8]) -> Vec<Report> {
    const ACTION: usize = 4;
    const NAME_LENGTH: usize = 80;
    const NAME: usize = 84;
    const MODIFIED: u32 = 3;
    let mut found = Vec::new();
    let number = |record: &[u8], at: usize| {
        let bytes = record.get(at..at + 4)?;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    while let (Some(next), Some(action), Some(length)) = (
        number(buffer, 0),
        number(buffer, ACTION),
        number(buffer, NAME_LENGTH),
    ) {
        let name = buffer.get(NAME..NAME + length as usize).unwrap_or(&[]);
        let units = name.as_chunks::<2>().0.iter();
        let units = units.map(|pair| match u16::from_le_bytes(*pair) {
            0x5C => 0x2F,
            unit => unit,
        });
        found.push(Report {
            path: String::from_utf16_lossy(&units.collect::<Vec<u16>>()),
            made: action != MODIFIED,
        });
        match buffer.get(next as usize..) {
            Some(rest) if next > 0 => buffer = rest,
            _ => break,
        }
    }
    found
}

#[cfg(not(windows))]
mod elsewhere {
    use super::Report;
    use std::path::Path;

    /// There is none: the index asks its watcher.
    pub enum Watch {}

    impl Watch {
        pub fn open(_root: &Path, _probe_in: &Path) -> Option<Watch> {
            None
        }

        pub fn drain(&mut self, _each: impl FnMut(Report)) -> bool {
            match *self {}
        }

        pub fn ended(&self) -> bool {
            match *self {}
        }
    }
}

#[cfg(windows)]
mod native {
    use std::ffi::c_void;
    use std::fs::{File, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::path::Path;
    use std::ptr::{null, null_mut};

    use super::{reports, Report};
    use crate::index::comparable;
    use crate::walk::COOKIE_PREFIX;

    #[repr(C)]
    #[derive(Default)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u64,
        event: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateIoCompletionPort(
            file: RawHandle,
            port: RawHandle,
            key: usize,
            running: u32,
        ) -> RawHandle;
        fn GetQueuedCompletionStatus(
            port: RawHandle,
            bytes: *mut u32,
            key: *mut usize,
            overlapped: *mut *mut Overlapped,
            milliseconds: u32,
        ) -> i32;
        fn ReadDirectoryChangesExW(
            folder: RawHandle,
            buffer: *mut c_void,
            length: u32,
            subtree: i32,
            filter: u32,
            bytes: *mut u32,
            overlapped: *mut Overlapped,
            routine: *const c_void,
            class: u32,
        ) -> i32;
        fn GetFileInformationByHandleEx(
            file: RawHandle,
            class: u32,
            into: *mut c_void,
            length: u32,
        ) -> i32;
        fn GetFinalPathNameByHandleW(
            file: RawHandle,
            path: *mut u16,
            length: u32,
            flags: u32,
        ) -> u32;
        fn GetVolumeInformationByHandleW(
            file: RawHandle,
            name: *mut u16,
            name_length: u32,
            serial: *mut u32,
            component: *mut u32,
            flags: *mut u32,
            system: *mut u16,
            system_length: u32,
        ) -> i32;
    }

    /// Room for some thousand reports. The system keeps as much for those that come between two reads.
    const BUFFER_BYTES: usize = 256 * 1024;

    /// What the system writes to while a read is open, so it stays in one place.
    struct Read {
        overlapped: Overlapped,
        buffer: Box<[u64]>,
    }

    pub struct Watch {
        /// None only while it is dropped.
        folder: Option<File>,
        port: OwnedHandle,
        read: Option<Box<Read>>,
        /// The folder's name when it was opened, as `name_of` gives it.
        name: Vec<u16>,
        ended: bool,
    }

    // SAFETY: the pointers in it are to its own box; one thread at a time has it.
    unsafe impl Send for Watch {}

    /// The path of an open folder without its drive: it follows a rename, and the end of the folder too.
    fn name_of(folder: &File, longest: usize) -> Option<Vec<u16>> {
        const FILE_NAME_INFO: u32 = 2;
        // The length in bytes, then the name.
        let mut found = vec![0u32; 1 + longest.div_ceil(2)];
        // SAFETY: the buffer is as long as it says.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                folder.as_raw_handle(),
                FILE_NAME_INFO,
                found.as_mut_ptr().cast(),
                (found.len() * 4) as u32,
            )
        };
        if ok == 0 {
            return None;
        }
        let units = found[1..]
            .iter()
            .flat_map(|two| [*two as u16, (two >> 16) as u16]);
        Some(units.take(found[0] as usize / 2).collect())
    }

    /// Whether the folder is on NTFS in this machine, under the very path that was asked for: not
    /// through a link, a network share or a short name, where that path could come to mean another one.
    fn is_plain(folder: &File, root: &Path) -> bool {
        let mut system = [0u16; 16];
        let mut path = [0u16; 1024];
        // SAFETY: each buffer is as long as it says, and what is null is optional.
        let (known, length) = unsafe {
            (
                GetVolumeInformationByHandleW(
                    folder.as_raw_handle(),
                    null_mut(),
                    0,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    system.as_mut_ptr(),
                    system.len() as u32,
                ),
                GetFinalPathNameByHandleW(
                    folder.as_raw_handle(),
                    path.as_mut_ptr(),
                    path.len() as u32,
                    0,
                ) as usize,
            )
        };
        let system = String::from_utf16_lossy(&system);
        let path = String::from_utf16_lossy(path.get(..length).unwrap_or(&[]));
        let path = path.strip_prefix(r"\\?\").unwrap_or("");
        // A path that `canonicalize` gave has that start too.
        let asked = root.to_str().unwrap_or("");
        let asked = asked.strip_prefix(r"\\?\").unwrap_or(asked);
        known != 0
            && system.trim_end_matches('\0') == "NTFS"
            && comparable(Path::new(path)) == comparable(Path::new(asked))
    }

    impl Watch {
        /// Starts to watch `root`, and makes and deletes something in `probe_in`, it or a folder in it, to see that
        /// both are reported at once. None where they are not, or where it cannot know.
        pub fn open(root: &Path, probe_in: &Path) -> Option<Watch> {
            const FILE_LIST_DIRECTORY: u32 = 1;
            const SHARE_ALL: u32 = 7;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
            // The port gives a report to no thread while this many others that it gave one to still
            // run: with one, a question found it empty while a report waited in it.
            const ANY_NUMBER_OF_THREADS: u32 = 1 << 16;

            let folder = OpenOptions::new()
                .access_mode(FILE_LIST_DIRECTORY)
                .share_mode(SHARE_ALL)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED)
                .open(root)
                .ok()?;
            if !is_plain(&folder, root) {
                return None;
            }
            let name = name_of(&folder, 32 * 1024)?;
            // SAFETY: the folder is open, for overlapped calls.
            let port = unsafe {
                CreateIoCompletionPort(folder.as_raw_handle(), null_mut(), 0, ANY_NUMBER_OF_THREADS)
            };
            if port.is_null() {
                return None;
            }
            let mut watch = Watch {
                folder: Some(folder),
                // SAFETY: just made, and owned by nothing else.
                port: unsafe { OwnedHandle::from_raw_handle(port) },
                read: Some(Box::new(Read {
                    overlapped: Overlapped::default(),
                    buffer: vec![0; BUFFER_BYTES / 8].into(),
                })),
                name,
                ended: false,
            };
            watch.listen();
            let probe = format!("{COOKIE_PREFIX}{}-probe", std::process::id());
            let place = probe_in.join(&probe);
            let mut shows = |change: std::io::Result<()>| {
                let mut shown = false;
                let whole = watch.drain(|report| shown |= report.path.ends_with(&probe));
                change.is_ok() && whole && shown
            };
            // In the root itself an empty folder: a `git status` that runs now lists none.
            let at_once = if probe_in == root {
                shows(std::fs::create_dir(&place)) & shows(std::fs::remove_dir(&place))
            } else {
                shows(std::fs::write(&place, b"")) & shows(std::fs::remove_file(&place))
            };
            at_once.then_some(watch)
        }

        /// Asks for the next reports.
        fn listen(&mut self) {
            // Names of files and folders, attributes, sizes, and the times of writes and of creation.
            const FILTER: u32 = 0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x40;
            const EXTENDED: u32 = 2;
            let (Some(folder), Some(read)) = (&self.folder, &mut self.read) else {
                return;
            };
            read.overlapped = Overlapped::default();
            let mut bytes = 0;
            // SAFETY: the box stays until the read has ended, and only one read is open at a time. A
            // read of a handle with a port goes on when the thread that asked for it ends.
            let ok = unsafe {
                ReadDirectoryChangesExW(
                    folder.as_raw_handle(),
                    read.buffer.as_mut_ptr().cast(),
                    BUFFER_BYTES as u32,
                    1,
                    FILTER,
                    &mut bytes,
                    &mut read.overlapped,
                    null(),
                    EXTENDED,
                )
            };
            self.ended = ok == 0;
        }

        /// The bytes of a read that has ended, waited for as long as `milliseconds`. None when there is
        /// none; 0 for one that failed, or that lost reports.
        fn next(&self, milliseconds: u32) -> Option<usize> {
            let (mut bytes, mut key, mut done) = (0, 0, null_mut());
            // SAFETY: the port is open, and each pointer is to a value of its type.
            let ok = unsafe {
                GetQueuedCompletionStatus(
                    self.port.as_raw_handle(),
                    &mut bytes,
                    &mut key,
                    &mut done,
                    milliseconds,
                )
            };
            (!done.is_null()).then_some(if ok == 0 { 0 } else { bytes as usize })
        }

        /// Hands on each change made since the last call. False when there can be others: reports were
        /// lost, or the folder is no longer the one at its path.
        pub fn drain(&mut self, mut each: impl FnMut(Report)) -> bool {
            let folder = self.folder.as_ref();
            let name = folder.and_then(|folder| name_of(folder, self.name.len() + 2));
            self.ended |= name.as_ref() != Some(&self.name);
            let mut whole = true;
            while !self.ended {
                let Some(bytes) = self.next(0) else {
                    return whole;
                };
                whole &= bytes > 0;
                if let Some(read) = &self.read {
                    // SAFETY: the read has ended, and wrote this many bytes.
                    let written = unsafe {
                        std::slice::from_raw_parts(read.buffer.as_ptr().cast::<u8>(), bytes)
                    };
                    reports(written).into_iter().for_each(&mut each);
                }
                self.listen();
            }
            false
        }

        /// Whether it will never report again.
        pub fn ended(&self) -> bool {
            self.ended
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            const LONG_ENOUGH: u32 = 10_000;
            let listens = !self.ended;
            // Its end ends the read, whose buffer must stay until then.
            self.folder = None;
            if listens && self.next(LONG_ENOUGH).is_none() {
                std::mem::forget(self.read.take());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record as the system writes it, with the offset of the next one.
    fn record(next: u32, action: u32, name: &str) -> Vec<u8> {
        let mut bytes = vec![0; 84];
        bytes[0..4].copy_from_slice(&next.to_le_bytes());
        bytes[4..8].copy_from_slice(&action.to_le_bytes());
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        bytes[80..84].copy_from_slice(&(name.len() as u32).to_le_bytes());
        bytes.extend(name);
        bytes
    }

    #[test]
    fn each_record_of_a_buffer_is_a_report() {
        let of = |path: &str, made: bool| Report {
            path: path.to_string(),
            made,
        };
        let mut buffer = record(104, 1, "src\\a.rs");
        buffer.resize(104, 0);
        buffer.extend(record(96, 3, "ç.md"));
        buffer.resize(200, 0);
        buffer.extend(record(0, 4, "b"));
        assert_eq!(
            reports(&buffer),
            [of("src/a.rs", true), of("ç.md", false), of("b", true)]
        );
        assert_eq!(reports(&[]), []);
        assert_eq!(reports(&buffer[..60]), []);
    }
}
