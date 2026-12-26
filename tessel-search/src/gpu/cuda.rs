//! The process that owns the card: the driver, the VRAM and the launches. It keeps no text and
//! decides nothing but whether the VRAM policy (vram.rs) lets it take more. After any error of the
//! driver it ends: a broken CUDA context cannot be used again in the same process, and a new
//! process costs less than the doubt.
//!
//! Signatures from cuda.h of CUDA 13.5.

use std::ffi::{c_char, c_void, CStr};
use std::ptr::null_mut;
use std::sync::atomic::Ordering;

use super::automaton::{Kernel, KERNELS};
use super::engine::{
    Config, Handle, Head, Part, Report, Request, Shared, ADD, BROKEN, DROP, LOOK, REFUSED, UNFIT,
    WELL,
};
use super::layout::{BLOCKS, COMMON};
use super::vram::live::{self, Bad};
use super::vram::{decide, landed, Live, Now, Order, Past, MB};

type Res<T> = Result<T, String>;
type Ptr = u64;

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: i32, process: u32) -> Handle;
    fn GetCurrentProcess() -> Handle;
    fn DuplicateHandle(
        from: Handle,
        handle: Handle,
        to: Handle,
        new: *mut Handle,
        access: u32,
        inherit: i32,
        options: u32,
    ) -> i32;
    fn WaitForMultipleObjects(count: u32, handles: *const Handle, all: i32, ms: u32) -> u32;
    fn TerminateProcess(process: Handle, code: u32) -> i32;
}

macro_rules! api {
    ($($field:ident = $export:literal ( $($t:ty),* );)*) => {
        struct Api { $($field: unsafe extern "system" fn($($t),*) -> i32,)* }
        impl Api {
            fn load() -> Res<Api> {
                let dll = live::library("nvcuda.dll")?;
                Ok(Api { $($field: live::function!(dll, $export, fn($($t),*) -> i32)?,)* })
            }
        }
    };
}

api! {
    ctx_create = c"cuCtxCreate_v2"(*mut Handle, u32, i32);
    ctx_set_limit = c"cuCtxSetLimit"(i32, usize);
    module_load = c"cuModuleLoadDataEx"(*mut Handle, *const c_void, u32, *mut i32, *mut Handle);
    module_function = c"cuModuleGetFunction"(*mut Handle, Handle, *const c_char);
    module_global = c"cuModuleGetGlobal_v2"(*mut Ptr, *mut usize, Handle, *const c_char);
    function_attribute = c"cuFuncGetAttribute"(*mut i32, i32, Handle);
    mem_alloc = c"cuMemAlloc_v2"(*mut Ptr, usize);
    mem_free = c"cuMemFree_v2"(Ptr);
    host_register = c"cuMemHostRegister_v2"(Handle, usize, u32);
    host_pointer = c"cuMemHostGetDevicePointer_v2"(*mut Ptr, Handle, u32);
    copy_in = c"cuMemcpyHtoD_v2"(Ptr, *const c_void, usize);
    copy_in_async = c"cuMemcpyHtoDAsync_v2"(Ptr, *const c_void, usize, Handle);
    set32 = c"cuMemsetD32_v2"(Ptr, u32, usize);
    launch = c"cuLaunchKernel"(Handle, u32, u32, u32, u32, u32, u32, u32, Handle, *mut Handle, *mut Handle);
    stream_create = c"cuStreamCreate"(*mut Handle, u32);
    stream_query = c"cuStreamQuery"(Handle);
    stream_sync = c"cuStreamSynchronize"(Handle);
    event_create = c"cuEventCreate"(*mut Handle, u32);
    event_record = c"cuEventRecord"(Handle, Handle);
    event_elapsed = c"cuEventElapsedTime"(*mut f32, Handle, Handle);
    error_name = c"cuGetErrorName"(i32, *mut *const c_char);
}

const NOT_READY: i32 = 600;

/// The start of the parameters of each kernel, as in kernels/search.cu.
#[repr(C)]
#[derive(Clone, Copy)]
struct Common {
    text: Ptr,
    meta: Ptr,
    list: Ptr,
    out: Ptr,
    more: Ptr,
    host: Ptr,
    more_host: Ptr,
    state: Ptr,
    flag: Ptr,
    first: u32,
    chunks: u32,
    blocks: u32,
    cap: u32,
    more_cap: u32,
    number: u32,
    shift: u32,
    last: u32,
}
const _: () = assert!(std::mem::size_of::<Common>() == COMMON);

