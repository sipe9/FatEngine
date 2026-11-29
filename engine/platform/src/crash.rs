//! Crash reporting (D-017): minidump + JSON context for native crashes and fatal panics.
//!
//! A report is a directory `<crash dir>/<app>-<unix time>-<pid>/` containing
//! - `minidump.dmp`: all threads, with the faulting thread's exception context for native
//!   crashes (open in Visual Studio / WinDbg with the matching PDBs);
//! - `crash.json`: build, app, run context (mode, map, ...), the exception or panic (message,
//!   location, thread, backtrace) and the most recent log lines.
//!
//! **Win64 mechanics:** an unhandled-exception filter (and a first vectored handler for stack
//! overflow, which Rust's runtime would otherwise turn into an uncatchable abort) hands the
//! exception pointers to a pre-created writer thread and waits. The writer has its own healthy
//! stack, so even stack overflows produce a dump. The process then terminates with the exception
//! code, without the Windows Error Reporting dialog.
//!
//! **Panics** are recorded by a panic hook; `fe_game` turns a panic that escapes the run into a
//! report ([`report_panic`]). Panics caught inside jobs do not produce reports.
//!
//! Not captured: `std::process::abort()` / `__fastfail` (by design bypasses all handlers; use
//! Windows Error Reporting "LocalDumps" for those).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::PlatformError;

/// Crash-report settings.
#[derive(Debug, Clone)]
pub struct CrashConfig {
    /// Application name (report directory prefix).
    pub app: String,
    /// Directory receiving report subdirectories.
    pub dir: PathBuf,
}

/// Deliberate crashes for testing the handler (dev/automation builds only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashTest {
    Panic,
    AccessViolation,
    StackOverflow,
}

impl CrashTest {
    pub fn parse(text: &str) -> Option<CrashTest> {
        match text {
            "panic" => Some(CrashTest::Panic),
            "access-violation" => Some(CrashTest::AccessViolation),
            "stack-overflow" => Some(CrashTest::StackOverflow),
            _ => None,
        }
    }
}

/// The last panic seen by the hook.
#[derive(Debug, Clone)]
struct PanicRecord {
    message: String,
    location: String,
    thread: String,
    backtrace: String,
}

struct State {
    config: CrashConfig,
    context: Mutex<BTreeMap<String, String>>,
}

static STATE: OnceLock<State> = OnceLock::new();
static LAST_PANIC: Mutex<Option<PanicRecord>> = Mutex::new(None);

/// Default report directory: `%LOCALAPPDATA%/FatEngine/<app>/Crashes` (temp dir elsewhere).
pub fn default_dir(app: &str) -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
    base.join("FatEngine").join(app).join("Crashes")
}

/// Installs the crash handlers (once per process; later calls only update nothing and succeed).
pub fn install(config: CrashConfig) -> Result<(), PlatformError> {
    if STATE.get().is_some() {
        return Ok(());
    }
    let _ = STATE.set(State {
        config,
        context: Mutex::new(BTreeMap::new()),
    });
    install_panic_hook();
    #[cfg(windows)]
    win32::install()?;
    Ok(())
}

/// Where reports go (if installed).
pub fn report_dir() -> Option<PathBuf> {
    STATE.get().map(|s| s.config.dir.clone())
}

/// Adds or replaces a key in the context written with every report (mode, map, ...).
pub fn set_context(key: &str, value: impl Into<String>) {
    if let Some(state) = STATE.get() {
        state
            .context
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.to_owned(), value.into());
    }
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "<non-string panic payload>".to_owned());
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_default();
        let thread = std::thread::current()
            .name()
            .unwrap_or("<unnamed>")
            .to_owned();
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        *LAST_PANIC.lock().unwrap_or_else(PoisonError::into_inner) = Some(PanicRecord {
            message,
            location,
            thread,
            backtrace,
        });
        previous(info);
    }));
}

