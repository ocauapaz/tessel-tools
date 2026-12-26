//! The files git tracks, each with its size and time as the file itself has them.
//!
//! Windows reports a write to a file, and shows it in the folder's list, only when the program
//! closes the file or flushes it. git looks at the file itself and sees the write before, so a
//! count of the reports alone calls an old status or diff current while a program keeps a file open.

use rayon::prelude::*;
use std::ffi::{c_char, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::OnceLock;
use std::time::SystemTime;

/// A file's size and the time of its last write; zeros for one that is not there.
type Stamp = (u64, u64);

/// The time of a file that was written so shortly before a look that the next write can have the same
/// one: the clock of the file system moves up to 16 ms at once. The next look counts it as changed.
const TOO_NEW: u64 = u64::MAX;
/// How near to the look such a time is, in the 100 ns of Windows' file times.
const NEAR: u64 = 50 * 10_000;

/// The bytes of an object's id. An index with longer ones (SHA-256) is not read.
const ID: usize = 20;

/// The files of git's index as they were at the last look.
#[derive(Default)]
pub struct Tracked {
    /// The size and time of the index file the names are from.
    index: Option<(u64, SystemTime)>,
    names: Vec<String>,
    /// Each name as Windows takes it.
    places: Vec<Vec<u16>>,
    stamps: Vec<Stamp>,
}

impl Tracked {
    /// Each file git tracks that is not as it was at the last look; none at the first look and after a
    /// change of the index, which counts by itself. None where the index does not name every file.
    pub fn look(&mut self, root: &Path, index: &Path) -> Option<Vec<String>> {
        let made = match std::fs::metadata(index) {
            Ok(meta) => Some((meta.len(), meta.modified().ok()?)),
            // Nothing was added yet.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return None,
        };
        if made.is_none() || made != self.index {
            *self = Tracked::default();
            let Some(made) = made else {
                return Some(Vec::new());
            };
            self.names = names(&std::fs::read(index).ok()?)?;
            // The long form of a path, which has no limit of 260 characters.
            let root = std::fs::canonicalize(root).ok()?;
            let place = |name: &String| {
                let place = root.join(name.replace('/', "\\"));
                place.as_os_str().encode_wide().chain([0]).collect()
            };
            self.places = self.names.iter().map(place).collect();
            self.stamps = stamps(&self.places);
            self.index = Some(made);
            return Some(Vec::new());
        }
        let now = stamps(&self.places);
        let before = std::mem::replace(&mut self.stamps, now);
        let pairs = self.names.iter().zip(before.iter().zip(&self.stamps));
        let changed = pairs.filter(|(_, (before, now))| before != now || before.1 == TOO_NEW);
        Some(changed.map(|(name, _)| name.clone()).collect())
    }
}

/// The name of every file in an index file (git's `gitformat-index`), once each. None for an index
/// whose files are not all named in it (split, sparse, one with a submodule), and for one of
/// another format.
fn names(bytes: &[u8]) -> Option<Vec<String>> {
    let end = bytes.len().checked_sub(ID)?;
    let word = |at: usize| -> Option<u32> {
        let four = bytes.get(at..at + 4)?;
        Some(u32::from_be_bytes(four.try_into().ok()?))
    };
    let version = word(4)?;
    if &bytes[..4] != b"DIRC" || !(2..=4).contains(&version) {
        return None;
    }
    let mut names: Vec<String> = Vec::new();
    let mut name: Vec<u8> = Vec::new();
    let mut at = 12;
    for _ in 0..word(8)? {
        // A file (0o100...) or a link (0o120...).
        if !matches!(word(at + 24)? >> 12, 0o10 | 0o12) {
            return None;
        }
        let flags = at + 40 + ID;
        let extended = bytes.get(flags)? & 0x40 != 0;
        let mut from = flags + if extended { 4 } else { 2 };
        if version == 4 {
            // How much of the name before is not in this one, seven bits in each byte.
            let mut byte = *bytes.get(from)?;
            let mut cut = usize::from(byte & 0x7f);
            while byte & 0x80 != 0 {
                from += 1;
                byte = *bytes.get(from)?;
                cut = ((cut + 1) << 7) | usize::from(byte & 0x7f);
            }
            from += 1;
            name.truncate(name.len().checked_sub(cut)?);
        } else {
            name.clear();
        }
        let length = memchr::memchr(0, bytes.get(from..end)?)?;
        name.extend_from_slice(&bytes[from..from + length]);
        // Before version 4 an entry ends with one to eight zeros, on a multiple of eight.
        at = if version == 4 {
            from + length + 1
        } else {
            at + ((from + length - at) / 8 + 1) * 8
        };
        // A file in conflict has an entry for each side.
        if names.last().is_none_or(|last| last.as_bytes() != name) {
            names.push(String::from_utf8(name.clone()).ok()?);
        }
    }
    while at < end {
        // An extension a reader must know has a small letter: a split index and a sparse one.
        if !bytes.get(at)?.is_ascii_uppercase() {
            return None;
        }
        at += 8 + word(at + 4)? as usize;
    }
    (at == end).then_some(names)
}

fn stamps(places: &[Vec<u16>]) -> Vec<Stamp> {
    let start = file_time_now();
    let mut stamps: Vec<Stamp> = places
        .par_iter()
        .with_min_len(64)
        .map(|place| stamp(place))
        .collect();
    let near = start.saturating_sub(NEAR)..file_time_now().saturating_add(NEAR);
    for (_, time) in &mut stamps {
        if near.contains(time) {
            *time = TOO_NEW;
        }
    }
    stamps
}

/// Now, as Windows' file times count it: from 1601, 11,644,473,600 seconds before 1970.
fn file_time_now() -> u64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |since| {
        since.as_nanos() as u64 / 100 + 116_444_736_000_000_000
    })
}