#[repr(C)]
struct Place {
    c: Common,
    from: Ptr,
    entries: Ptr,
    count: u32,
    unused: u32,
}

pub struct Card {
    api: Api,
    live: Live,
    now: Now,
    config: Config,
    /// VRAM that a request took, for the check that it came to the card.
    stream: Handle,
    events: [Handle; 2],
    kernels: [Handle; KERNELS.len()],
    place: Handle,
    /// The table of blocks in the constant memory of the kernels, and what it holds.
    table: Ptr,
    blocks: Vec<Ptr>,
    common: Common,
    /// The shared memory as the card sees it.
    host: Ptr,
}

impl Card {
    fn open(shared: &Shared, ptx: Vec<u8>) -> Result<Card, Bad> {
        let config = shared.config();
        // The gate for weak cards is in here, before anything of CUDA. It also starts the driver.
        let live = Live::find()?;
        let api = Api::load().map_err(Bad::Unfit)?;
        let now = live.read()?;
        let mut card = Card {
            api,
            live,
            now,
            config,
            stream: null_mut(),
            events: [null_mut(); 2],
            kernels: [null_mut(); KERNELS.len()],
            place: null_mut(),
            table: 0,
            blocks: vec![0; BLOCKS as usize],
            // SAFETY: numbers only.
            common: unsafe { std::mem::zeroed() },
            host: 0,
        };
        card.may(150 * MB)?;
        // SAFETY: each call has the types of its header, and each buffer lives longer than the
        // call.
        unsafe {
            let (mut context, mut stream, mut host, mut table) = (null_mut(), null_mut(), 0, 0);
            card.check(
                "cuCtxCreate",
                (card.api.ctx_create)(&mut context, 1, card.live.device),
            )?; // CU_CTX_SCHED_SPIN
                // CU_LIMIT_STACK_SIZE: 66 MB for the context and not 136. No kernel here needs a
                // stack.
            card.check("cuCtxSetLimit", (card.api.ctx_set_limit)(0, 0))?;
            card.check("cuStreamCreate", (card.api.stream_create)(&mut stream, 0))?;
            for event in &mut card.events {
                let code = (card.api.event_create)(event, 0);
                if code != 0 {
                    return Err(Bad::Broken(format!("cuEventCreate: {code}")));
                }
            }
            // CU_MEMHOSTREGISTER_DEVICEMAP: the card reads and writes this memory itself.
            card.check(
                "cuMemHostRegister",
                (card.api.host_register)(shared.at.cast(), shared.size(), 2),
            )?;
            card.check(
                "cuMemHostGetDevicePointer",
                (card.api.host_pointer)(&mut host, shared.at.cast(), 0),
            )?;
            let module = card.module(&ptx)?;
            for (kernel, name) in KERNELS {
                card.kernels[kernel as usize] = card.function(module, name)?;
            }
            card.place = card.function(module, c"place")?;
            let mut size = 0;
            card.check(
                "block_at",
                (card.api.module_global)(&mut table, &mut size, module, c"block_at".as_ptr()),
            )?;
            (card.stream, card.host, card.table) = (stream, host, table);
            if size != BLOCKS as usize * 8 {
                return Err(Bad::Unfit(format!(
                    "the kernels have a table of {size} bytes"
                )));
            }
        }
        let state = card.take(4096)?;
        // SAFETY: the buffer has 1,024 words.
        card.check("cuMemsetD32", unsafe { (card.api.set32)(state, 0, 1024) })?;
        let at = |part| card.host + config.at(part) as u64;
        let flag = card.host + std::mem::offset_of!(Head, flag) as u64;
        let (host, more_host) = (at(Part::Lines), at(Part::Open));
        card.common = Common {
            text: 0,
            meta: card.take(config.chunks() * 8)?,
            list: card.take(config.chunks() * 4)?,
            // The last block copies 16 bytes at a time.
            out: card.take(config.lines as usize * 4 + 16)?,
            more: card.take(config.open as usize * 4 + 16)?,
            host,
            more_host,
            state,
            flag,
            first: 0,
            chunks: 0,
            blocks: 0,
            cap: config.lines,
            more_cap: config.open,
            number: 0,
            shift: config.shape.block.trailing_zeros(),
            last: 0,
        };
        Ok(card)
    }