/// Writes a report for the last panic (call when a panic escaped and the run is over).
pub fn report_panic() -> Option<PathBuf> {
    let record = LAST_PANIC
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let details = match &record {
        Some(p) => json!({
            "message": p.message,
            "location": p.location,
            "thread": p.thread,
            "backtrace": p.backtrace,
        }),
        None => json!({ "message": "<unknown panic>" }),
    };
    let message = record.map_or_else(|| "panic".to_owned(), |p| format!("panic: {}", p.message));
    write_report("panic", &message, json!({ "panic": details }), |path| {
        dump_current_process(path, None)
    })
    .ok()
}

/// UTC timestamp `YYYY-MM-DDTHH:MM:SSZ` from Unix seconds (no date crate needed).
fn utc_string(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem / 60) % 60,
        rem % 60
    )
}

/// Creates the report directory, writes the minidump (via `dump`) and `crash.json`.
fn write_report(
    kind: &str,
    message: &str,
    details: Value,
    dump: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    let state = STATE.get().ok_or("crash handler not installed")?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let pid = std::process::id();
    let dir = state
        .config
        .dir
        .join(format!("{}-{now}-{pid}", state.config.app));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;

    let dump_path = dir.join("minidump.dmp");
    let dump_error = dump(&dump_path).err();
    let context = state
        .context
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let recent_log: Vec<String> = fe_core::log::recent(200, tracing::Level::TRACE)
        .into_iter()
        .map(|l| l.text)
        .collect();
    let mut report = json!({
        "format": "fe.crash",
        "version": 1,
        "kind": kind,
        "message": message,
        "app": state.config.app,
        "pid": pid,
        "time_unix": now,
        "time_utc": utc_string(now),
        "engine": env!("CARGO_PKG_VERSION"),
        "build": fe_core::build_info::BUILD.to_string(),
        "context": context,
        "minidump": dump_error.is_none().then_some("minidump.dmp"),
        "minidump_error": dump_error,
        "recent_log": recent_log,
    });
    if let (Value::Object(report), Value::Object(details)) = (&mut report, details) {
        report.extend(details);
    }
    let text = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("crash.json"), text).map_err(|e| e.to_string())?;
    let mut line = String::new();
    let _ = write!(
        line,
        "FatEngine crashed ({message}); report: {}",
        dir.display()
    );
    eprintln!("{line}");
    Ok(dir)
}

#[cfg(windows)]
fn dump_current_process(
    path: &Path,
    exception: Option<(u32, *mut core::ffi::c_void)>,
) -> Result<(), String> {
    win32::write_minidump(path, exception)
}

#[cfg(not(windows))]
fn dump_current_process(
    _path: &Path,
    _exception: Option<(u32, *mut core::ffi::c_void)>,
) -> Result<(), String> {
    Err("minidumps are only implemented on Win64 so far".to_owned())
}

/// Crashes the process deliberately (tests of the crash handler).
pub fn trigger_test_crash(kind: CrashTest) -> ! {
    tracing::warn!(?kind, "triggering a test crash");
    match kind {
        CrashTest::Panic => panic!("crash test: deliberate panic"),
        CrashTest::AccessViolation => {
            // SAFETY: deliberately invalid. Writing through a null pointer raises an access
            // violation, which is exactly what this test exercises.
            unsafe { std::ptr::null_mut::<u32>().write_volatile(0xDEAD) };
            unreachable!("access violation did not crash")
        }
        CrashTest::StackOverflow => {
            #[allow(unconditional_recursion, reason = "the point is to overflow the stack")]
            fn recurse(depth: u64) -> u64 {
                let pad = std::hint::black_box([depth; 64]);
                recurse(depth + 1) + pad[0]
            }
            let _ = recurse(0);
            unreachable!("stack overflow did not crash")
        }
    }
}

