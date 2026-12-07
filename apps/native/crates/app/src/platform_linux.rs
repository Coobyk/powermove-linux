//! Linux implementations of the app platform services. Desktop integration is
//! deliberately conservative: xdg-open/dbus for documents and folders, the
//! XDG file-chooser portal first and zenity/kdialog as its fallback, and
//! wl-clipboard/xclip when present. Every chooser is asynchronous, matching
//! the AppKit sheet contract.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
};

static TERMINATE: std::sync::OnceLock<(async_channel::Sender<()>, async_channel::Receiver<()>)> =
    std::sync::OnceLock::new();
static TERMINATE_HEARD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Call first in `main`, before any thread exists: SIGTERM is routed to the
/// quit path rather than killing the process mid-write.
pub fn route_sigterm() {
    ignore_user_signals();
    let tx = TERMINATE
        .get_or_init(|| async_channel::bounded(1))
        .0
        .clone();
    let set = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    };
    let _ = std::thread::Builder::new()
        .name("pm-sigterm".into())
        .spawn(move || {
            loop {
                let mut signal = 0;
                if unsafe { libc::sigwait(&set, &mut signal) } != 0 {
                    continue;
                }
                if !TERMINATE_HEARD.load(std::sync::atomic::Ordering::Acquire) {
                    crate::quit_limit::stop_jobs_and_exit(0);
                }
                crate::quit_limit::signalled();
                let _ = tx.try_send(());
            }
        });
}

/// SIGUSR1/SIGUSR2 are harmless editor signals, not process termination.
pub(crate) fn ignore_user_signals() {
    extern "C" fn ignore(_: libc::c_int) {}
    for signal in [libc::SIGUSR1, libc::SIGUSR2] {
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = ignore as extern "C" fn(libc::c_int) as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

/// SIGTERMs from [`route_sigterm`], for the quit coordinator.
pub fn terminations() -> async_channel::Receiver<()> {
    TERMINATE_HEARD.store(true, std::sync::atomic::Ordering::Release);
    TERMINATE
        .get_or_init(|| async_channel::bounded(1))
        .1
        .clone()
}

fn spawn_answer<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> async_channel::Receiver<T> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.try_send(work());
    });
    rx
}

pub fn command_available(name: &str) -> bool {
    command_exists(name)
}

fn command_exists(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| {
            let file = dir.join(name);
            file.is_file()
        })
    })
}

fn chooser() -> Option<&'static str> {
    ["zenity", "kdialog"]
        .into_iter()
        .find(|c| command_exists(c))
}

enum PortalOutcome<T> {
    Done(T),
    Unavailable,
}

fn portal_filter(extensions: &[&str]) -> Option<ashpd::desktop::file_chooser::FileFilter> {
    if extensions.is_empty() {
        return None;
    }
    let mut filter = ashpd::desktop::file_chooser::FileFilter::new("Supported files");
    for extension in extensions {
        filter = filter.glob(&format!("*.{extension}"));
    }
    Some(filter)
}

fn portal_uri_path(uri: &ashpd::Uri) -> Option<PathBuf> {
    url::Url::parse(uri.as_str()).ok()?.to_file_path().ok()
}

fn portal_open_paths(
    xid: Option<u64>,
    files: bool,
    folders: bool,
    multiple: bool,
    extensions: &[&str],
    prompt: &str,
    default: Option<&Path>,
) -> PortalOutcome<Vec<PathBuf>> {
    use ashpd::desktop::file_chooser::SelectedFiles;
    let result = futures_lite::future::block_on(async {
        let mut request = SelectedFiles::open_file()
            .title(prompt)
            .accept_label(prompt)
            .modal(true)
            .multiple(multiple)
            .directory(folders && !files);
        if let Some(xid) = xid {
            request = request.identifier(ashpd::WindowIdentifier::from_xid(xid));
        }
        if let Some(filter) = portal_filter(extensions) {
            request = request.filter(filter);
        }
        if let Some(default) = default {
            let folder = if default.is_dir() { Some(default) } else { default.parent() };
            if let Some(folder) = folder {
                request = request.current_folder(folder)?;
            }
        }
        let selected = request.send().await?.response()?;
        Ok::<_, ashpd::Error>(selected.uris().iter().filter_map(portal_uri_path).collect::<Vec<_>>())
    });
    match result {
        Ok(paths) => PortalOutcome::Done(paths),
        Err(ashpd::Error::Response(_)) => PortalOutcome::Done(vec![]),
        Err(_) => PortalOutcome::Unavailable,
    }
}