    fn check(&self, what: &str, code: i32) -> Res<()> {
        if code == 0 {
            return Ok(());
        }
        let mut name = std::ptr::null();
        // SAFETY: the driver gives a text of its own, or nothing.
        let name = unsafe {
            (self.api.error_name)(code, &mut name);
            if name.is_null() {
                "?".into()
            } else {
                CStr::from_ptr(name).to_string_lossy()
            }
        };
        Err(format!("{what}: {name} ({code})"))
    }

    unsafe fn module(&self, ptx: &[u8]) -> Res<Handle> {
        let mut log = vec![0u8; 8192];
        // CU_JIT_ERROR_LOG_BUFFER and its size.
        let mut options = [5, 6];
        let mut values = [log.as_mut_ptr().cast::<c_void>(), log.len() as Handle];
        let mut module = null_mut();
        // SAFETY: the text ends with a zero, and the log is as long as it says.
        let code = unsafe {
            (self.api.module_load)(
                &mut module,
                ptx.as_ptr().cast(),
                2,
                options.as_mut_ptr(),
                values.as_mut_ptr(),
            )
        };
        let end = log.iter().position(|b| *b == 0).unwrap_or(0);
        self.check("cuModuleLoadDataEx", code)
            .map_err(|e| format!("{e} {}", String::from_utf8_lossy(&log[..end])))?;
        Ok(module)
    }

    unsafe fn function(&self, module: Handle, name: &CStr) -> Result<Handle, Bad> {
        let (mut function, mut local) = (null_mut(), 0);
        // SAFETY: the module is loaded.
        unsafe {
            self.check(
                "cuModuleGetFunction",
                (self.api.module_function)(&mut function, module, name.as_ptr()),
            )?;
            // CU_FUNC_ATTRIBUTE_LOCAL_SIZE_BYTES
            self.check(
                "cuFuncGetAttribute",
                (self.api.function_attribute)(&mut local, 3, function),
            )?;
        }
        if local != 0 {
            return Err(Bad::Unfit(format!(
                "{name:?} needs {local} bytes of local memory for each thread"
            )));
        }
        Ok(function)
    }

    /// Whether the policy lets us take so many bytes more, on readings of this moment.
    fn may(&mut self, bytes: u64) -> Result<(), Bad> {
        self.now = self.live.memory(self.now)?;
        match decide(&self.live.card, &self.now, &Past::default(), bytes) {
            Order::Load => Ok(()),
            order => Err(Bad::Refused(format!(
                "{} MB more: {order:?}, {} MB are free",
                bytes / MB,
                self.now.free / MB
            ))),
        }
    }

    fn take(&mut self, bytes: usize) -> Result<Ptr, Bad> {
        self.may(bytes as u64)?;
        let (before, mut at) = (self.now, 0);
        // SAFETY: the context is current on this thread, the only one that calls the driver.
        let code = unsafe { (self.api.mem_alloc)(&mut at, bytes) };
        if code == 2 {
            return Err(Bad::Refused(format!(
                "the driver has no {} MB",
                bytes as u64 / MB
            ))); // CUDA_ERROR_OUT_OF_MEMORY
        }
        self.check("cuMemAlloc", code)?;
        self.now = self.live.memory(self.now)?;
        // The driver takes 2 MB at a time from Windows, so a small buffer often costs nothing.
        if bytes as u64 >= 2 * MB && !landed(&before, &self.now, bytes as u64 & !(2 * MB - 1)) {
            // SAFETY: the memory is ours.
            unsafe { (self.api.mem_free)(at) };
            return Err(Bad::Broken(format!(
                "{} MB did not come to the card",
                bytes as u64 / MB
            )));
        }
        Ok(at)
    }

    fn table(&mut self) -> Res<()> {
        let first = self.blocks.iter().copied().find(|at| *at != 0).unwrap_or(0);
        self.common.text = first;
        // An absent block reads as the first one: a kernel may look one chunk past the end of a
        // text, and uses nothing of it.
        let far: Vec<i64> = self
            .blocks
            .iter()
            .map(|at| {
                if *at == 0 {
                    0
                } else {
                    (*at as i64 - first as i64) / 16
                }
            })
            .collect();
        // SAFETY: the table has as many entries.
        self.check("the table of blocks", unsafe {
            (self.api.copy_in)(self.table, far.as_ptr().cast(), far.len() * 8)
        })
    }