#[cfg(windows)]
mod win32 {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};

    use serde_json::json;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_POINTERS, MINIDUMP_EXCEPTION_INFORMATION,
        MiniDumpWithIndirectlyReferencedMemory, MiniDumpWithThreadInfo, MiniDumpWriteDump,
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode, SetUnhandledExceptionFilter,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, INFINITE,
        SetEvent, TerminateProcess, WaitForSingleObject,
    };

    use crate::PlatformError;

    const STATUS_STACK_OVERFLOW: u32 = 0xC000_00FD;
    const EXCEPTION_EXECUTE_HANDLER: i32 = 1;
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

    /// Event handles (as raw values so they can live in statics).
    static EVENTS: OnceLock<(usize, usize)> = OnceLock::new();
    static EXCEPTION: AtomicPtr<EXCEPTION_POINTERS> = AtomicPtr::new(std::ptr::null_mut());
    static CRASH_THREAD: AtomicU32 = AtomicU32::new(0);
    static DUMPING: AtomicBool = AtomicBool::new(false);

    fn handle(raw: usize) -> HANDLE {
        HANDLE(raw as *mut c_void)
    }

    pub(super) fn install() -> Result<(), PlatformError> {
        // SAFETY: plain Win32 object creation; handles live for the whole process.
        let (request, done) = unsafe {
            (
                CreateEventW(None, false, false, None),
                CreateEventW(None, false, false, None),
            )
        };
        let (request, done) = match (request, done) {
            (Ok(r), Ok(d)) => (r, d),
            _ => return Err(PlatformError::Os("CreateEventW failed".to_owned())),
        };
        let _ = EVENTS.set((request.0 as usize, done.0 as usize));
        std::thread::Builder::new()
            .name("fe-crash-writer".to_owned())
            .spawn(writer_thread)
            .map_err(|e| PlatformError::Os(format!("spawn crash writer: {e}")))?;
        // SAFETY: process-wide handler registration with valid function pointers. No WER UI.
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
            SetUnhandledExceptionFilter(Some(unhandled_filter));
            AddVectoredExceptionHandler(1, Some(stack_overflow_handler));
        }
        Ok(())
    }

    /// Hands the crash to the writer thread and waits for the report. Minimal stack use: this
    /// may run on a thread that just overflowed its stack.
    fn request_report(pointers: *mut EXCEPTION_POINTERS) -> bool {
        if DUMPING.swap(true, Ordering::SeqCst) {
            return false; // a second crash while reporting: let the system handle it
        }
        let Some(&(request, done)) = EVENTS.get() else {
            return false;
        };
        EXCEPTION.store(pointers, Ordering::SeqCst);
        // SAFETY: valid thread id query and event handles created in `install`.
        unsafe {
            CRASH_THREAD.store(GetCurrentThreadId(), Ordering::SeqCst);
            let _ = SetEvent(handle(request));
            WaitForSingleObject(handle(done), 60_000);
        }
        true
    }

    unsafe extern "system" fn unhandled_filter(pointers: *const EXCEPTION_POINTERS) -> i32 {
        if request_report(pointers.cast_mut()) {
            EXCEPTION_EXECUTE_HANDLER // terminate with the exception code, no WER dialog
        } else {
            EXCEPTION_CONTINUE_SEARCH
        }
    }

    unsafe extern "system" fn stack_overflow_handler(pointers: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes valid exception pointers to vectored handlers.
        let code = unsafe { (*(*pointers).ExceptionRecord).ExceptionCode.0 as u32 };
        if code != STATUS_STACK_OVERFLOW {
            return EXCEPTION_CONTINUE_SEARCH; // everything else: normal (unhandled) path
        }
        if request_report(pointers) {
            // SAFETY: terminating our own process; Rust's handler would abort uncatchably.
            unsafe {
                let _ = TerminateProcess(GetCurrentProcess(), STATUS_STACK_OVERFLOW);
            }
        }
        EXCEPTION_CONTINUE_SEARCH
    }

    fn exception_name(code: u32) -> &'static str {
        match code {
            0xC000_0005 => "ACCESS_VIOLATION",
            0xC000_00FD => "STACK_OVERFLOW",
            0xC000_001D => "ILLEGAL_INSTRUCTION",
            0xC000_0094 => "INTEGER_DIVIDE_BY_ZERO",
            0xC000_0409 => "STACK_BUFFER_OVERRUN",
            0x8000_0003 => "BREAKPOINT",
            _ => "UNKNOWN",
        }
    }

    fn writer_thread() {
        let Some(&(request, done)) = EVENTS.get() else {
            return;
        };
        loop {
            // SAFETY: waiting on our own event handle.
            unsafe { WaitForSingleObject(handle(request), INFINITE) };
            let pointers = EXCEPTION.load(Ordering::SeqCst);
            // SAFETY: the crashed thread blocks until `done`, keeping `pointers` valid.
            let (code, address) = unsafe {
                if pointers.is_null() {
                    (0, std::ptr::null_mut())
                } else {
                    let record = &*(*pointers).ExceptionRecord;
                    (record.ExceptionCode.0 as u32, record.ExceptionAddress)
                }
            };
            let name = exception_name(code);
            let details = json!({
                "exception": {
                    "code": format!("0x{code:08X}"),
                    "name": name,
                    "address": format!("{address:p}"),
                    "thread_id": CRASH_THREAD.load(Ordering::SeqCst),
                }
            });
            let _ = super::write_report("exception", name, details, |path| {
                write_minidump(
                    path,
                    Some((CRASH_THREAD.load(Ordering::SeqCst), pointers.cast())),
                )
            });
            // SAFETY: signalling our own event.
            unsafe {
                let _ = SetEvent(handle(done));
            }
        }
    }

    /// Writes a minidump of this process; with `exception = (thread id, EXCEPTION_POINTERS)`
    /// the dump carries that thread's exception context.
    pub(super) fn write_minidump(
        path: &Path,
        exception: Option<(u32, *mut c_void)>,
    ) -> Result<(), String> {
        let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let info = exception.map(|(thread, pointers)| MINIDUMP_EXCEPTION_INFORMATION {
            ThreadId: thread,
            ExceptionPointers: pointers.cast(),
            ClientPointers: false.into(),
        });
        // SAFETY: valid process handle/id, an open writable file handle, and exception info
        // that (if present) points at a live EXCEPTION_POINTERS of a blocked thread.
        unsafe {
            MiniDumpWriteDump(
                GetCurrentProcess(),
                GetCurrentProcessId(),
                HANDLE(file.as_raw_handle()),
                MiniDumpWithThreadInfo | MiniDumpWithIndirectlyReferencedMemory,
                info.as_ref().map(std::ptr::from_ref),
                None,
                None,
            )
        }
        .map_err(|e| format!("MiniDumpWriteDump: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_formatting() {
        assert_eq!(utc_string(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_string(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc_string(1_798_502_400 + 3_661), "2026-12-29T01:01:01Z");
    }

    #[test]
    fn crash_test_names() {
        assert_eq!(CrashTest::parse("panic"), Some(CrashTest::Panic));
        assert_eq!(
            CrashTest::parse("access-violation"),
            Some(CrashTest::AccessViolation)
        );
        assert_eq!(
            CrashTest::parse("stack-overflow"),
            Some(CrashTest::StackOverflow)
        );
        assert_eq!(CrashTest::parse("nope"), None);
    }

    #[cfg(windows)]
    #[test]
    fn minidump_of_the_running_process() {
        let dir = std::env::temp_dir().join(format!("fe_crash_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("test.dmp");
        dump_current_process(&path, None).expect("minidump");
        let bytes = std::fs::read(&path).expect("read dump");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(&bytes[..4], b"MDMP");
        assert!(bytes.len() > 1024);
    }
}
