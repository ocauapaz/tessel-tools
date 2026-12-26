//! When the search may hold memory of the graphics card, and when it gives it back.
//!
//! The rule is decide(): plain data in, plain data out. Live reads that data from the card and from
//! Windows, and keeper.rs carries the orders out.
//!
//! Three facts, measured on Windows 11 with an RTX 4070 (driver 621.47), shape the rule:
//! - Only NVML tells the free memory of the whole card. cuMemGetInfo is the DXGI budget of this
//!   process less its own
//!   use: it said 11.1 GB free while 7.0 GB were.
//! - The budget does not fall when another program takes 1 GB. Microsoft documents that it is
//!   generally only imposed
//!   under memory pressure, so it is a second alarm and not the first.
//! - For the same reason a game does not see our memory in its own budget. So we leave before
//!   Windows must move any.

pub const MB: u64 = 1 << 20;
const SECOND: u64 = 1000;
const MINUTE: u64 = 60 * SECOND;

/// The smallest total: cards sold with 8 GB report a little less (8,188 MiB).
const TOTAL: u64 = 7680 * MB;
/// The RTX 30 series and later.
const CAPABILITY: (i32, i32) = (8, 0);
/// The first driver family of CUDA 13.
const DRIVER: u32 = 580;
/// Decimal GB/s. Leaves out the RTX 3050 with 8 GB (224), lets the RTX 4060 in (272).
const BANDWIDTH: u64 = 250;
/// Never more of ours than this, on any card, and never more than an eighth of the card.
const LIMIT: u64 = 1536 * MB;
/// A context (66 MB with the smallest stack, 136 MB without), the text of one checkout and the
/// buffers.
pub const SMALL: u64 = 256 * MB;
/// Faults of the driver after which this process leaves the card alone until it starts again.
const FAULTS: u32 = 3;
/// Launches in a row that took much longer on the card than its bandwidth explains.
const SLOW: u32 = 3;

/// What does not change while the program runs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Card {
    pub total: u64,
    pub capability: (i32, i32),
    /// 621 for 621.47.
    pub driver: u32,
    /// Decimal GB/s.
    pub bandwidth: u64,
    /// Whether it draws the desktop. The second card of a laptop does not, and sleeps when nobody
    /// uses it.
    pub display: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Weak {
    Total,
    Capability,
    Driver,
    Bandwidth,
}

/// Whether a card is strong enough to be used at all.
pub fn gate(card: &Card) -> Result<(), Weak> {
    let checks = [
        (card.total >= TOTAL, Weak::Total),
        (card.capability >= CAPABILITY, Weak::Capability),
        (card.driver >= DRIVER, Weak::Driver),
        (card.bandwidth >= BANDWIDTH, Weak::Bandwidth),
    ];
    checks
        .iter()
        .find(|(good, _)| !good)
        .map_or(Ok(()), |(_, weak)| Err(*weak))
}

/// One look at the card and at the user.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Now {
    /// A clock that only goes forward, in milliseconds.
    pub ms: u64,
    /// Free on the whole card (NVML).
    pub free: u64,
    /// What Windows lets this process use, and what it uses, context included (DXGI, local).
    pub budget: u64,
    pub used: u64,
    /// A full-screen program or a presentation.
    pub full_screen: bool,
    pub battery: bool,
    /// Our session is not the one at the screen: a remote desktop, or another user.
    pub away: bool,
}