    unsafe fn launch(
        &self,
        function: Handle,
        blocks: u32,
        shared: u32,
        params: *mut c_void,
    ) -> Res<()> {
        let mut list = [params];
        // SAFETY: the caller gives a struct of the size that the kernel declares.
        self.check("cuLaunchKernel", unsafe {
            let threads = self.config.threads;
            (self.api.launch)(
                function,
                blocks,
                1,
                1,
                threads,
                1,
                1,
                shared,
                self.stream,
                list.as_mut_ptr(),
                null_mut(),
            )
        })
    }

    /// Carries out a request. For one that runs kernels it returns before they end: the card itself
    /// writes the answer.
    fn carry_out(
        &mut self,
        shared: &Shared,
        number: u32,
        r: &Request,
        report: &mut Report,
    ) -> Result<(), Bad> {
        let index = r.block as usize % BLOCKS as usize;
        match r.what {
            ADD => {
                let bytes = self.config.shape.chunk as usize * self.config.shape.block as usize;
                self.blocks[index] = self.take(bytes)?;
                self.table()?;
            }
            DROP => {
                let at = std::mem::take(&mut self.blocks[index]);
                self.table()?;
                // SAFETY: no launch runs, and the table does not name the block any more.
                self.check("cuMemFree", unsafe { (self.api.mem_free)(at) })?;
            }
            LOOK => self.now = self.live.read()?,
            _ => self.run(shared, number, r, report)?,
        }
        Ok(())
    }

    fn run(&mut self, shared: &Shared, number: u32, r: &Request, report: &mut Report) -> Res<()> {
        let Config {
            shape,
            threads,
            launch,
            ..
        } = self.config;
        let at = |part| self.host + self.config.at(part) as u64;
        let common = Common {
            number,
            chunks: r.chunks,
            ..self.common
        };
        // SAFETY: the parameters are structs that the kernels declare, and they outlive the calls,
        // which copy them.
        unsafe {
            if r.placed > 0 {
                let blocks = (r.placed * (shape.chunk / 16)).div_ceil(threads);
                let mut place = Place {
                    c: Common {
                        blocks,
                        last: u32::from(r.chunks == 0),
                        ..common
                    },
                    from: at(Part::Chunks),
                    entries: at(Part::Entries),
                    count: r.placed,
                    unused: 0,
                };
                self.launch(self.place, blocks, 0, (&raw mut place).cast())?;
            }
            if r.chunks > 0 {
                if r.listed != 0 {
                    let (from, bytes) = (
                        shared.part(Part::List).cast::<c_void>(),
                        r.chunks as usize * 4,
                    );
                    self.check(
                        "the list",
                        (self.api.copy_in_async)(self.common.list, from, bytes, self.stream),
                    )?;
                }
                let own = if r.kernel == Kernel::Direct as u32 || r.kernel == Kernel::Wide as u32 {
                    threads * 4
                } else {
                    0
                };
                let function = self.kernels[r.kernel as usize % KERNELS.len()];
                // Launches follow each other on whole thread blocks, so only the last one has a
                // part of a block.
                let blocks = r.chunks.div_ceil(threads);
                let params = shared.part(Part::Params);
                if r.measure != 0 {
                    self.check(
                        "cuEventRecord",
                        (self.api.event_record)(self.events[0], self.stream),
                    )?;
                }
                for first in (0..r.chunks).step_by(launch as usize) {
                    let some = (r.chunks - first).min(launch).div_ceil(threads);
                    params.cast::<Common>().write(Common {
                        first,
                        blocks,
                        last: 1,
                        ..common
                    });
                    self.launch(function, some, r.shared + own, params.cast())?;
                }
                if r.measure != 0 {
                    self.check(
                        "cuEventRecord",
                        (self.api.event_record)(self.events[1], self.stream),
                    )?;
                }
            }
            // Under WDDM this sends what waits in the queue of the driver.
            let code = (self.api.stream_query)(self.stream);
            if code != NOT_READY {
                self.check("cuStreamQuery", code)?;
            }
            if r.measure != 0 && r.chunks > 0 {
                self.check("cuStreamSynchronize", (self.api.stream_sync)(self.stream))?;
                let mut ms = 0f32;
                self.check(
                    "cuEventElapsedTime",
                    (self.api.event_elapsed)(&mut ms, self.events[0], self.events[1]),
                )?;
                (report.card_us, report.card_chunks) = (ms * 1000.0, r.chunks);
                report.card_lines = shared.flag(1).load(Ordering::Relaxed);
            }
        }
        Ok(())
    }
}