fn portal_save_path(
    xid: Option<u64>,
    name: &str,
    directory: Option<&Path>,
    extensions: &[&str],
) -> PortalOutcome<Option<PathBuf>> {
    use ashpd::desktop::file_chooser::SelectedFiles;
    let result = futures_lite::future::block_on(async {
        let mut request = SelectedFiles::save_file()
            .title("Save")
            .accept_label("Save")
            .modal(true)
            .current_name(name);
        if let Some(xid) = xid {
            request = request.identifier(ashpd::WindowIdentifier::from_xid(xid));
        }
        if let Some(filter) = portal_filter(extensions) {
            request = request.filter(filter);
        }
        if let Some(directory) = directory {
            request = request.current_folder(directory)?;
        }
        let selected = request.send().await?.response()?;
        Ok::<_, ashpd::Error>(selected.uris().first().and_then(portal_uri_path))
    });
    match result {
        Ok(path) => PortalOutcome::Done(path),
        Err(ashpd::Error::Response(_)) => PortalOutcome::Done(None),
        Err(_) => PortalOutcome::Unavailable,
    }
}

fn zenity_filter(extensions: &[&str]) -> Option<String> {
    (!extensions.is_empty()).then(|| {
        let patterns = extensions
            .iter()
            .map(|extension| format!("*.{extension}"))
            .collect::<Vec<_>>()
            .join(" ");
        format!("Supported files ({patterns}) | {patterns}")
    })
}

fn zenity_open(
    files: bool,
    folders: bool,
    multiple: bool,
    extensions: &[&str],
    prompt: &str,
    default: Option<&Path>,
) -> Vec<PathBuf> {
    let mut command = std::process::Command::new("zenity");
    command.arg("--file-selection").arg("--title").arg(prompt);
    if multiple {
        command.arg("--multiple").arg("--separator=\n");
    }
    if folders && !files {
        command.arg("--directory");
    }
    if let Some(filter) = zenity_filter(extensions) {
        command.arg(format!("--file-filter={filter}"));
    }
    if let Some(default) = default {
        command.arg(format!("--filename={}", default.to_string_lossy()));
    }
    let Ok(output) = command.stderr(Stdio::null()).output() else {
        return vec![];
    };
    if !output.status.success() {
        return vec![];
    }
    chooser_paths(&String::from_utf8_lossy(&output.stdout))
}

