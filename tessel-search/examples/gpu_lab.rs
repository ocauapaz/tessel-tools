//! For who changes the kernels of the search on the graphics card, src/gpu/kernels/search.cu. The
//! build of tessel-search needs nothing of CUDA: the kernels are in the repository also as PTX, and
//! this makes that file again and proves it.
//!
//!     cargo run --release --example gpu_lab -- <one of these>
//!
//!     ptx <nvrtc>      writes search.ptx from search.cu
//!     pairs <nvrtc>    random texts against PCRE2, with chunks from 32 bytes up
//!     check [folder]   46 patterns in the texts below a folder, with times
//!     life             the end of the process that owns the card, when ours is killed
//!
//! <nvrtc>: the folder with "bin" in it of NVIDIA's compiler library NVRTC 12.9.86, unpacked and
//! not installed, from
//! https://developer.download.nvidia.com/compute/cuda/redist/cuda_nvrtc/windows-x86_64/cuda_nvrtc-windows-x86_64-12.9.86-archive.zip
//! (sha256 1aa0644fa53c8ca34cdc73db17bcc73530557bdd3f582c7bfdbd7916c8b48f65).
//!
//! After a change: ptx, pairs, check, then the tests of tests/gpu. All but ptx fail without a
//! strong NVIDIA card.

#[cfg(windows)]
#[path = "../tests/gpu/data.rs"]
mod data;
#[cfg(windows)]
#[path = "../tests/gpu/fuzz.rs"]
mod fuzz;