/// What happened before.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Past {
    pub searched: u64,
    pub dropped: Option<u64>,
    /// Drops that followed one another.
    pub drops: u32,
    /// Calls of the driver that failed, and readings that did. One ends our use at once: the
    /// context may be broken.
    pub faults: u32,
    pub slow: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Why {
    Away,
    Battery,
    FullScreen,
    Fault,
    Slow,
    Pressure,
    Idle,
    /// A drop was a short time ago.
    Cooling,
    /// More than our own limit.
    TooLarge,
    /// The card would have too little left.
    NoRoom,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Order {
    /// Use what is loaded.
    Keep,
    /// Take the bytes that were asked for.
    Load,
    /// Give back until this much of ours is left. What is asked for goes to the CPU.
    Shrink(u64),
    /// Give all back, the context too.
    Drop(Why),
    /// Take nothing. What is loaded stays.
    Cpu(Why),
}

/// need: the bytes that a search wants in addition to what is loaded; 0 to look after what is
/// loaded.
pub fn decide(card: &Card, now: &Now, past: &Past, need: u64) -> Order {
    let holds = now.used > 0;
    // Our own memory stands in both numbers already: it is not free, and it is taken from the
    // budget here.
    let room = now.free.min(now.budget.saturating_sub(now.used));
    let (enough, least) = (card.total / 4, card.total / 8);
    let idle = if card.display {
        10 * MINUTE
    } else {
        2 * MINUTE
    };
    let reasons = [
        (now.away, Why::Away),
        (now.battery, Why::Battery),
        (now.full_screen, Why::FullScreen),
        (past.faults >= FAULTS, Why::Fault),
        (past.slow >= SLOW, Why::Slow),
        (holds && room < least, Why::Pressure),
        (
            holds && need == 0 && now.ms.saturating_sub(past.searched) >= idle,
            Why::Idle,
        ),
    ];
    if let Some((_, why)) = reasons.iter().find(|(yes, _)| *yes) {
        return if holds {
            Order::Drop(*why)
        } else {
            Order::Cpu(*why)
        };
    }
    if room < enough && now.used > SMALL {
        return Order::Shrink(SMALL.max(now.used.saturating_sub(enough - room)));
    }
    if need == 0 {
        return Order::Keep;
    }
    if resting(past, now.ms) > 0 {
        return Order::Cpu(Why::Cooling);
    }
    if now.used.saturating_add(need) > least.min(LIMIT) {
        return Order::Cpu(Why::TooLarge);
    }
    if room < need.saturating_add(enough) {
        return Order::Cpu(Why::NoRoom);
    }
    Order::Load
}

/// Whether an allocation came to the card: the readings from right before it and right after it
/// returned. Windows and the driver may put it in the RAM of the PC instead and say that all is
/// well. If so, the caller frees it and carries out Order::Drop(Why::Fault).
pub fn landed(before: &Now, after: &Now, size: u64) -> bool {
    after.used.saturating_sub(before.used) >= size
}

/// 1, 2, 4, 8, 16, then 32 minutes: a program that comes and goes does not make us load each time.
fn cooling(drops: u32) -> u64 {
    MINUTE << drops.saturating_sub(1).min(5)
}

/// How long after the last drop no load may start, from now on: 0 when one may.
pub fn resting(past: &Past, ms: u64) -> u64 {
    past.dropped.map_or(0, |at| {
        cooling(past.drops).saturating_sub(ms.saturating_sub(at))
    })
}

/// Whether the card may be opened at all, by what happened before: known without a look at the
/// card, and so without the process that would open it.
pub fn may_open(past: &Past, ms: u64) -> Result<(), Why> {
    if past.faults >= FAULTS {
        Err(Why::Fault)
    } else if resting(past, ms) > 0 {
        Err(Why::Cooling)
    } else {
        Ok(())
    }
}

/// How long the card itself needed for a search, from its own clock: the wall time says nothing on
/// a busy PC.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CardTime {
    pub ms: f32,
    pub bytes: u64,
    pub lines: u32,
}

/// Whether a search took longer than our memory on the card explains: Windows may have moved it to
/// the RAM of the PC, where each search reads it over the bus. The numbers leave room for a card
/// that other programs use: a full answer took 2.3 ms at the longest for 80 MB, and may take 4.4
/// here; the bus alone would need over 3 ms for the text.
pub fn slow(time: &CardTime, bandwidth: u64) -> bool {
    let read = time.bytes as f64 / (bandwidth.max(1) as f64 * 1e6);
    let answer = f64::from(time.lines) / f64::from(1 << 20);
    f64::from(time.ms) > 1.0 + 12.0 * read + 1.5 * answer
}

/// What to remember after an order was carried out. Order::Drop(Why::Fault) is also what a caller
/// carries out by itself when a call of the driver or a reading fails.
pub fn after(past: &Past, order: Order, ms: u64) -> Past {
    match order {
        // Nobody pushed us out: the next search may load at once.
        Order::Drop(Why::Idle) => Past { slow: 0, ..*past },
        Order::Drop(why) => {
            let again = past
                .dropped
                .is_some_and(|at| ms.saturating_sub(at) < 60 * MINUTE);
            // A fault of another day says nothing of this one: the PC slept, or a new driver came.
            let (drops, faults) = if again {
                (past.drops, past.faults)
            } else {
                (0, 0)
            };
            Past {
                dropped: Some(ms),
                drops: drops + 1,
                faults: faults + u32::from(why == Why::Fault),
                slow: 0,
                ..*past
            }
        }
        _ => *past,
    }
}