/// `WIN32_FILE_ATTRIBUTE_DATA`: the attributes, three times and the size, each time low half first.
type Attributes = [u32; 9];
type ByName = unsafe extern "system" fn(*const u16, i32, *mut c_void, u32) -> i32;

#[link(name = "kernel32")]
extern "system" {
    fn GetFileAttributesExW(name: *const u16, level: i32, data: *mut c_void) -> i32;
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
}

/// `GetFileInformationByName`, three times as fast as the other call; a Windows before 11 24H2 has none.
fn by_name() -> Option<ByName> {
    static FOUND: OnceLock<Option<ByName>> = OnceLock::new();
    *FOUND.get_or_init(|| {
        let module: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
        // SAFETY: both names end with a zero, and the address, when there is one, is of that function.
        unsafe {
            let found = GetProcAddress(
                GetModuleHandleW(module.as_ptr()),
                c"GetFileInformationByName".as_ptr(),
            );
            (!found.is_null()).then(|| std::mem::transmute::<*mut c_void, ByName>(found))
        }
    })
}

fn stamp(place: &[u16]) -> Stamp {
    // `FILE_STAT_INFORMATION` (class 0): the id, four times (the third is of the last write), the
    // size on the disk, the size, and two words that are not needed.
    let mut stat = [0u64; 9];
    if let Some(ask) = by_name() {
        // SAFETY: `place` ends with a zero, and `stat` has the size that is given.
        let size = std::mem::size_of_val(&stat) as u32;
        if unsafe { ask(place.as_ptr(), 0, stat.as_mut_ptr().cast(), size) } != 0 {
            return (stat[6], stat[3]);
        }
    }
    let mut data: Attributes = [0; 9];
    // SAFETY: `place` ends with a zero, and `data` is as long as `WIN32_FILE_ATTRIBUTE_DATA`.
    if unsafe { GetFileAttributesExW(place.as_ptr(), 0, data.as_mut_ptr().cast()) } == 0 {
        return (0, 0);
    }
    let both = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
    (both(data[7], data[8]), both(data[6], data[5]))
}