#[cfg(windows)]
mod lab {
    use std::ffi::{c_char, c_int, c_void, CStr, CString};
    use std::io::{BufRead, BufReader};
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};

    use tessel_search::gpu::answer::Fault;
    use tessel_search::gpu::automaton::Program;
    use tessel_search::gpu::engine::{id, spawn, Config, Engine, CHILD};
    use tessel_search::gpu::vram::{slow, MB};
    use tessel_search::gpu::{cuda, hash, Side, PTX};
    use tessel_search::search::compile;

    use crate::data::{compare, own_folder, texts_below, truth, Random, Res, PATTERNS};
    use crate::fuzz;

    const KERNELS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/gpu/kernels");

    pub fn run(args: &[&str]) -> Res<()> {
        match args {
            // The engine starts this program as the process that owns the card.
            [CHILD, build, handles @ ..] if *build == id() => {
                cuda::serve(&handles.iter().map(|n| n.to_string()).collect::<Vec<_>>())
            }
            ["ptx", nvrtc] => {
                let path = format!("{KERNELS}/search.ptx");
                std::fs::write(path, ptx(Path::new(nvrtc), 2048)?).map_err(|e| e.to_string())
            }
            ["pairs", nvrtc] => pairs(Path::new(nvrtc)),
            ["check"] => check(own_folder()),
            ["check", folder] => check(Path::new(folder)),
            ["life"] => life(),
            ["holder"] => holder(),
            _ => Err("gpu_lab ptx <nvrtc> | pairs <nvrtc> | check [folder] | life".into()),
        }
    }

    fn said(fault: Fault) -> String {
        format!("{fault:?}")
    }

    /// With this program as the other side, so with these kernels and not those of the executable.
    fn open(config: Config, ptx: &str) -> Res<Engine> {
        let engine = Engine::with(config, ptx, |section, wake| {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            spawn(Command::new(exe), section, wake).map(Some)
        });
        engine.map_err(said)
    }

    // -------------------------------------------------------------------------------- the compiler

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    /// By its full path, so that nothing of the same name beside this program is taken for it.
    fn library(nvrtc: &Path, name: &str) -> Res<*mut c_void> {
        let path = nvrtc.join("bin").join(name);
        let path = std::path::absolute(path).map_err(|e| e.to_string())?;
        let text = path.to_string_lossy();
        let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
        // LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR and LOAD_LIBRARY_SEARCH_SYSTEM32.
        // SAFETY: the path ends with a zero.
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), 0x100 | 0x800) };
        if module.is_null() {
            let error = std::io::Error::last_os_error();
            return Err(format!("{text} did not load: {error}"));
        }
        Ok(module)
    }

    fn symbol(module: *mut c_void, name: &CStr) -> Res<*mut c_void> {
        // SAFETY: the module is loaded.
        let at = unsafe { GetProcAddress(module, name.as_ptr()) };
        if at.is_null() {
            return Err(format!("{name:?} is not there"));
        }
        Ok(at)
    }

    type Handle = *mut c_void;
    type Read<T> = unsafe extern "C" fn(Handle, *mut T) -> c_int;

    /// The kernels for the cards that the gate of vram.rs lets in: compute capability 8.0 and
    /// later.
    fn ptx(nvrtc: &Path, chunk: u32) -> Res<String> {
        let source = std::fs::read_to_string(format!("{KERNELS}/search.cu"));
        let source = source.map_err(|e| e.to_string())?;
        // NVRTC asks for its builtins by name at the first compile: they are loaded already then.
        library(nvrtc, "nvrtc-builtins64_129.dll")?;
        let module = library(nvrtc, "nvrtc64_120_0.dll")?;
        let options = [
            "--gpu-architecture=compute_80".to_string(),
            "-std=c++17".to_string(),
            "-default-device".to_string(),
            format!("-DCHUNK={chunk}"),
        ];
        let text = CString::new(source.as_str()).map_err(|e| e.to_string())?;
        let options = options.map(|option| CString::new(option).unwrap_or_default());
        let options = options.each_ref().map(|option| option.as_ptr());
        // SAFETY: the types are those of nvrtc.h, and each buffer has the size that NVRTC names.
        unsafe {
            type Create = unsafe extern "C" fn(
                *mut Handle,
                *const c_char,
                *const c_char,
                c_int,
                *const *const c_char,
                *const *const c_char,
            ) -> c_int;
            type Compile = unsafe extern "C" fn(Handle, c_int, *const *const c_char) -> c_int;
            let create: Create = std::mem::transmute(symbol(module, c"nvrtcCreateProgram")?);
            let compile: Compile = std::mem::transmute(symbol(module, c"nvrtcCompileProgram")?);
            let read = |size: &CStr, text: &CStr, program| -> Res<String> {
                let size: Read<usize> = std::mem::transmute(symbol(module, size)?);
                let text: Read<u8> = std::mem::transmute(symbol(module, text)?);
                let mut length = 0;
                size(program, &mut length);
                let mut out = vec![0u8; length.max(1)];
                text(program, out.as_mut_ptr());
                out.pop();
                String::from_utf8(out).map_err(|e| e.to_string())
            };
            let mut program = null_mut();
            if create(&mut program, text.as_ptr(), null(), 0, null(), null()) != 0 {
                return Err("nvrtcCreateProgram failed".into());
            }
            let code = compile(program, options.len() as c_int, options.as_ptr());
            let messages = read(c"nvrtcGetProgramLogSize", c"nvrtcGetProgramLog", program)?;
            if code != 0 {
                return Err(format!("nvrtcCompileProgram: {code}\n{messages}"));
            }
            if !messages.trim().is_empty() {
                eprintln!("{messages}");
            }
            let body = read(c"nvrtcGetPTXSize", c"nvrtcGetPTX", program)?;
            let hash = hash(&source);
            Ok(format!(
                "// Made from search.cu, fnv1a {hash:016x}, CHUNK {chunk}, by NVRTC 12.9.86: gpu_lab ptx.\n{body}"
            ))
        }
    }

    // ---------------------------------------------------------------------------------- the checks

    fn pairs(nvrtc: &Path) -> Res<()> {
        let mut random = Random(0x5EED);
        for chunk in [32, 64, 256, 2048] {
            let ptx = ptx(nvrtc, chunk)?;
            for config in fuzz::shapes(chunk) {
                let mut engine = open(config, &ptx)?;
                engine.measure = 5;
                let shape = config.shape;
                let count = fuzz::pairs(&mut engine, shape, 2_000, &mut random)?;
                println!("{shape:?}, pairs: {count:?}");
                let step = (chunk * chunk / 4096).max(1) as usize;
                if shape.block == 32 && config.threads == 32 {
                    let count = fuzz::lengths(&mut engine, shape, step, &mut random)?;
                    println!("{shape:?}, lengths: {count:?}");
                }
                drop(engine);
                let mut engine = open(Config { most: 6, ..config }, &ptx)?;
                let count = fuzz::sequences(&mut engine, shape, 100, &mut random)?;
                println!("{shape:?}, sequences: {count:?}");
            }
        }
        println!("all equal");
        Ok(())
    }

    fn at(times: &mut [f64], share: f64) -> f64 {
        times.sort_by(f64::total_cmp);
        times[((times.len() - 1) as f64 * share) as usize]
    }

    /// The patterns of the measurements, and some that match in most lines, which take the card the
    /// longest. Also an error when the VRAM policy would take a healthy card for one that Windows
    /// moved our memory from.
    fn check(folder: &Path) -> Res<()> {
        const ROUNDS: usize = 20;
        let texts = texts_below(folder)?;
        let bytes: usize = texts.iter().map(Vec::len).sum();
        let mut engine = open(Config::new(512 * MB), PTX)?;
        let start = Instant::now();
        let slots: Result<Vec<_>, Fault> = texts.iter().map(|text| engine.put(text)).collect();
        let slots = slots.map_err(said)?;
        engine.flush().map_err(said)?;
        let ms = start.elapsed().as_secs_f64() * 1e3;
        let (now, card) = (engine.look().map_err(said)?, engine.card());
        println!("{card:?}");
        println!(
            "{} texts of {:.1} MB in {ms:.0} ms; {} MB ours, {} MB free",
            texts.len(),
            bytes as f64 / 1e6,
            now.used / MB,
            now.free / MB
        );
        println!("pattern: ms on the card p50, p95, longest; ms of the search p50, p95; lines");
        let dense = [
            ("dense1", r"\s+$"),
            ("dense2", "="),
            ("dense3", r"\d+"),
            ("dense4", "e"),
        ];
        let (mut wrong, mut slowest) = (0, 0);
        for (name, pattern) in PATTERNS.into_iter().chain(dense) {
            let regex = compile(pattern)?;
            let program = match Program::build(pattern, true) {
                Ok(program) => program,
                Err(why) => {
                    println!("{name}: CPU, {why}");
                    continue;
                }
            };
            let (mut on_card, mut whole, mut late) = (Vec::new(), Vec::new(), 0);
            let mut told = Err(Fault::Stale);
            engine.measure = 1;
            for _ in 0..ROUNDS {
                let start = Instant::now();
                told = engine.search(&program, &slots);
                whole.push(start.elapsed().as_secs_f64() * 1e3);
                engine.look().map_err(said)?;
                let time = engine.card_time();
                late += usize::from(slow(&time, card.bandwidth));
                on_card.push(f64::from(time.ms));
            }
            let want = truth(&regex, &texts)?;
            let verdict = match &told {
                Err(Fault::TooMany(lines)) => format!("CPU, {lines} lines to check"),
                Err(fault) => return Err(said(fault.clone())),
                Ok(told) => match compare(&regex, &texts, &want, told) {
                    Ok(checked) => format!("equal, {checked} checked"),
                    Err(why) => {
                        wrong += 1;
                        format!("NOT EQUAL: {why}")
                    }
                },
            };
            slowest += late;
            let late = match late {
                0 => String::new(),
                late => format!("; SLOW in {late} of {ROUNDS}"),
            };
            println!(
                "{name} {:?}: {:.2} {:.2} {:.2}; {:.2} {:.2}; {}: {verdict}{late}",
                program.kernel,
                at(&mut on_card, 0.5),
                at(&mut on_card, 0.95),
                at(&mut on_card, 1.0),
                at(&mut whole, 0.5),
                at(&mut whole, 0.95),
                want.len()
            );
        }
        if wrong + slowest > 0 {
            return Err(format!(
                "{wrong} patterns not equal, {slowest} searches called slow"
            ));
        }
        Ok(())
    }

    // ------------------------------------------------------------------------ the end of a process

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, process: u32) -> Handle;
        fn WaitForSingleObject(handle: Handle, ms: u32) -> u32;
    }

    /// A parent with an engine: life() starts it and kills it.
    fn holder() -> Res<()> {
        let mut number = 0;
        let engine = Engine::with(Config::new(256 * MB), PTX, |section, wake| {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let (child, job) = spawn(Command::new(exe), section, wake)?;
            number = child.id();
            Ok(Some((child, job)))
        });
        let _engine = engine.map_err(said)?;
        println!("{number}");
        std::thread::sleep(Duration::from_secs(60));
        Ok(())
    }

    fn life() -> Res<()> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let parent = Command::new(exe)
            .arg("holder")
            .stdout(Stdio::piped())
            .spawn();
        let mut parent = parent.map_err(|e| e.to_string())?;
        let mut line = String::new();
        let out = parent.stdout.take().ok_or("no output")?;
        BufReader::new(out)
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        let number = line.trim().parse().map_err(|_| "the engine did not open")?;
        // SAFETY: SYNCHRONIZE alone, for a process that our own child started.
        let child = unsafe { OpenProcess(0x0010_0000, 0, number) };
        if child.is_null() {
            return Err(format!("no process {number}"));
        }
        let start = Instant::now();
        parent.kill().map_err(|e| e.to_string())?;
        // SAFETY: the handle is open.
        let ended = unsafe { WaitForSingleObject(child, 10_000) } == 0;
        let ms = start.elapsed().as_millis();
        parent.wait().map_err(|e| e.to_string())?;
        println!("the parent was killed: its child ended ({ended}) after {ms} ms");
        ended
            .then_some(())
            .ok_or("a child outlived its parent".into())
    }
}

fn main() -> std::process::ExitCode {
    #[cfg(windows)]
    let done = {
        let args: Vec<String> = std::env::args().skip(1).collect();
        lab::run(&args.iter().map(String::as_str).collect::<Vec<_>>())
    };
    #[cfg(not(windows))]
    let done = Err::<(), &str>("gpu_lab needs Windows and an NVIDIA card");
    match done {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("error: {why}");
            std::process::ExitCode::FAILURE
        }
    }
}