fn say(report: &mut Report, code: u32, text: &str) {
    let bytes = &text.as_bytes()[..text.len().min(report.text.len())];
    report.text[..bytes.len()].copy_from_slice(bytes);
    (report.code, report.length) = (code, bytes.len() as u32);
}

fn say_bad(report: &mut Report, bad: &Bad) {
    match bad {
        Bad::Refused(why) => say(report, REFUSED, why),
        Bad::Broken(why) => say(report, BROKEN, why),
        Bad::Unfit(why) => say(report, UNFIT, why),
    }
}

/// Answers requests until the parent ends or the driver fails. wake: the event of the parent;
/// parent: its process.
pub fn answer(shared: &Shared, wake: Handle, parent: Handle) {
    // SAFETY: numbers and bytes only.
    let mut report: Report = unsafe { std::mem::zeroed() };
    let publish = |report: &Report, number: u32| {
        // SAFETY: only this side writes the report, and before the number.
        unsafe { std::ptr::write_volatile(&raw mut (*shared.head()).report, *report) };
        shared.done().store(number, Ordering::Release);
    };
    // SAFETY: the parent wrote so many bytes there, and it writes nothing more before we are ready.
    let mut ptx = unsafe {
        std::slice::from_raw_parts(shared.part(Part::Chunks), shared.config().ptx as usize)
    }
    .to_vec();
    ptx.push(0);
    let mut card = match Card::open(shared, ptx) {
        Ok(card) => card,
        Err(bad) => {
            say_bad(&mut report, &bad);
            return publish(&report, 1);
        }
    };
    (report.card, report.now) = (card.live.card, card.now);
    let mut last = 1;
    publish(&report, last);
    loop {
        // SAFETY: both handles are open.
        let woken = unsafe { WaitForMultipleObjects(2, [parent, wake].as_ptr(), 0, u32::MAX) };
        if woken != 1 {
            return;
        }
        let number = shared.ask().load(Ordering::Acquire);
        if number == last {
            continue;
        }
        last = number;
        // SAFETY: the parent wrote the request before its number.
        let request = unsafe { std::ptr::read_volatile(&raw const (*shared.head()).request) };
        say(&mut report, WELL, "");
        let done = card.carry_out(shared, number, &request, &mut report);
        report.now = card.now;
        if let Err(bad) = &done {
            say_bad(&mut report, bad);
        }
        publish(&report, number);
        if matches!(done, Err(Bad::Broken(_) | Bad::Unfit(_))) {
            return;
        }
    }
}

/// The child: gets the number of the parent and those of its handles, after the caller has looked
/// at id(). It never returns, and it ends without the clean-up of the driver, which can hang when
/// the driver has a fault. Windows gives the VRAM back.
pub fn serve(args: &[String]) -> ! {
    let numbers: Vec<usize> = args.iter().filter_map(|arg| arg.parse().ok()).collect();
    // SAFETY: the handles are the parent's, copied into this process. When it has ended they are
    // none, and so do we.
    unsafe {
        if let [parent, section, wake] = numbers[..] {
            let parent = OpenProcess(0x0010_0040, 0, parent as u32); // SYNCHRONIZE | PROCESS_DUP_HANDLE
            let own = |handle: usize| {
                let mut new = null_mut();
                let well = DuplicateHandle(
                    parent,
                    handle as Handle,
                    GetCurrentProcess(),
                    &mut new,
                    0,
                    0,
                    2,
                );
                (well != 0).then_some(new)
            };
            if let (false, Some(section), Some(wake)) = (parent.is_null(), own(section), own(wake))
            {
                if let Ok(shared) = Shared::of(section) {
                    answer(&shared, wake, parent);
                }
            }
        }
        TerminateProcess(GetCurrentProcess(), 0);
    }
    unreachable!("the process has ended")
}