fn kdialog_open(
    files: bool,
    folders: bool,
    multiple: bool,
    extensions: &[&str],
    prompt: &str,
    default: Option<&Path>,
) -> Vec<PathBuf> {
    let start = default
        .unwrap_or(Path::new(""))
        .to_string_lossy()
        .into_owned();
    let filter = if extensions.is_empty() {
        "*".to_owned()
    } else {
        extensions
            .iter()
            .map(|e| format!("*.{e}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut command = std::process::Command::new("kdialog");
    if folders && !files {
        command.arg("--getexistingdirectory").arg(&start);
    } else if multiple {
        command
            .arg("--getopenfilenames")
            .arg(&start)
            .arg(&filter)
            .arg("--separate-output");
    } else {
        command.arg("--getopenfilename").arg(&start).arg(&filter);
    }
    command.arg("--title").arg(prompt);
    let Ok(output) = command.stderr(Stdio::null()).output() else {
        return vec![];
    };
    if !output.status.success() {
        return vec![];
    }
    chooser_paths(&String::from_utf8_lossy(&output.stdout))
}

/// One chosen path per line; spaces inside a path belong to the path.
fn chooser_paths(stdout: &str) -> Vec<PathBuf> {
    stdout
        .lines()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter(|line| !line.trim().is_empty())
        .map(PathBuf::from)
        .collect()
}

fn open_paths_linux(
    xid: Option<u64>,
    files: bool,
    folders: bool,
    multiple: bool,
    extensions: &[&str],
    prompt: &str,
    default: Option<&Path>,
) -> Vec<PathBuf> {
    if files || folders {
        match portal_open_paths(xid, files, folders, multiple, extensions, prompt, default) {
            PortalOutcome::Done(paths) => return paths,
            PortalOutcome::Unavailable => {}
        }
    }
    match chooser() {
        Some("zenity") => zenity_open(files, folders, multiple, extensions, prompt, default),
        Some("kdialog") => kdialog_open(files, folders, multiple, extensions, prompt, default),
        _ => vec![],
    }
}

fn save_path_linux(xid: Option<u64>, name: &str, directory: Option<&Path>, extensions: &[&str]) -> Option<PathBuf> {
    match portal_save_path(xid, name, directory, extensions) {
        PortalOutcome::Done(path) => return path,
        PortalOutcome::Unavailable => {}
    }
    let start = directory
        .unwrap_or(Path::new(""))
        .join(name)
        .to_string_lossy()
        .into_owned();
    match chooser() {
        Some("zenity") => {
            let mut command = std::process::Command::new("zenity");
            command
                .arg("--file-selection")
                .arg("--save")
                .arg("--confirm-overwrite")
                .arg(format!("--filename={start}"));
            if let Some(filter) = zenity_filter(extensions) {
                command.arg(format!("--file-filter={filter}"));
            }
            let output = command.stderr(Stdio::null()).output().ok()?;
            output
                .status
                .success()
                .then(|| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
                .filter(|p| !p.as_os_str().is_empty())
        }
        Some("kdialog") => {
            let filter = extensions
                .iter()
                .map(|e| format!("*.{e}"))
                .collect::<Vec<_>>()
                .join(" ");
            let output = std::process::Command::new("kdialog")
                .arg("--getsavefilename")
                .arg(&start)
                .arg(if filter.is_empty() { "*" } else { &filter })
                .stderr(Stdio::null())
                .output()
                .ok()?;
            output
                .status
                .success()
                .then(|| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
                .filter(|p| !p.as_os_str().is_empty())
        }
        _ => None,
    }
}

/// An open chooser that takes `.cube` and `.3dl` files.
pub fn lut_file(window: &crate::platform::NSWindow) -> async_channel::Receiver<Option<PathBuf>> {
    let xid = window.xid();
    spawn_answer(move || {
        open_paths_linux(xid, true, false, false, &["cube", "3dl"], "Choose a LUT", None)
            .into_iter()
            .next()
    })
}

/// Import CDL…'s open chooser.
pub fn cdl_file(window: &crate::platform::NSWindow) -> async_channel::Receiver<Option<PathBuf>> {
    let xid = window.xid();
    spawn_answer(move || {
        open_paths_linux(
            xid,
            true,
            false,
            false,
            &["cc", "cdl", "ccc"],
            "Choose an ASC CDL",
            None,
        )
        .into_iter()
        .next()
    })
}

/// Linux sheets are GPUI-owned or asynchronous dialogs, so there is no sheet
/// object graph to end before quitting.
pub fn end_all_sheets() {}

pub fn paths(
    window: &crate::platform::NSWindow,
    save: bool,
) -> async_channel::Receiver<Option<PathBuf>> {
    paths_named(window, save, "Project.pmv")
}

pub fn paths_named(
    window: &crate::platform::NSWindow,
    save: bool,
    name: &str,
) -> async_channel::Receiver<Option<PathBuf>> {
    paths_named_in(window, save, name, None)
}

pub fn paths_named_in(
    window: &crate::platform::NSWindow,
    save: bool,
    name: &str,
    start: Option<&Path>,
) -> async_channel::Receiver<Option<PathBuf>> {
    let xid = window.xid();
    let name = name.to_owned();
    let start = start.map(Path::to_path_buf);
    spawn_answer(move || {
        if save {
            save_path_linux(xid, &name, start.as_deref(), &[])
        } else {
            open_paths_linux(xid, true, false, false, &[], "Open", start.as_deref())
                .into_iter()
                .next()
        }
    })
}

/// Linux has no App Nap equivalent; holding this documents the operation and
/// keeps the same lifecycle as macOS.
pub struct Busy {
    #[allow(dead_code)]
    reason: String,
}
impl Busy {
    pub fn begin(reason: &str) -> Self {
        Self {
            reason: reason.to_owned(),
        }
    }
}

fn spawn_detached(program: &str, args: &[String]) -> bool {
    std::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

/// Hands a web link to the default browser.
pub fn open_url(url: &str) -> bool {
    if !opens_urls(
        cfg!(debug_assertions),
        pm_compat_runner::store_install::lane_launch(),
    ) {
        eprintln!("Powermove (development build) would open: {url}");
        if let Some(log) = std::env::var_os("PM_FAKE_URL_LOG") {
            use std::io::Write;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log)
            {
                let _ = writeln!(file, "{url}");
            }
        }
        return true;
    }
    command_exists("xdg-open") && spawn_detached("xdg-open", &[url.to_owned()])
}

pub(crate) fn opens_urls(debug: bool, lane: bool) -> bool {
    !debug && !lane
}

pub fn import_paths(
    _window: &crate::platform::NSWindow,
    folders: bool,
    multiple: bool,
    extensions: &[&str],
) -> async_channel::Receiver<Vec<PathBuf>> {
    choose_paths(_window, folders, multiple, extensions, "Import")
}

pub fn import_media_paths(
    window: &crate::platform::NSWindow,
    extensions: &[&str],
) -> async_channel::Receiver<Vec<PathBuf>> {
    let xid = window.xid();
    let extensions = extensions.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    spawn_answer(move || {
        let exts = extensions.iter().map(String::as_str).collect::<Vec<_>>();
        open_paths_linux(xid, true, true, true, &exts, "Import", None)
    })
}

#[cfg(debug_assertions)]
thread_local! {
    static REVIEW_BOARD: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

#[cfg(debug_assertions)]
pub fn review_pasteboard(name: Option<String>) {
    REVIEW_BOARD.with(|b| *b.borrow_mut() = name);
}

fn copy_text(text: &str) -> Result<(), String> {
    if command_exists("wl-copy") {
        if let Ok(mut child) = std::process::Command::new("wl-copy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            use std::io::Write;
            if let Some(mut stdin) = child.stdin.take() {
                if stdin.write_all(text.as_bytes()).is_ok() {
                    drop(stdin);
                    if child.wait().is_ok_and(|s| s.success()) {
                        return Ok(());
                    }
                }
            }
        }
    }
    if command_exists("xclip") {
        if let Ok(mut child) = std::process::Command::new("xclip")
            .args(["-selection", "clipboard"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            use std::io::Write;
            if let Some(mut stdin) = child.stdin.take() {
                if stdin.write_all(text.as_bytes()).is_ok() {
                    drop(stdin);
                    if child.wait().is_ok_and(|s| s.success()) {
                        return Ok(());
                    }
                }
            }
        }
    }
    Err("The text could not be put on the clipboard".into())
}

fn paste_text() -> String {
    for (program, args) in [
        ("wl-paste", vec!["--no-newline"]),
        ("xclip", vec!["-selection", "clipboard", "-o"]),
        ("xsel", vec!["--clipboard", "--output"]),
    ] {
        if !command_exists(program) {
            continue;
        }
        if let Ok(output) = std::process::Command::new(program)
            .args(args)
            .stderr(Stdio::null())
            .output()
        {
            if output.status.success() {
                return String::from_utf8_lossy(&output.stdout).into_owned();
            }
        }
    }
    String::new()
}

fn clipboard_bytes(types: &[&str]) -> Option<(Vec<u8>, String)> {
    if command_exists("wl-paste") {
        let advertised = std::process::Command::new("wl-paste")
            .arg("--list-types")
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for kind in types {
            if advertised.iter().any(|have| have == kind) {
                let output = std::process::Command::new("wl-paste")
                    .args(["--type", kind])
                    .stderr(Stdio::null())
                    .output()
                    .ok()?;
                if output.status.success() && !output.stdout.is_empty() {
                    return Some((output.stdout, (*kind).to_owned()));
                }
            }
        }
        return None;
    }
    if command_exists("xclip") {
        for kind in types {
            if let Ok(output) = std::process::Command::new("xclip")
                .args(["-selection", "clipboard", "-o", "-t", kind])
                .stderr(Stdio::null())
                .output()
            {
                if output.status.success() && !output.stdout.is_empty() {
                    return Some((output.stdout, (*kind).to_owned()));
                }
            }
        }
    }
    None
}

/// `navigator.clipboard` text for extensions.
pub fn text_clipboard() -> pm_compat_runner::TextClipboard {
    std::sync::Arc::new(move |write: Option<&str>| match write {
        Some(text) => copy_text(text).map(|_| String::new()),
        None => Ok(paste_text()),
    })
}

#[derive(Debug, PartialEq)]
pub enum PastedMedia {
    Files(Vec<PathBuf>),
    Image { data: Vec<u8>, png: bool },
}

fn uri_list_paths(text: &str) -> Vec<PathBuf> {
    text.lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .filter_map(|line| url::Url::parse(line.trim()).ok())
        .filter(|url| url.scheme() == "file")
        .filter_map(|url| url.to_file_path().ok())
        .collect()
}

fn pasted_files() -> Vec<PathBuf> {
    if let Some((bytes, _)) = clipboard_bytes(&["text/uri-list", "x-special/gnome-copied-files"]) {
        return uri_list_paths(&String::from_utf8_lossy(&bytes));
    }
    uri_list_paths(&paste_text())
}

pub fn pasteboard_media() -> Option<PastedMedia> {
    let files = pasted_files();
    if !files.is_empty() {
        return Some(PastedMedia::Files(files));
    }
    if let Some((data, kind)) = clipboard_bytes(&["image/png", "image/jpeg", "image/tiff"]) {
        return Some(PastedMedia::Image {
            data,
            png: kind == "image/png",
        });
    }
    None
}

pub(crate) fn pasteboard_svg() -> Option<String> {
    let text = paste_text();
    pm_builtins::svg_import::is_markup(&text).then_some(text)
}

pub(crate) fn drop_option_held(window: &gpui::Window) -> bool {
    window.modifiers().alt
}

pub(crate) enum AgentPaste {
    Files(Vec<PathBuf>),
    Image { data: Vec<u8>, png: bool },
}
impl AgentPaste {
    pub(crate) fn into_media(self) -> Result<PastedMedia, String> {
        match self {
            Self::Files(paths) => Ok(PastedMedia::Files(paths)),
            Self::Image { data, png } => Ok(PastedMedia::Image { data, png }),
        }
    }
}

pub(crate) fn agent_pasteboard() -> Option<AgentPaste> {
    let files = pasted_files();
    if !files.is_empty() {
        return Some(AgentPaste::Files(files));
    }
    if let Some((data, kind)) = clipboard_bytes(&["image/png", "image/jpeg", "image/tiff"]) {
        return Some(AgentPaste::Image {
            data,
            png: kind == "image/png",
        });
    }
    let text = paste_text();
    crate::media::agent_pasted_path(&text).map(|p| AgentPaste::Files(vec![p]))
}

/// A copied picture that isn't a PNG (a browser's JPEG; the name is the
/// Mac pasteboard's TIFF), as a PNG. None when it can't be decoded.
pub fn tiff_to_png(picture: &[u8]) -> Option<Vec<u8>> {
    let decoded = image::load_from_memory(picture).ok()?.into_rgba8();
    let mut png = Vec::new();
    decoded
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

pub fn has_pasteboard_content() -> bool {
    pasteboard_media().is_some() || pasteboard_svg().is_some() || pasteboard_figma_html().is_some()
}

/// How long a clipboard answer stands for the menus and toolbar that ask on
/// every frame. The clipboard is read by a helper process, which the main
/// thread never waits on: a stale answer is returned while a worker refreshes.
const PASTEBOARD_FRESH: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Default)]
struct PasteboardKnown {
    content: bool,
    at: Option<std::time::Instant>,
    reading: bool,
}

/// Whether the cached answer is due a refresh that is not already running.
fn pasteboard_stale(known: &PasteboardKnown, now: std::time::Instant) -> bool {
    !known.reading
        && known
            .at
            .is_none_or(|at| now.duration_since(at) >= PASTEBOARD_FRESH)
}

pub fn has_pasteboard_content_per_frame() -> bool {
    static KNOWN: std::sync::Mutex<PasteboardKnown> = std::sync::Mutex::new(PasteboardKnown {
        content: false,
        at: None,
        reading: false,
    });
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if pasteboard_stale(&known, std::time::Instant::now()) {
        known.reading = true;
        let spawned = std::thread::Builder::new()
            .name("pm-clipboard".into())
            .spawn(|| {
                let content = has_pasteboard_content();
                let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
                known.content = content;
                known.at = Some(std::time::Instant::now());
                known.reading = false;
            });
        if spawned.is_err() {
            known.reading = false;
        }
    }
    known.content
}

/// Figma's clipboard HTML: the `text/html` flavour, else plain text that
/// carries the same markup.
fn pasteboard_figma_html() -> Option<String> {
    clipboard_bytes(&["text/html"])
        .map(|(bytes, _)| String::from_utf8_lossy(&bytes).into_owned())
        .filter(|html| html.contains("(figma)"))
        .or_else(|| Some(paste_text()).filter(|text| text.contains("(figma)")))
}

pub fn pasteboard_figma() -> Option<(String, Option<Vec<u8>>)> {
    let html = pasteboard_figma_html()?;
    let png = clipboard_bytes(&["image/png"]).map(|(data, _)| data);
    Some((html, png))
}

pub fn attach_paths(_window: &crate::platform::NSWindow) -> async_channel::Receiver<Vec<PathBuf>> {
    choose_paths(_window, false, true, &[], "Attach")
}

#[cfg(debug_assertions)]
thread_local! {
    static REVIEW_ANSWER: std::cell::RefCell<Option<Vec<PathBuf>>> = const { std::cell::RefCell::new(None) };
}
#[cfg(debug_assertions)]
pub fn answer_next_open_panel(paths: Vec<PathBuf>) {
    REVIEW_ANSWER.with(|a| *a.borrow_mut() = Some(paths));
}

pub fn choose_paths(
    window: &crate::platform::NSWindow,
    folders: bool,
    multiple: bool,
    extensions: &[&str],
    prompt: &str,
) -> async_channel::Receiver<Vec<PathBuf>> {
    let xid = window.xid();
    let extensions = extensions.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let prompt = prompt.to_owned();
    spawn_answer(move || {
        #[cfg(debug_assertions)]
        if let Some(paths) = REVIEW_ANSWER.with(|a| a.borrow_mut().take()) {
            return paths;
        }
        let exts = extensions.iter().map(String::as_str).collect::<Vec<_>>();
        open_paths_linux(xid, !folders, folders, multiple, &exts, &prompt, None)
    })
}

pub fn bundle_id() -> Option<String> {
    None
}

#[allow(clippy::too_many_arguments)]
pub fn ext_open_dialog(
    window: &crate::platform::NSWindow,
    files: bool,
    folders: bool,
    multiple: bool,
    _show_hidden: bool,
    extensions: &[String],
    title: Option<&str>,
    _message: Option<&str>,
    default_path: Option<&Path>,
) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
    let xid = window.xid();
    let extensions = extensions.to_vec();
    let title = title.unwrap_or("Open").to_owned();
    let default = default_path.map(Path::to_path_buf);
    spawn_answer(move || {
        let exts = extensions.iter().map(String::as_str).collect::<Vec<_>>();
        let paths = open_paths_linux(xid, files, folders, multiple, &exts, &title, default.as_deref());
        (!paths.is_empty()).then_some(paths)
    })
}

pub fn ext_save_dialog(
    window: &crate::platform::NSWindow,
    _title: Option<&str>,
    _message: Option<&str>,
    default_path: Option<&Path>,
    default_name: Option<&str>,
    extensions: &[String],
) -> async_channel::Receiver<Option<PathBuf>> {
    let xid = window.xid();
    let extensions = extensions.to_vec();
    let name = default_name.unwrap_or("Untitled").to_owned();
    let default = default_path.map(Path::to_path_buf);
    spawn_answer(move || {
        let exts = extensions.iter().map(String::as_str).collect::<Vec<_>>();
        save_path_linux(xid, &name, default.as_deref(), &exts)
    })
}

fn mime_type(path: &Path) -> Option<String> {
    let output = std::process::Command::new("file")
        .args(["-b", "--mime-type"])
        .arg(path)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

pub fn media_document(path: &Path) -> Result<PathBuf, &'static str> {
    use std::os::unix::fs::PermissionsExt;
    const MOVED: &str = "That file couldn’t be found. It may have moved.";
    const REFUSED: &str = "That file isn’t an image, video or sound, so it wasn’t opened.";
    let resolved = std::fs::canonicalize(path).map_err(|_| MOVED)?;
    let metadata = std::fs::symlink_metadata(&resolved).map_err(|_| MOVED)?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 != 0 {
        return Err(REFUSED);
    }
    let mime = mime_type(&resolved).unwrap_or_default();
    if mime.starts_with("image/") || mime.starts_with("video/") || mime.starts_with("audio/") {
        Ok(resolved)
    } else {
        Err(REFUSED)
    }
}

pub fn open_document(path: &Path) -> bool {
    command_exists("xdg-open") && spawn_detached("xdg-open", &[path.to_string_lossy().into_owned()])
}

/// Safely opens a local file or folder linked from agent prose. Regular
/// documents and media open in their registered viewer, plain directories in
/// the file manager; executables, scripts and bundles are only revealed,
/// never run. Disk and process work: run off the main thread.
pub fn open_local_link(raw: &str) -> Result<(), &'static str> {
    if pm_compat_runner::store_install::lane_launch() {
        eprintln!("Powermove (lane build) would open local link: {raw}");
        if let Some(log) = std::env::var_os("PM_FAKE_URL_LOG") {
            use std::io::Write;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log)
            {
                let _ = writeln!(file, "{raw}");
            }
        }
        return Ok(());
    }
    const MOVED: &str = "That file couldn’t be found. It may have moved.";
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let candidate = super::resolve_local_link_path(raw, home.as_deref()).ok_or(MOVED)?;
    let resolved = std::fs::canonicalize(&candidate).map_err(|_| MOVED)?;
    let metadata = std::fs::symlink_metadata(&resolved).map_err(|_| MOVED)?;
    if super::is_bundle_or_executable(&resolved, &metadata) {
        reveal(&resolved);
        return Ok(());
    }
    if !open_document(&resolved) {
        reveal(&resolved);
    }
    Ok(())
}

fn file_uri(path: &Path) -> Option<String> {
    url::Url::from_file_path(path).ok().map(|u| u.into())
}

/// Selects `path` in the desktop file manager when it implements
/// org.freedesktop.FileManager1; otherwise opens its containing folder.
pub fn reveal(path: &Path) {
    if let Some(uri) = file_uri(path) {
        let sent = std::process::Command::new("dbus-send")
            .args([
                "--session",
                "--print-reply",
                "--dest=org.freedesktop.FileManager1",
                "/org/freedesktop/FileManager1",
                "org.freedesktop.FileManager1.ShowItems",
                &format!("array:string:{}", dbus_array_item(&uri)),
                "string:",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if sent {
            return;
        }
    }
    let folder = reveal_folder(path);
    let _ = command_exists("xdg-open")
        && spawn_detached("xdg-open", &[folder.to_string_lossy().into_owned()]);
}

/// The folder shown when the file manager cannot select an item: a folder
/// itself, else the item's parent.
fn reveal_folder(path: &Path) -> PathBuf {
    if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent().unwrap_or(path).to_path_buf()
    }
}

/// dbus-send splits `array:string:` values at commas; a URI keeps its own
/// percent-encoded.
fn dbus_array_item(uri: &str) -> String {
    uri.replace(',', "%2C")
}

pub fn history_labels(_undo: Option<&str>, _redo: Option<&str>) {}

pub struct QuitDelegate {
    sender: async_channel::Sender<()>,
    allowed: std::sync::atomic::AtomicBool,
}
impl QuitDelegate {
    pub fn chosen(&self) {
        if self.allowed.load(std::sync::atomic::Ordering::Acquire) {
            crate::quit_limit::stop_jobs_and_exit(0);
        }
        let _ = self.sender.try_send(());
    }
    pub fn allow(&self) {
        self.allowed
            .store(true, std::sync::atomic::Ordering::Release);
    }
    pub fn resolve_quit_events(&self, _cancelled: bool) {}
}
pub fn quit_guard() -> (
    crate::platform::Retained<QuitDelegate>,
    async_channel::Receiver<()>,
) {
    let (sender, rx) = async_channel::bounded(1);
    (
        std::sync::Arc::new(QuitDelegate {
            sender,
            allowed: false.into(),
        }),
        rx,
    )
}

fn review_destination(name: &str) -> Option<PathBuf> {
    let dir = std::env::var_os("PM_NATIVE_REVIEW_SAVE_DIR").filter(|_| cfg!(debug_assertions))?;
    let name = PathBuf::from(name).file_name()?.to_owned();
    Some(PathBuf::from(dir).join(name))
}
pub fn reviewing_saves() -> bool {
    review_destination("x").is_some()
}
thread_local! {
    static LAST_EXPORT_FOLDER: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}
pub fn last_export_folder() -> Option<PathBuf> {
    LAST_EXPORT_FOLDER.with(|last| last.borrow().clone())
}
pub fn exported_to(destination: &Path) {
    if let Some(folder) = destination.parent() {
        LAST_EXPORT_FOLDER.with(|l| *l.borrow_mut() = Some(folder.to_path_buf()));
    }
}

pub fn export_destination_in(
    window: &crate::platform::NSWindow,
    folder: bool,
    name: &str,
    directory: Option<&Path>,
) -> async_channel::Receiver<Option<PathBuf>> {
    if let Some(path) = review_destination(name) {
        let (tx, rx) = async_channel::bounded(1);
        let _ = tx.try_send(Some(path));
        return rx;
    }
    if !folder {
        return paths_named_in(window, true, name, directory);
    }
    let xid = window.xid();
    let name = PathBuf::from(name).file_name().map(|s| s.to_owned());
    let directory = directory.map(Path::to_path_buf);
    spawn_answer(move || {
        let parent = open_paths_linux(
            xid,
            false,
            true,
            false,
            &[],
            "Choose Export Folder",
            directory.as_deref(),
        )
        .into_iter()
        .next();
        parent.zip(name).map(|(parent, name)| parent.join(name))
    })
}

/// A stable token for the Linux window behind a GPUI window.
pub fn ns_window(
    window: &gpui::Window,
) -> Option<crate::platform::Retained<crate::platform::NSWindow>> {
    use raw_window_handle::HasWindowHandle;
    let raw = HasWindowHandle::window_handle(window).ok()?.as_raw();
    let xid = match raw {
        raw_window_handle::RawWindowHandle::Xlib(handle) => Some(handle.window),
        raw_window_handle::RawWindowHandle::Xcb(handle) => Some(u64::from(handle.window.get())),
        _ => None,
    };
    let native = crate::platform::NSWindow::new(format!("{raw:?}"));
    Some(std::sync::Arc::new(match xid {
        Some(xid) => native.with_xid(xid),
        None => native,
    }))
}

/// There is no Dock on Linux; desktop attention requests are compositor
/// specific and are intentionally a no-op here.
pub fn request_attention() {}

impl crate::platform::ReceivedDrop {
    /// Obtain the token for paths handed to a native drop handler. Linux
    /// drops are ordinary filesystem paths rather than security-scoped or
    /// materialized temporary files, so the token's presence is enough.
    pub fn for_paths(paths: &[PathBuf]) -> Option<Self> {
        (!paths.is_empty()).then_some(Self)
    }

    /// Whether this lease owns a particular file. Linux drop paths are
    /// already readable filesystem paths; treating them as received makes
    /// imports copy them instead of relying on a transient portal location.
    pub fn owns(&self, _path: &Path) -> bool {
        true
    }

    /// Keep files registered as durable sources. There is no Linux scoped-drop
    /// lease to extend, so retention is inherently a no-op.
    pub fn keep(&self, paths: &[PathBuf]) {
        let _ = paths;
    }
}

#[cfg(test)]
mod open_url_tests {
    #[test]
    fn a_lane_or_development_build_never_opens_a_url() {
        assert!(!super::opens_urls(true, false));
        assert!(!super::opens_urls(false, true));
        assert!(!super::opens_urls(true, true));
        assert!(super::opens_urls(false, false));
        assert!(super::open_url("https://example.com/never-opened"));
    }
}

#[cfg(test)]
mod chooser_tests {
    use std::path::PathBuf;

    #[test]
    fn reveal_selects_the_item_and_falls_back_to_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a, b.pmv");
        std::fs::write(&file, b"").unwrap();
        assert_eq!(super::reveal_folder(&file), dir.path());
        assert_eq!(super::reveal_folder(dir.path()), dir.path());
        let uri = super::file_uri(&file).unwrap();
        assert!(uri.ends_with("/a,%20b.pmv"), "{uri}");
        assert!(!super::dbus_array_item(&uri).contains(','));
    }

    #[test]
    fn the_per_frame_clipboard_answer_refreshes_only_when_stale() {
        let now = std::time::Instant::now();
        let mut known = super::PasteboardKnown::default();
        assert!(super::pasteboard_stale(&known, now));
        known.reading = true;
        assert!(!super::pasteboard_stale(&known, now));
        known.reading = false;
        known.at = Some(now);
        assert!(!super::pasteboard_stale(&known, now));
        assert!(super::pasteboard_stale(&known, now + super::PASTEBOARD_FRESH));
    }

    #[test]
    fn chosen_paths_keep_their_spaces() {
        assert_eq!(
            super::chooser_paths("/home/a/My Clips/one take.mov\n/tmp/b.mp4\n\n"),
            [
                PathBuf::from("/home/a/My Clips/one take.mov"),
                PathBuf::from("/tmp/b.mp4")
            ]
        );
        assert!(super::chooser_paths("\n").is_empty());
    }
}

#[cfg(test)]
mod pasted_picture_tests {
    #[test]
    fn a_copied_jpeg_becomes_a_png() {
        let picture = image::RgbImage::from_pixel(4, 3, image::Rgb([200, 40, 40]));
        let mut jpeg = Vec::new();
        picture
            .write_to(&mut std::io::Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
            .unwrap();
        let png = super::tiff_to_png(&jpeg).unwrap();
        let back = image::load_from_memory_with_format(&png, image::ImageFormat::Png).unwrap();
        assert_eq!((back.width(), back.height()), (4, 3));
        assert!(super::tiff_to_png(b"not a picture").is_none());
    }
}

#[cfg(test)]
mod same_window_tests {
    #[test]
    fn same_window_compares_window_identity_not_token_allocations() {
        let a = pm_shell::NativeWindow::new("one").with_xid(42);
        let b = pm_shell::NativeWindow::new("one").with_xid(42);
        let c = pm_shell::NativeWindow::new("one").with_xid(43);
        assert!(crate::platform::same_window(&a, &b));
        assert!(!crate::platform::same_window(&a, &c));
    }
}
