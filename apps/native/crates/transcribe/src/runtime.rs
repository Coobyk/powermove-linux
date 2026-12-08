//! The transcribe.cpp C API (v0.3.1, header 57b1af43650f195d), loaded from the
//! library main ships (`@transcribe-cpp/darwin-arm64-metal`). The library's
//! `contract.json` and every struct size are checked before any call, so a
//! drifted library refuses with a reason instead of faulting in native code.
use libloading::{Library, Symbol};
use std::{
    ffi::{CStr, CString, OsStr, c_char, c_int, c_void},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub const VERSION: &str = "0.3.1";
pub const HEADER_HASH: &str = "57b1af43650f195d";
pub const SAMPLE_RATE: usize = 16_000;
const ERR_ABORTED: c_int = 13;
const ERR_OUTPUT_TRUNCATED: c_int = 18;
const ERR_OUTPUT_REPETITION: c_int = 19;
const TIMESTAMPS_AUTO: c_int = 1;
const BACKEND_AUTO: c_int = 0;

/// The backend `PM_TRANSCRIBE_BACKEND` asks for (`auto`, `cpu`, `cpu-accel`,
/// `vulkan`, `cuda`, `metal`, `rocm`); anything else, or unset, is auto, which
/// takes the first GPU that initialises and otherwise the CPU.
pub fn backend_request(value: Option<&str>) -> c_int {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("cpu") => 1,
        Some("metal") => 2,
        Some("vulkan") => 3,
        Some("cpu-accel" | "cpu_accel") => 4,
        Some("cuda") => 5,
        Some("rocm") => 6,
        _ => BACKEND_AUTO,
    }
}

#[repr(C)]
struct ModelLoadParams {
    struct_size: u64,
    backend: c_int,
    device: *mut c_void,
}
#[repr(C)]
struct SessionParams {
    struct_size: u64,
    n_threads: c_int,
    kv_type: c_int,
    n_ctx: i32,
}
#[repr(C)]
struct RunParams {
    struct_size: u64,
    task: c_int,
    timestamps: c_int,
    pnc: c_int,
    itn: c_int,
    diarize: c_int,
    language: *const c_char,
    target_language: *const c_char,
    keep_special_tags: bool,
    family: *mut c_void,
    spec_k_drafts: i32,
    vocabulary: *mut c_void,
    n_vocabulary: i32,
    prompt: *const c_char,
    prefix: *const c_char,
}
#[repr(C)]
struct Capabilities {
    struct_size: u64,
    native_sample_rate: i32,
    n_languages: c_int,
    languages: *const *const c_char,
    max_timestamp_kind: c_int,
    supports_language_detect: bool,
    supports_translate: bool,
    supports_streaming: bool,
    supports_spec_decode: bool,
    max_audio_ms: i64,
    n_translate_target_languages: c_int,
    translate_target_languages: *const *const c_char,
}
#[repr(C)]
struct Segment {
    struct_size: u64,
    t0_ms: i64,
    t1_ms: i64,
    first_word: c_int,
    n_words: c_int,
    first_token: c_int,
    n_tokens: c_int,
    text: *const c_char,
    speaker_id: i32,
}
#[repr(C)]
struct Word {
    struct_size: u64,
    t0_ms: i64,
    t1_ms: i64,
    seg_index: c_int,
    first_token: c_int,
    n_tokens: c_int,
    text: *const c_char,
}
/// (ABI kind, Rust size) for every struct this binding passes.
fn layouts() -> [(c_int, usize, &'static str); 6] {
    use std::mem::size_of;
    [
        (0, size_of::<ModelLoadParams>(), "model load params"),
        (1, size_of::<SessionParams>(), "session params"),
        (2, size_of::<RunParams>(), "run params"),
        (4, size_of::<Capabilities>(), "capabilities"),
        (6, size_of::<Segment>(), "segment"),
        (7, size_of::<Word>(), "word"),
    ]
}

/// One segment of a run: its text, times and the words it holds.
#[derive(Clone, Debug, PartialEq)]
pub struct RunSegment {
    pub text: String,
    pub t0_ms: i64,
    pub t1_ms: i64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct RunWord {
    pub text: String,
    pub t0_ms: i64,
    pub t1_ms: i64,
    pub segment: i32,
}
/// What one run heard (main's `EngineResult`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunResult {
    pub text: String,
    pub language: String,
    pub segments: Vec<RunSegment>,
    pub words: Vec<RunWord>,
}
#[derive(Debug)]
pub enum Error {
    /// The runtime can't load or doesn't match this binding.
    Runtime(String),
    /// The library refused a call (its own status text).
    Call(String),
    /// Cancelled through the run's abort flag.
    Cancelled,
    /// The decoder stopped repeating or running long; this is what it heard.
    Partial(Box<RunResult>),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Runtime(s) | Self::Call(s) => f.write_str(s),
            Self::Cancelled => f.write_str("Transcription was cancelled."),
            Self::Partial(_) => f.write_str("The transcription stopped early."),
        }
    }
}
impl std::error::Error for Error {}
type Result<T> = std::result::Result<T, Error>;