#[cfg(windows)]
pub use live::Live;

#[cfg(windows)]
pub mod live {
    //! The live numbers. Signatures from cuda.h and nvml.h of CUDA 13.5.1, dxgi1_4.h and dxgi.h of
    //! the Windows SDK 26100.
    use super::{gate, Card, Now};
    use std::ffi::{c_char, c_void, CStr};
    use std::time::Instant;

    pub type Handle = *mut c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemDirectoryW(buffer: *mut u16, length: u32) -> u32;
        fn LoadLibraryW(name: *const u16) -> Handle;
        fn GetProcAddress(module: Handle, name: *const c_char) -> Handle;
        fn GetSystemPowerStatus(status: *mut [u8; 12]) -> i32;
        fn WTSGetActiveConsoleSessionId() -> u32;
        fn ProcessIdToSessionId(process: u32, session: *mut u32) -> i32;
    }

    /// A library of the system folder by its full path: a name alone also finds a file beside our
    /// executable.
    pub fn library(name: &str) -> Result<Handle, String> {
        let mut path = [0u16; 300];
        // SAFETY: the buffer is longer than the length given.
        let folder = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), 260) } as usize;
        if folder == 0 || folder > 260 || name.len() > 30 {
            return Err(format!("no path for {name}"));
        }
        for (at, unit) in format!("\\{name}\0").encode_utf16().enumerate() {
            path[folder + at] = unit;
        }
        // SAFETY: the path ends with a zero.
        let module = unsafe { LoadLibraryW(path.as_ptr()) };
        if module.is_null() {
            return Err(format!("no {name}"));
        }
        Ok(module)
    }

    /// # Safety
    /// module is one that library() gave.
    pub unsafe fn symbol(module: Handle, name: &CStr) -> Result<Handle, String> {
        let at = unsafe { GetProcAddress(module, name.as_ptr()) };
        if at.is_null() {
            Err(format!("no {name:?}"))
        } else {
            Ok(at)
        }
    }

    /// A function of a library, with the type that its header gives it.
    macro_rules! function {
        ($module:expr, $name:literal, fn($($arg:ty),*) -> $out:ty) => {{
            let module = $module;
            // SAFETY: the module is one of library(), and the type is the one of the header.
            #[allow(unused_unsafe, clippy::macro_metavars_in_unsafe)]
            let typed = unsafe {
                $crate::gpu::vram::live::symbol(module, $name).map(|at| {
                    std::mem::transmute::<$crate::gpu::vram::live::Handle, unsafe extern "system" fn($($arg),*) -> $out>(at)
                })
            };
            typed
        }};
    }

    pub(crate) use function;

    /// The function in a slot of a COM object.
    macro_rules! slot {
        ($object:expr, $slot:literal, fn($($arg:ty),*) -> $out:ty) => {{
            let table = *$object.cast::<*const Handle>();
            std::mem::transmute::<Handle, unsafe extern "system" fn(Handle, $($arg),*) -> $out>(*table.add($slot))
        }};
    }

    /// IDXGIFactory4 and IDXGIAdapter3.
    const FACTORY: [u32; 4] = [0x1bc6_ea02, 0x464f_ef36, 0xca21_0cbf, 0x8a16_e539];
    const ADAPTER: [u32; 4] = [0x6459_67a4, 0x4310_1392, 0x5380_98a7, 0xfd93_3ece];

    /// What happened to a request of the child, or to its start.
    pub enum Bad {
        /// The policy or the card gives no more memory. All that is loaded stays.
        Refused(String),
        /// Any call that failed: a driver that is being replaced or that Windows resets fails too,
        /// and is well a minute later.
        Broken(String),
        /// Another process would find the same: no driver, no strong card, or a kernel that the
        /// driver compiled badly.
        Unfit(String),
    }

    impl From<String> for Bad {
        fn from(why: String) -> Bad {
            Bad::Broken(why)
        }
    }

    fn ok(what: &str, code: i32) -> Result<(), String> {
        if code == 0 {
            Ok(())
        } else {
            Err(format!("{what}: {code}"))
        }
    }

    /// What the user does, with no word of the memory. It asks no driver, so the background process
    /// may call it too.
    pub fn user(ms: u64) -> Result<Now, String> {
        let state = function!(
            library("shell32.dll")?,
            c"SHQueryUserNotificationState",
            fn(*mut i32) -> i32
        )?;
        let (mut full, mut power, mut session) = (0, [0u8; 12], 0);
        // SAFETY: each buffer has the size of its type in the header. States 2, 3 and 4 are a full-screen
        // program, a full-screen Direct3D program and a presentation; a power line of 0 is a battery.
        unsafe {
            ok("SHQueryUserNotificationState", state(&mut full))?;
            GetSystemPowerStatus(&mut power);
            ProcessIdToSessionId(std::process::id(), &mut session);
            Ok(Now {
                ms,
                free: 0,
                budget: 0,
                used: 0,
                full_screen: (2..=4).contains(&full),
                battery: power[0] == 0,
                away: WTSGetActiveConsoleSessionId() != session,
            })
        }
    }

    pub struct Live {
        pub card: Card,
        /// The CUDA device, found by the PCI address of the NVML one: the two libraries count in
        /// another order.
        pub device: i32,
        start: Instant,
        nvml: Handle,
        memory: unsafe extern "system" fn(Handle, *mut [u64; 3]) -> i32,
        adapter: Handle,
    }

    // SAFETY: NVML and DXGI may be called from any thread, and nothing here changes after find().
    unsafe impl Send for Live {}
    unsafe impl Sync for Live {}

    impl Live {
        /// The strongest NVIDIA card that passes the gate, or why there is none. A PC without such
        /// a card never loads CUDA. Takes 0.3 to 0.4 s on a busy PC: call it once, on a thread that
        /// nobody waits for.
        pub fn find() -> Result<Live, Bad> {
            // SAFETY: each function has the type of its header, and each buffer the size that the
            // header names.
            unsafe {
                let m = library("nvml.dll").map_err(Bad::Unfit)?;
                ok("nvmlInit_v2", function!(m, c"nvmlInit_v2", fn() -> i32)?())?;
                let mut count = 0;
                ok(
                    "nvmlDeviceGetCount_v2",
                    function!(m, c"nvmlDeviceGetCount_v2", fn(*mut u32) -> i32)?(&mut count),
                )?;
                let memory = function!(
                    m,
                    c"nvmlDeviceGetMemoryInfo",
                    fn(Handle, *mut [u64; 3]) -> i32
                )?;
                let (mut best, mut last): (Option<(Card, Handle)>, _) =
                    (None, Bad::Unfit("no NVIDIA card".into()));
                for at in 0..count {
                    match card(m, at, memory) {
                        Ok(found) if best.is_none_or(|b| found.0.bandwidth > b.0.bandwidth) => {
                            best = Some(found)
                        }
                        Ok(_) => {}
                        Err(why) => last = why,
                    }
                }
                let (card, nvml) = best.ok_or(last)?;

                let mut pci = [0u8; 68];
                ok(
                    "nvmlDeviceGetPciInfo_v3",
                    function!(
                        m,
                        c"nvmlDeviceGetPciInfo_v3",
                        fn(Handle, *mut [u8; 68]) -> i32
                    )?(nvml, &mut pci),
                )?;
                let c = library("nvcuda.dll").map_err(Bad::Unfit)?;
                match function!(c, c"cuInit", fn(u32) -> i32)?(0) {
                    // CUDA_ERROR_NO_DEVICE: also what CUDA_VISIBLE_DEVICES=-1 leads to.
                    100 => return Err(Bad::Unfit("CUDA has no card here (cuInit: 100)".into())),
                    code => ok("cuInit", code)?,
                }
                let (mut device, mut luid, mut mask) = (0, 0u64, 0);
                let by_bus = function!(
                    c,
                    c"cuDeviceGetByPCIBusId",
                    fn(*mut i32, *const c_char) -> i32
                )?;
                ok(
                    "cuDeviceGetByPCIBusId",
                    by_bus(&mut device, pci[36..].as_ptr().cast()),
                )?;
                let get = function!(c, c"cuDeviceGetLuid", fn(*mut u64, *mut u32, i32) -> i32)?;
                ok("cuDeviceGetLuid", get(&mut luid, &mut mask, device))?;

                let (mut factory, mut adapter): (Handle, Handle) =
                    (std::ptr::null_mut(), std::ptr::null_mut());
                let make = function!(
                    library("dxgi.dll")?,
                    c"CreateDXGIFactory1",
                    fn(*const [u32; 4], *mut Handle) -> i32
                )?;
                ok("CreateDXGIFactory1", make(&FACTORY, &mut factory))?;
                let by_luid = slot!(factory, 26, fn(u64, *const [u32; 4], *mut Handle) -> i32);
                let found = by_luid(factory, luid, &ADAPTER, &mut adapter);
                slot!(factory, 2, fn() -> u32)(factory);
                ok("EnumAdapterByLuid", found)?;
                Ok(Live {
                    card,
                    device,
                    start: Instant::now(),
                    nvml,
                    memory,
                    adapter,
                })
            }
        }

        /// 0.3 ms, nearly all of it for the full-screen state: twice a second while something is
        /// loaded, never else.
        pub fn read(&self) -> Result<Now, String> {
            self.memory(user(self.start.elapsed().as_millis() as u64)?)
        }

        /// The memory anew, the rest as it was: 5 us, right before each search and each allocation.
        pub fn memory(&self, last: Now) -> Result<Now, String> {
            let (mut card, mut own) = ([0u64; 3], [0u64; 4]);
            // SAFETY: nvmlMemory_t is three and DXGI_QUERY_VIDEO_MEMORY_INFO four 64-bit numbers.
            unsafe {
                ok(
                    "nvmlDeviceGetMemoryInfo",
                    (self.memory)(self.nvml, &mut card),
                )?;
                let query = slot!(self.adapter, 14, fn(u32, u32, *mut [u64; 4]) -> i32);
                ok("QueryVideoMemoryInfo", query(self.adapter, 0, 0, &mut own))?;
            }
            Ok(Now {
                ms: self.start.elapsed().as_millis() as u64,
                free: card[1],
                budget: own[0],
                used: own[1],
                ..last
            })
        }
    }

    unsafe fn card(
        m: Handle,
        at: u32,
        memory: unsafe extern "system" fn(Handle, *mut [u64; 3]) -> i32,
    ) -> Result<(Card, Handle), Bad> {
        let (mut nvml, mut bytes, mut version) = (std::ptr::null_mut(), [0u64; 3], [0u8; 80]);
        let (mut major, mut minor, mut clock, mut bits, mut display) = (0, 0, 0u32, 0u32, 0);
        ok(
            "nvmlDeviceGetHandleByIndex_v2",
            function!(
                m,
                c"nvmlDeviceGetHandleByIndex_v2",
                fn(u32, *mut Handle) -> i32
            )?(at, &mut nvml),
        )?;
        ok("nvmlDeviceGetMemoryInfo", memory(nvml, &mut bytes))?;
        let capability = function!(
            m,
            c"nvmlDeviceGetCudaComputeCapability",
            fn(Handle, *mut i32, *mut i32) -> i32
        )?;
        ok(
            "nvmlDeviceGetCudaComputeCapability",
            capability(nvml, &mut major, &mut minor),
        )?;
        ok(
            "nvmlSystemGetDriverVersion",
            function!(m, c"nvmlSystemGetDriverVersion", fn(*mut u8, u32) -> i32)?(
                version.as_mut_ptr(),
                80,
            ),
        )?;
        ok(
            "nvmlDeviceGetMaxClockInfo",
            function!(
                m,
                c"nvmlDeviceGetMaxClockInfo",
                fn(Handle, i32, *mut u32) -> i32
            )?(nvml, 2, &mut clock),
        )?;
        ok(
            "nvmlDeviceGetMemoryBusWidth",
            function!(
                m,
                c"nvmlDeviceGetMemoryBusWidth",
                fn(Handle, *mut u32) -> i32
            )?(nvml, &mut bits),
        )?;
        ok(
            "nvmlDeviceGetDisplayActive",
            function!(
                m,
                c"nvmlDeviceGetDisplayActive",
                fn(Handle, *mut i32) -> i32
            )?(nvml, &mut display),
        )?;
        let version = CStr::from_bytes_until_nul(&version)
            .ok()
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let driver = version
            .split('.')
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| format!("driver {version:?}"))?;
        // Two transfers for each step of the clock that NVML reports.
        let bandwidth = u64::from(clock) * 2 * u64::from(bits) / 8 / 1000;
        let card = Card {
            total: bytes[0],
            capability: (major, minor),
            driver,
            bandwidth,
            display: display != 0,
        };
        gate(&card)
            .map_err(|weak| Bad::Unfit(format!("the card is too weak: {weak:?}, {card:?}")))?;
        Ok((card, nvml))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1024 * MB;

    /// The numbers of the RTX 4070 of the measurements.
    fn card() -> Card {
        Card {
            total: 12_878_610_432,
            capability: (8, 9),
            driver: 621,
            bandwidth: 504,
            display: true,
        }
    }
    fn calm() -> Now {
        Now {
            ms: 100 * MINUTE,
            free: 7 * GB,
            budget: 11_244 * MB,
            used: 0,
            full_screen: false,
            battery: false,
            away: false,
        }
    }
    fn holding(used: u64) -> Now {
        Now { used, ..calm() }
    }
    fn past() -> Past {
        Past {
            searched: 100 * MINUTE,
            ..Past::default()
        }
    }
    fn ask(now: Now, past: Past, need: u64) -> Order {
        decide(&card(), &now, &past, need)
    }

    #[test]
    fn strong_cards_pass_and_weak_ones_name_what_they_miss() {
        assert_eq!(gate(&card()), Ok(()));
        let rtx_4060 = Card {
            total: 8188 * MB,
            bandwidth: 272,
            ..card()
        };
        assert_eq!(gate(&rtx_4060), Ok(()));
        assert_eq!(
            gate(&Card {
                total: 6144 * MB,
                ..card()
            }),
            Err(Weak::Total)
        );
        assert_eq!(
            gate(&Card {
                capability: (7, 5),
                ..card()
            }),
            Err(Weak::Capability)
        );
        assert_eq!(
            gate(&Card {
                capability: (12, 0),
                ..card()
            }),
            Ok(())
        );
        assert_eq!(
            gate(&Card {
                driver: 576,
                ..card()
            }),
            Err(Weak::Driver)
        );
        assert_eq!(
            gate(&Card {
                total: 8192 * MB,
                bandwidth: 224,
                ..card()
            }),
            Err(Weak::Bandwidth)
        );
    }

    #[test]
    fn a_search_loads_when_a_quarter_of_the_card_stays_free() {
        let (need, quarter) = (170 * MB, card().total / 4);
        assert_eq!(ask(calm(), past(), need), Order::Load);
        assert_eq!(
            ask(
                Now {
                    free: quarter + need,
                    ..calm()
                },
                past(),
                need
            ),
            Order::Load
        );
        assert_eq!(
            ask(
                Now {
                    free: quarter + need - 1,
                    ..calm()
                },
                past(),
                need
            ),
            Order::Cpu(Why::NoRoom)
        );
        assert_eq!(
            ask(Now { free: 0, ..calm() }, past(), need),
            Order::Cpu(Why::NoRoom)
        );
    }

    #[test]
    fn a_small_budget_counts_as_a_full_card() {
        assert_eq!(
            ask(
                Now {
                    budget: 3 * GB,
                    ..calm()
                },
                past(),
                170 * MB
            ),
            Order::Cpu(Why::NoRoom)
        );
        assert_eq!(
            ask(
                Now {
                    budget: GB,
                    ..holding(200 * MB)
                },
                past(),
                0
            ),
            Order::Drop(Why::Pressure)
        );
        assert_eq!(
            ask(
                Now {
                    budget: 100 * MB,
                    ..holding(200 * MB)
                },
                past(),
                0
            ),
            Order::Drop(Why::Pressure)
        );
    }

    #[test]
    fn never_more_than_the_limit_however_much_is_free() {
        assert_eq!(ask(calm(), past(), 1500 * MB), Order::Load);
        assert_eq!(ask(calm(), past(), 1600 * MB), Order::Cpu(Why::TooLarge));
        assert_eq!(
            ask(holding(1400 * MB), past(), 200 * MB),
            Order::Cpu(Why::TooLarge)
        );
        assert_eq!(ask(calm(), past(), u64::MAX), Order::Cpu(Why::TooLarge));
        let large = Card {
            total: 24 * GB,
            ..card()
        };
        let now = Now {
            free: 23 * GB,
            budget: 23 * GB,
            ..calm()
        };
        assert_eq!(
            decide(&large, &now, &past(), 1600 * MB),
            Order::Cpu(Why::TooLarge)
        );
        let eight = Card {
            total: 8 * GB,
            ..card()
        };
        assert_eq!(
            decide(&eight, &calm(), &past(), 1100 * MB),
            Order::Cpu(Why::TooLarge)
        );
    }

    #[test]
    fn a_growing_program_first_shrinks_then_ends_our_use() {
        let quarter = card().total / 4;
        let at = |free| {
            ask(
                Now {
                    free,
                    ..holding(1400 * MB)
                },
                past(),
                0,
            )
        };
        assert_eq!(at(quarter), Order::Keep);
        assert_eq!(at(quarter - 500 * MB), Order::Shrink(900 * MB));
        assert_eq!(at(quarter - 1300 * MB), Order::Shrink(SMALL));
        assert_eq!(at(card().total / 8 - 1), Order::Drop(Why::Pressure));
        // The small set stays until an eighth is left: it would give back too little to matter.
        assert_eq!(
            ask(
                Now {
                    free: 2 * GB,
                    ..holding(200 * MB)
                },
                past(),
                0
            ),
            Order::Keep
        );
        assert_eq!(
            ask(
                Now {
                    free: GB,
                    ..holding(200 * MB)
                },
                past(),
                0
            ),
            Order::Drop(Why::Pressure)
        );
        // A search does not stop that.
        assert_eq!(
            ask(
                Now {
                    free: GB,
                    ..holding(200 * MB)
                },
                past(),
                80 * MB
            ),
            Order::Drop(Why::Pressure)
        );
    }

    #[test]
    fn after_a_shrink_the_same_size_does_not_come_back_at_once() {
        let free = card().total / 4 - 500 * MB;
        assert_eq!(
            ask(
                Now {
                    free,
                    ..holding(1400 * MB)
                },
                past(),
                0
            ),
            Order::Shrink(900 * MB)
        );
        let now = Now {
            free: free + 500 * MB,
            ..holding(900 * MB)
        };
        assert_eq!(ask(now, past(), 0), Order::Keep);
        assert_eq!(ask(now, past(), 500 * MB), Order::Cpu(Why::NoRoom));
    }

    #[test]
    fn a_game_a_battery_or_another_session_ends_it_and_blocks_the_next_load() {
        for (now, why) in [
            (
                Now {
                    full_screen: true,
                    ..calm()
                },
                Why::FullScreen,
            ),
            (
                Now {
                    battery: true,
                    ..calm()
                },
                Why::Battery,
            ),
            (
                Now {
                    away: true,
                    ..calm()
                },
                Why::Away,
            ),
        ] {
            assert_eq!(ask(now, past(), 170 * MB), Order::Cpu(why));
            assert_eq!(
                ask(
                    Now {
                        used: 170 * MB,
                        ..now
                    },
                    past(),
                    0
                ),
                Order::Drop(why)
            );
        }
    }

    #[test]
    fn idle_time_gives_all_back_and_the_next_search_may_load() {
        let old = Past {
            searched: 90 * MINUTE,
            ..Past::default()
        };
        assert_eq!(ask(holding(170 * MB), old, 0), Order::Drop(Why::Idle));
        assert_eq!(
            ask(
                Now {
                    ms: 100 * MINUTE - 1,
                    ..holding(170 * MB)
                },
                old,
                0
            ),
            Order::Keep
        );
        assert_eq!(
            ask(
                calm(),
                after(&old, Order::Drop(Why::Idle), 100 * MINUTE),
                170 * MB
            ),
            Order::Load
        );
        // The second card of a laptop goes to sleep sooner.
        let hidden = Card {
            display: false,
            ..card()
        };
        let two = Past {
            searched: 98 * MINUTE,
            ..Past::default()
        };
        assert_eq!(
            decide(&hidden, &holding(170 * MB), &two, 0),
            Order::Drop(Why::Idle)
        );
        assert_eq!(ask(holding(170 * MB), two, 0), Order::Keep);
    }

    #[test]
    fn each_drop_doubles_the_wait_and_a_quiet_hour_ends_that() {
        let (mut p, mut at, mut waits) = (past(), 100 * MINUTE, vec![]);
        for _ in 0..7 {
            p = after(&p, Order::Drop(Why::Pressure), at);
            let from = at;
            while ask(Now { ms: at, ..calm() }, p, 170 * MB) == Order::Cpu(Why::Cooling) {
                at += MINUTE;
            }
            waits.push((at - from) / MINUTE);
        }
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 32]);
        assert_eq!(
            after(&p, Order::Drop(Why::Pressure), at + 60 * MINUTE).drops,
            1
        );
        assert_eq!(after(&p, Order::Keep, at), p);
    }

    #[test]
    fn an_allocation_that_went_to_the_ram_is_noticed() {
        let before = holding(66 * MB);
        assert!(landed(&before, &holding(146 * MB), 80 * MB));
        assert!(!landed(&before, &before, 80 * MB));
        assert!(!landed(&before, &holding(106 * MB), 80 * MB));
        assert!(!landed(&before, &holding(0), 80 * MB));
    }

    #[test]
    fn faults_and_slow_launches_end_it() {
        let one = after(&past(), Order::Drop(Why::Fault), 100 * MINUTE);
        assert_eq!(ask(calm(), one, 170 * MB), Order::Cpu(Why::Cooling));
        assert_eq!(
            ask(
                Now {
                    ms: 101 * MINUTE,
                    ..calm()
                },
                one,
                170 * MB
            ),
            Order::Load
        );
        let faults = (0..2).fold(one, |p, _| after(&p, Order::Drop(Why::Fault), 100 * MINUTE));
        assert_eq!(ask(holding(170 * MB), faults, 0), Order::Drop(Why::Fault));
        // Three on three days are none: each was gone at the next try.
        let days = (1..4).fold(past(), |p, day| {
            after(&p, Order::Drop(Why::Fault), day * 1440 * MINUTE)
        });
        assert_eq!(may_open(&days, 5000 * MINUTE), Ok(()));
        // For the life of the process.
        assert_eq!(
            ask(
                Now {
                    ms: u64::MAX,
                    ..calm()
                },
                faults,
                170 * MB
            ),
            Order::Cpu(Why::Fault)
        );
        let slow = Past { slow: 3, ..past() };
        assert_eq!(ask(holding(170 * MB), slow, 0), Order::Drop(Why::Slow));
        assert_eq!(after(&slow, Order::Drop(Why::Slow), 0).slow, 0);
    }

    /// Whatever the readings: no load leaves less than a quarter of the card or takes more than the
    /// limit, and a card with less than an eighth left keeps nothing of ours.
    #[test]
    fn no_reading_leads_to_a_full_card() {
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut roll = |most: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % most
        };
        let (mut loads, mut drops) = (0, 0);
        for _ in 0..1_000_000 {
            let card = Card {
                total: 7680 * MB + roll(24 * GB),
                ..card()
            };
            let now = Now {
                free: roll(card.total),
                budget: roll(card.total),
                used: roll(3) * roll(GB),
                ..calm()
            };
            let need = roll(2) * roll(2 * GB);
            let order = decide(&card, &now, &past(), need);
            if order == Order::Load {
                loads += 1;
                assert!(
                    now.free >= need + card.total / 4
                        && now.budget >= now.used + need + card.total / 4
                );
                assert!(now.used + need <= LIMIT.min(card.total / 8));
            }
            if now.used > 0 && now.free < card.total / 8 {
                drops += 1;
                assert_eq!(order, Order::Drop(Why::Pressure));
            }
            if let Order::Shrink(to) = order {
                assert!(to < now.used && to >= SMALL);
            }
        }
        assert!(loads > 1000 && drops > 1000, "{loads} {drops}");
    }

    #[test]
    fn whether_to_open_the_card_needs_no_look_at_it() {
        assert_eq!(may_open(&past(), 0), Ok(()));
        let at = 100 * MINUTE;
        let once = after(&past(), Order::Drop(Why::FullScreen), at);
        assert_eq!(may_open(&once, at + MINUTE - 1), Err(Why::Cooling));
        assert_eq!(resting(&once, at + MINUTE - 1), 1);
        assert_eq!(may_open(&once, at + MINUTE), Ok(()));
        let idle = after(&past(), Order::Drop(Why::Idle), at);
        assert_eq!(may_open(&idle, at), Ok(()));
        let faults = (0..3).fold(past(), |p, _| after(&p, Order::Drop(Why::Fault), at));
        assert_eq!(may_open(&faults, u64::MAX), Err(Why::Fault));
        // A search that came late on a full PC is a reason to wait, never one to end the card for
        // good.
        let late = (0..9).fold(past(), |p, _| after(&p, Order::Drop(Why::Slow), at));
        assert_eq!(may_open(&late, at + 32 * MINUTE), Ok(()));
    }

    #[test]
    fn a_time_is_slow_only_when_neither_the_text_nor_the_answer_explains_it() {
        let time = |ms, bytes, lines| slow(&CardTime { ms, bytes, lines }, card().bandwidth);
        assert!(!time(0.0, 0, 0) && !time(0.9, 0, 0));
        assert!(!time(2.8, 78_000_000, 0) && time(3.0, 78_000_000, 0));
        assert!(!time(4.3, 80_000_000, 1 << 20) && time(4.5, 80_000_000, 1 << 20));
        // The same text over the bus at 25 GB/s, with a small answer.
        assert!(time(3.2, 80_000_000, 200));
    }
}