/// The loaded runtime. Keep one per process; models borrow it.
pub struct Runtime {
    lib: Library,
    dir: PathBuf,
}
fn reinstall(problem: impl std::fmt::Display) -> Error {
    Error::Runtime(format!(
        "Transcription can’t start: {problem}. Reinstall Powermove."
    ))
}
/// '0.3.1' from '0.3.1.post2' or '0.3.1-beta' (the binding's own rule).
fn base(version: &str) -> &str {
    let version = version.trim();
    let end = version
        .char_indices()
        .scan(false, |dot, (i, c)| {
            let keep = c.is_ascii_digit() || c == '.' && !*dot;
            *dot = c == '.';
            keep.then_some(i + c.len_utf8())
        })
        .last()
        .unwrap_or(0);
    version[..end].trim_end_matches('.')
}
/// The runtime library's file name on this platform.
pub fn library_name() -> &'static str {
    #[cfg(target_os = "macos")]
    return "libtranscribe.dylib";
    #[cfg(target_os = "windows")]
    return "transcribe.dll";
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    "libtranscribe.so"
}
fn complete(dir: &Path) -> bool {
    dir.join("contract.json").is_file() && dir.join(library_name()).is_file()
}
fn push(out: &mut Vec<PathBuf>, dir: PathBuf) {
    #[cfg(target_os = "linux")]
    let dirs = [
        dir.clone(),
        dir.join("transcribe-cuda"),
        dir.join("transcribe"),
    ];
    #[cfg(not(target_os = "linux"))]
    let dirs = [dir.clone(), dir.join("transcribe")];
    for dir in dirs {
        if !out.contains(&dir) {
            out.push(dir);
        }
    }
}
/// Runtime folders to try, most local first. On macOS this includes the app
/// bundle's `Contents/Frameworks` (and the existing `Contents/Resources`
/// layout); on Linux it includes the executable's lib layout, entries of
/// `LD_LIBRARY_PATH`, the user's XDG data folder and system lib folders.
pub fn candidate_dirs_from(
    executable: Option<&Path>,
    home: Option<&Path>,
    ld_library_path: Option<&OsStr>,
) -> Vec<PathBuf> {
    let mut out = vec![];
    if let Some(exe) = executable
        && let Some(bin) = exe.parent()
    {
        #[cfg(target_os = "macos")]
        if let Some(contents) = bin.parent() {
            push(&mut out, contents.join("Frameworks"));
            push(&mut out, contents.join("Resources").join("transcribe"));
        }
        #[cfg(target_os = "linux")]
        {
            push(&mut out, bin.to_path_buf());
            if let Some(prefix) = bin.parent() {
                push(&mut out, prefix.join("lib"));
                push(&mut out, prefix.join("lib/powermove"));
                push(&mut out, prefix.join("share/powermove"));
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(paths) = ld_library_path {
            for dir in std::env::split_paths(paths) {
                push(&mut out, dir);
            }
        }
        if let Some(home) = home {
            push(&mut out, home.join(".local/share/powermove"));
        }
        for dir in [
            "/usr/local/lib/powermove",
            "/usr/lib/powermove",
            "/opt/powermove/lib",
        ] {
            push(&mut out, PathBuf::from(dir));
        }
    }
    out
}
/// Whether `dir` is the CUDA lane (it ships `libggml-cuda.so`). That lane's
/// CPU fallback is ggml's baseline x86-64 build, so it is only worth taking
/// when CUDA itself will start.
#[cfg(target_os = "linux")]
pub fn is_cuda_lane(dir: &Path) -> bool {
    dir.join("libggml-cuda.so").is_file()
}
/// The runtime to load from complete folders in preference order: the first
/// CUDA lane whose CUDA libraries resolve (unless the CPU or Vulkan is asked
/// for by name), else the first other runtime, else the first at all.
#[cfg(target_os = "linux")]
pub fn choose(
    dirs: impl IntoIterator<Item = PathBuf>,
    request: c_int,
    cuda_ready: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = dirs.into_iter().filter(|d| complete(d)).collect();
    let wants_cuda = matches!(request, BACKEND_AUTO | 5);
    if wants_cuda && let Some(dir) = dirs.iter().find(|d| is_cuda_lane(d) && cuda_ready(d)) {
        return Some(dir.clone());
    }
    dirs.iter()
        .find(|d| !is_cuda_lane(d))
        .or(dirs.first())
        .cloned()
}
/// [`choose`] for this process: `PM_TRANSCRIBE_BACKEND` and [`cuda::ready`].
#[cfg(target_os = "linux")]
pub fn choose_here(dirs: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    choose(
        dirs,
        backend_request(std::env::var("PM_TRANSCRIBE_BACKEND").ok().as_deref()),
        cuda::ready,
    )
}
/// The CUDA 12 user-space libraries the CUDA lane's `libggml-cuda.so` links
/// against. ggml opens that module from its own folder, so libraries in a
/// CUDA toolkit or a Python wheel off the loader path would leave it
/// unloadable; they are loaded globally first, which satisfies its
/// dependencies by soname.
#[cfg(target_os = "linux")]
pub mod cuda {
    use libloading::os::unix::{Library, RTLD_GLOBAL, RTLD_NOW};
    use std::{
        path::{Path, PathBuf},
        sync::{Mutex, OnceLock},
    };
    /// In load order (cuBLAS needs cuBLASLt).
    pub const LIBRARIES: [&str; 3] = ["libcudart.so.12", "libcublasLt.so.12", "libcublas.so.12"];
    /// Folders searched before the loader's own path: `PM_CUDA_LIBRARY_PATH`,
    /// the runtime folder, then the CUDA 12 toolkit's usual homes.
    pub fn search_dirs(runtime: &Path, env: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = env
            .map(|v| std::env::split_paths(v).collect())
            .unwrap_or_default();
        out.push(runtime.to_path_buf());
        out.push("/usr/local/cuda/lib64".into());
        out.push("/usr/local/cuda/targets/x86_64-linux/lib".into());
        out.push("/usr/local/cuda/targets/sbsa-linux/lib".into());
        let mut versioned: Vec<PathBuf> = std::fs::read_dir("/usr/local")
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("cuda-12"))
            })
            .map(|p| p.join("lib64"))
            .collect();
        versioned.sort();
        out.extend(versioned.into_iter().rev());
        out
    }
    fn open(name: &str, dirs: &[PathBuf]) -> Result<Library, String> {
        let mut last = None;
        for path in dirs.iter().map(|d| d.join(name)).filter(|p| p.is_file()) {
            // SAFETY: a CUDA runtime library; its initialisers only register
            // with the driver.
            match unsafe { Library::open(Some(&path), RTLD_NOW | RTLD_GLOBAL) } {
                Ok(lib) => return Ok(lib),
                Err(e) => last = Some(e.to_string()),
            }
        }
        // SAFETY: as above, from the loader's own search path.
        unsafe { Library::open(Some(name), RTLD_NOW | RTLD_GLOBAL) }
            .map_err(|e| last.unwrap_or_else(|| e.to_string()))
    }
    /// Loads the NVIDIA driver and the CUDA libraries for `runtime`, or says
    /// which is missing. Loaded libraries stay for the process.
    pub fn preload(runtime: &Path) -> Result<(), String> {
        static KEPT: Mutex<Vec<Library>> = Mutex::new(vec![]);
        let dirs = search_dirs(runtime, std::env::var_os("PM_CUDA_LIBRARY_PATH").as_deref());
        let mut libs = vec![
            open("libcuda.so.1", &[]).map_err(|_| "no NVIDIA driver (libcuda.so.1)".to_string())?,
        ];
        for name in LIBRARIES {
            libs.push(open(name, &dirs).map_err(|e| format!("{name} is missing ({e})"))?);
        }
        KEPT.lock().unwrap_or_else(|e| e.into_inner()).extend(libs);
        Ok(())
    }
    /// [`preload`] once per process, logging why CUDA is unavailable.
    pub fn ready(runtime: &Path) -> bool {
        static READY: OnceLock<Mutex<Vec<(PathBuf, bool)>>> = OnceLock::new();
        let seen = READY.get_or_init(Default::default);
        let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, ok)) = seen.iter().find(|(d, _)| d == runtime) {
            return *ok;
        }
        let ok = match preload(runtime) {
            Ok(()) => true,
            Err(why) => {
                eprintln!(
                    "transcribe: CUDA runtime at {} not used: {why}",
                    runtime.display()
                );
                false
            }
        };
        seen.push((runtime.to_path_buf(), ok));
        ok
    }
}
/// [`candidate_dirs_from`] for this process and user.
pub fn candidate_dirs() -> Vec<PathBuf> {
    candidate_dirs_from(
        std::env::current_exe().ok().as_deref(),
        std::env::var_os("HOME").map(PathBuf::from).as_deref(),
        std::env::var_os("LD_LIBRARY_PATH").as_deref(),
    )
}
/// The runtime folder of [`candidate_dirs`] to load: on Linux by
/// [`choose_here`], elsewhere the first complete one.
pub fn discovered_dir() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    return choose_here(candidate_dirs());
    #[cfg(not(target_os = "linux"))]
    candidate_dirs().into_iter().find(|d| complete(d))
}
impl Runtime {
    /// Load the first complete discovered runtime folder.
    pub fn load_discovered() -> Result<Self> {
        let mut incomplete = false;
        if let Some(dir) = discovered_dir() {
            return Self::load(&dir);
        }
        for dir in candidate_dirs() {
            incomplete |= dir.join("contract.json").exists() || dir.join(library_name()).exists();
        }
        Err(Error::Runtime(if incomplete {
            "The transcription runtime is incomplete. Reinstall Powermove.".into()
        } else {
            "The transcription runtime is missing. Reinstall Powermove.".into()
        }))
    }
    /// Load `dir`'s platform runtime library after checking `dir/contract.json`
    /// (main's `verifyRuntime`) and initialise its backends from `dir`.
    pub fn load(dir: &Path) -> Result<Self> {
        let contract: serde_json::Value = std::fs::read(dir.join("contract.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or_else(|| {
                Error::Runtime(
                    "The transcription runtime is incomplete. Reinstall Powermove.".into(),
                )
            })?;
        let hash = contract["header_hash"].as_str().unwrap_or("unknown");
        if hash != HEADER_HASH {
            return Err(reinstall(format!(
                "the transcription runtime was built for header {hash}, but its binding expects {HEADER_HASH}"
            )));
        }
        if let Some(version) = contract["version"].as_str()
            && base(version) != base(VERSION)
        {
            return Err(reinstall(format!(
                "the transcription runtime is version {version}, but its binding is {VERSION}"
            )));
        }
        // The CUDA lane's backend module finds its CUDA libraries only once
        // they are loaded (a toolkit or wheel folder is off the loader path).
        #[cfg(target_os = "linux")]
        if is_cuda_lane(dir) {
            cuda::ready(dir);
        }
        // SAFETY: loading the library runs its initialisers; it is the pinned
        // build whose contract was checked above.
        let lib = unsafe { Library::new(dir.join(library_name())) }
            .map_err(|e| reinstall(format!("its library didn’t load ({e})")))?;
        let runtime = Self {
            lib,
            dir: dir.to_owned(),
        };
        let size: Symbol<unsafe extern "C" fn(c_int) -> u64> =
            runtime.symbol("transcribe_abi_struct_size")?;
        for (kind, ours, name) in layouts() {
            // SAFETY: a pure query of the library's struct table.
            let theirs = unsafe { size(kind) };
            if theirs != ours as u64 {
                return Err(reinstall(format!(
                    "its {name} are {theirs} bytes, but this binding passes {ours}"
                )));
            }
        }
        let path = CString::new(runtime.dir.to_string_lossy().as_bytes())
            .map_err(|_| reinstall("its folder name has a NUL byte"))?;
        let init: Symbol<unsafe extern "C" fn(*const c_char) -> c_int> =
            runtime.symbol("transcribe_init_backends")?;
        // SAFETY: a NUL-terminated folder path, read during the call.
        let status = unsafe { init(path.as_ptr()) };
        if status != 0 {
            let fallback: Symbol<unsafe extern "C" fn() -> c_int> =
                runtime.symbol("transcribe_init_backends_default")?;
            // SAFETY: no arguments.
            runtime.check(unsafe { fallback() }, "starting the transcription backends")?;
        }
        Ok(runtime)
    }
    fn symbol<T>(&self, name: &str) -> Result<Symbol<'_, T>> {
        // SAFETY: each caller names the C signature it was generated with.
        unsafe { self.lib.get(name.as_bytes()) }
            .map_err(|_| reinstall(format!("its library lacks {name}")))
    }
    fn status_text(&self, status: c_int) -> String {
        let Ok(text) =
            self.symbol::<unsafe extern "C" fn(c_int) -> *const c_char>("transcribe_status_string")
        else {
            return format!("status {status}");
        };
        // SAFETY: the library returns a static NUL-terminated string.
        unsafe { owned(text(status)) }
    }
    fn check(&self, status: c_int, doing: &str) -> Result<()> {
        if status == 0 {
            Ok(())
        } else {
            Err(Error::Call(format!(
                "{doing}: {}",
                self.status_text(status)
            )))
        }
    }
    /// Load one GGUF model (main's `TranscribeModel.load(file, {backend:'auto'})`)
    /// with a session of `threads` threads.
    pub fn model(&self, file: &Path, threads: usize) -> Result<Model<'_>> {
        let path = CString::new(file.to_string_lossy().as_bytes())
            .map_err(|_| Error::Call("The model path has a NUL byte.".into()))?;
        let init: Symbol<unsafe extern "C" fn(*mut ModelLoadParams)> =
            self.symbol("transcribe_model_load_params_init")?;
        let load: Symbol<
            unsafe extern "C" fn(*const c_char, *const ModelLoadParams, *mut *mut c_void) -> c_int,
        > = self.symbol("transcribe_model_load_file")?;
        let requested = backend_request(std::env::var("PM_TRANSCRIBE_BACKEND").ok().as_deref());
        let mut handle = std::ptr::null_mut();
        let mut status = 0;
        // A backend asked for by name that this machine lacks (no CUDA
        // driver, no Vulkan device) falls back to auto rather than failing.
        for backend in [requested, BACKEND_AUTO] {
            let mut params = ModelLoadParams {
                struct_size: 0,
                backend: 0,
                device: std::ptr::null_mut(),
            };
            handle = std::ptr::null_mut();
            // SAFETY: the init fills our checked-size struct; load reads it and the path.
            status = unsafe {
                init(&mut params);
                params.backend = backend;
                load(path.as_ptr(), &params, &mut handle)
            };
            if status == 0 || backend == BACKEND_AUTO {
                break;
            }
        }
        self.check(status, "loading the model")?;
        let mut model = Model {
            runtime: self,
            handle,
            session: std::ptr::null_mut(),
            languages: vec![],
        };
        model.languages = model.capabilities()?;
        let init: Symbol<unsafe extern "C" fn(*mut SessionParams)> =
            self.symbol("transcribe_session_params_init")?;
        let open: Symbol<
            unsafe extern "C" fn(*mut c_void, *const SessionParams, *mut *mut c_void) -> c_int,
        > = self.symbol("transcribe_session_init")?;
        let mut params = SessionParams {
            struct_size: 0,
            n_threads: 0,
            kv_type: 0,
            n_ctx: 0,
        };
        // SAFETY: as above; the model handle is live.
        unsafe {
            init(&mut params);
            params.n_threads = threads.clamp(1, 64) as c_int;
            self.check(
                open(handle, &params, &mut model.session),
                "starting a session",
            )?;
        }
        Ok(model)
    }
}
/// A loaded model and its session. Dropping frees both.
pub struct Model<'a> {
    runtime: &'a Runtime,
    handle: *mut c_void,
    session: *mut c_void,
    /// The model's own language tags (Nemotron says de-DE where we say de).
    pub languages: Vec<String>,
}
// SAFETY: transcribe.cpp handles are used from one thread at a time; `Model`
// is moved to the transcription worker, never shared.
unsafe impl Send for Model<'_> {}
/// SAFETY: `p` is null or a NUL-terminated string the library keeps alive.
unsafe fn owned(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}
extern "C" fn abort_requested(flag: *mut c_void) -> bool {
    // SAFETY: `flag` is the AtomicBool `run` registered and outlives the run.
    unsafe { &*(flag as *const AtomicBool) }.load(Ordering::Relaxed)
}
impl Model<'_> {
    /// The backend the model landed on (`CPU`, `Vulkan0`, `CUDA0`, `Metal`...).
    pub fn backend(&self) -> Option<String> {
        let name: Symbol<unsafe extern "C" fn(*mut c_void) -> *const c_char> =
            self.runtime.symbol("transcribe_model_backend").ok()?;
        // SAFETY: the handle is live; the name is owned by the model.
        Some(unsafe { owned(name(self.handle)) }).filter(|n| !n.is_empty())
    }
    fn capabilities(&self) -> Result<Vec<String>> {
        let rt = self.runtime;
        let init: Symbol<unsafe extern "C" fn(*mut Capabilities)> =
            rt.symbol("transcribe_capabilities_init")?;
        let get: Symbol<unsafe extern "C" fn(*mut c_void, *mut Capabilities) -> c_int> =
            rt.symbol("transcribe_model_get_capabilities")?;
        // SAFETY: zeroed then initialised by the library; read back after the call.
        unsafe {
            let mut caps: Capabilities = std::mem::zeroed();
            init(&mut caps);
            rt.check(get(self.handle, &mut caps), "reading the model's languages")?;
            Ok((0..caps.n_languages.max(0) as usize)
                .map(|i| owned(*caps.languages.add(i)))
                .collect())
        }
    }
    /// The model's tag for a language: exact, else its first regional form.
    pub fn language(&self, language: Option<&str>) -> Option<String> {
        let lower = language?.to_lowercase();
        self.languages
            .iter()
            .find(|t| t.to_lowercase() == lower)
            .or_else(|| {
                self.languages
                    .iter()
                    .find(|t| t.to_lowercase().starts_with(&format!("{lower}-")))
            })
            .cloned()
    }
    /// One run over 16 kHz mono samples with automatic timestamps (main's
    /// `session.run(samples, {timestamps:'auto', language})`). `cancel` aborts.
    pub fn run(
        &mut self,
        samples: &[f32],
        language: Option<&str>,
        cancel: &AtomicBool,
    ) -> Result<RunResult> {
        let rt = self.runtime;
        let init: Symbol<unsafe extern "C" fn(*mut RunParams)> =
            rt.symbol("transcribe_run_params_init")?;
        let run: Symbol<
            unsafe extern "C" fn(*mut c_void, *const f32, c_int, *const RunParams) -> c_int,
        > = rt.symbol("transcribe_run")?;
        let set_abort: Symbol<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void)> =
            rt.symbol("transcribe_set_abort_callback")?;
        let language = language
            .map(|l| CString::new(l).map_err(|_| Error::Call("Invalid language tag.".into())))
            .transpose()?;
        // SAFETY: the params come from the library's init with our checked size;
        // samples and the language outlive the call; the abort flag outlives it
        // and is unregistered before returning.
        let status = unsafe {
            let mut params: RunParams = std::mem::zeroed();
            init(&mut params);
            params.timestamps = TIMESTAMPS_AUTO;
            if let Some(language) = &language {
                params.language = language.as_ptr();
            }
            set_abort(
                self.session,
                abort_requested as *mut c_void,
                cancel as *const AtomicBool as *mut c_void,
            );
            let status = run(
                self.session,
                samples.as_ptr(),
                samples.len().min(i32::MAX as usize) as c_int,
                &params,
            );
            set_abort(self.session, std::ptr::null_mut(), std::ptr::null_mut());
            status
        };
        if cancel.load(Ordering::Relaxed) || status == ERR_ABORTED {
            return Err(Error::Cancelled);
        }
        if status == ERR_OUTPUT_TRUNCATED || status == ERR_OUTPUT_REPETITION {
            return Err(Error::Partial(Box::new(self.result()?)));
        }
        rt.check(status, "transcribing")?;
        self.result()
    }
    fn result(&self) -> Result<RunResult> {
        let rt = self.runtime;
        let text: Symbol<unsafe extern "C" fn(*mut c_void) -> *const c_char> =
            rt.symbol("transcribe_full_text")?;
        let detected: Symbol<unsafe extern "C" fn(*mut c_void) -> *const c_char> =
            rt.symbol("transcribe_detected_language")?;
        let count: Symbol<unsafe extern "C" fn(*mut c_void) -> c_int> =
            rt.symbol("transcribe_n_segments")?;
        let words: Symbol<unsafe extern "C" fn(*mut c_void) -> c_int> =
            rt.symbol("transcribe_n_words")?;
        let segment_init: Symbol<unsafe extern "C" fn(*mut Segment)> =
            rt.symbol("transcribe_segment_init")?;
        let segment: Symbol<unsafe extern "C" fn(*mut c_void, c_int, *mut Segment) -> c_int> =
            rt.symbol("transcribe_get_segment")?;
        let word_init: Symbol<unsafe extern "C" fn(*mut Word)> =
            rt.symbol("transcribe_word_init")?;
        let word: Symbol<unsafe extern "C" fn(*mut c_void, c_int, *mut Word) -> c_int> =
            rt.symbol("transcribe_get_word")?;
        // SAFETY: accessors on the live session's last result; structs are
        // initialised by the library and strings copied before the next call.
        unsafe {
            let mut out = RunResult {
                text: owned(text(self.session)),
                language: owned(detected(self.session)),
                ..Default::default()
            };
            for i in 0..count(self.session).max(0) {
                let mut s: Segment = std::mem::zeroed();
                segment_init(&mut s);
                rt.check(segment(self.session, i, &mut s), "reading a segment")?;
                out.segments.push(RunSegment {
                    text: owned(s.text),
                    t0_ms: s.t0_ms,
                    t1_ms: s.t1_ms,
                });
            }
            for i in 0..words(self.session).max(0) {
                let mut w: Word = std::mem::zeroed();
                word_init(&mut w);
                rt.check(word(self.session, i, &mut w), "reading a word")?;
                out.words.push(RunWord {
                    text: owned(w.text),
                    t0_ms: w.t0_ms,
                    t1_ms: w.t1_ms,
                    segment: w.seg_index,
                });
            }
            Ok(out)
        }
    }
}
impl Drop for Model<'_> {
    fn drop(&mut self) {
        // SAFETY: handles this value owns, freed once, session first.
        unsafe {
            if !self.session.is_null()
                && let Ok(free) = self
                    .runtime
                    .symbol::<unsafe extern "C" fn(*mut c_void)>("transcribe_session_free")
            {
                free(self.session);
            }
            if !self.handle.is_null()
                && let Ok(free) = self
                    .runtime
                    .symbol::<unsafe extern "C" fn(*mut c_void)>("transcribe_model_free")
            {
                free(self.handle);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn versions_compare_by_their_numeric_base() {
        assert_eq!(base("0.3.1.post2"), "0.3.1");
        assert_eq!(base("0.3.1-beta"), "0.3.1");
        assert_eq!(base(" 0.3.1 "), "0.3.1");
    }
    #[test]
    fn platform_library_name_and_candidates_cover_their_platform_roots() {
        #[cfg(target_os = "macos")]
        assert_eq!(library_name(), "libtranscribe.dylib");
        #[cfg(target_os = "linux")]
        assert_eq!(library_name(), "libtranscribe.so");
        let home = Path::new("/home/tester");
        let ld = OsStr::new("/opt/custom/lib:/lib/transcribe-cpp");
        let dirs = candidate_dirs_from(
            Some(Path::new("/opt/powermove/bin/powermove")),
            Some(home),
            Some(ld),
        );
        #[cfg(target_os = "linux")]
        for expected in [
            "/opt/powermove/bin",
            "/opt/powermove/lib",
            "/opt/custom/lib",
            "/home/tester/.local/share/powermove",
            "/usr/lib/powermove",
        ] {
            assert!(
                dirs.iter().any(|d| d == Path::new(expected)),
                "{expected}: {dirs:?}"
            );
        }
    }
    #[test]
    fn a_named_backend_maps_to_its_request_and_the_rest_to_auto() {
        assert_eq!(backend_request(None), BACKEND_AUTO);
        assert_eq!(backend_request(Some("")), BACKEND_AUTO);
        assert_eq!(backend_request(Some("gpu")), BACKEND_AUTO);
        assert_eq!(backend_request(Some(" CPU ")), 1);
        assert_eq!(backend_request(Some("vulkan")), 3);
        assert_eq!(backend_request(Some("cpu-accel")), 4);
        assert_eq!(backend_request(Some("cuda")), 5);
    }
    #[test]
    fn discovery_takes_the_first_complete_folder() {
        let root = std::env::temp_dir().join(format!("pm-transcribe-find-{}", std::process::id()));
        let (bin, lib) = (root.join("bin"), root.join("lib"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(lib.join("transcribe")).unwrap();
        // Only a contract beside the executable: incomplete, skipped.
        std::fs::write(bin.join("contract.json"), "{}").unwrap();
        std::fs::write(lib.join("transcribe/contract.json"), "{}").unwrap();
        std::fs::write(lib.join("transcribe").join(library_name()), "").unwrap();
        let found = candidate_dirs_from(Some(&bin.join("powermove-native")), None, None)
            .into_iter()
            .find(|d| complete(d));
        #[cfg(target_os = "linux")]
        assert_eq!(found, Some(lib.join("transcribe")));
        #[cfg(not(target_os = "linux"))]
        let _ = found;
        std::fs::remove_dir_all(root).unwrap();
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn the_cuda_lane_is_taken_only_when_cuda_starts_and_is_wanted() {
        let root = std::env::temp_dir().join(format!("pm-transcribe-lanes-{}", std::process::id()));
        let (cuda, vulkan) = (root.join("transcribe-cuda"), root.join("transcribe"));
        for dir in [&cuda, &vulkan] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("contract.json"), "{}").unwrap();
            std::fs::write(dir.join(library_name()), "").unwrap();
        }
        std::fs::write(cuda.join("libggml-cuda.so"), "").unwrap();
        // `push` lists the CUDA lane ahead of the default one.
        let mut listed = vec![];
        push(&mut listed, root.clone());
        let dirs = || listed.clone();
        assert_eq!(choose(dirs(), BACKEND_AUTO, |_| true), Some(cuda.clone()));
        assert_eq!(choose(dirs(), 5, |_| true), Some(cuda.clone()));
        assert_eq!(
            choose(dirs(), BACKEND_AUTO, |_| false),
            Some(vulkan.clone())
        );
        assert_eq!(choose(dirs(), 5, |_| false), Some(vulkan.clone()));
        assert_eq!(choose(dirs(), 3, |_| true), Some(vulkan.clone()));
        assert_eq!(choose(dirs(), 1, |_| true), Some(vulkan.clone()));
        // Only the CUDA lane: it still runs (its Vulkan or CPU) without CUDA.
        std::fs::remove_dir_all(&vulkan).unwrap();
        assert_eq!(choose(dirs(), BACKEND_AUTO, |_| false), Some(cuda.clone()));
        std::fs::remove_dir_all(root).unwrap();
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn cuda_libraries_are_searched_in_the_named_folders_first() {
        let dirs = cuda::search_dirs(Path::new("/rt"), Some(OsStr::new("/a:/b")));
        assert_eq!(
            &dirs[..4],
            &[
                PathBuf::from("/a"),
                "/b".into(),
                "/rt".into(),
                "/usr/local/cuda/lib64".into()
            ]
        );
    }
    #[test]
    fn a_missing_or_drifted_runtime_refuses_with_a_reason() {
        let dir = std::env::temp_dir().join(format!("pm-transcribe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let err = Runtime::load(&dir).err().unwrap().to_string();
        assert_eq!(
            err,
            "The transcription runtime is incomplete. Reinstall Powermove."
        );
        std::fs::write(
            dir.join("contract.json"),
            r#"{"version":"0.3.1","header_hash":"0000"}"#,
        )
        .unwrap();
        let err = Runtime::load(&dir).err().unwrap().to_string();
        assert!(
            err.contains("built for header 0000, but its binding expects 57b1af43650f195d"),
            "{err}"
        );
        std::fs::write(
            dir.join("contract.json"),
            r#"{"version":"0.4.0","header_hash":"57b1af43650f195d"}"#,
        )
        .unwrap();
        let err = Runtime::load(&dir).err().unwrap().to_string();
        assert!(
            err.contains("version 0.4.0, but its binding is 0.3.1"),
            "{err}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
