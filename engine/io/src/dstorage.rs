//! The DirectStorage backend of the I/O scheduler (Win64; runtime-io-and-packaging.md).
//!
//! - One DirectStorage queue per [`IoPriority`] (critical → realtime, high → high, normal →
//!   normal, background → low), memory destinations, so no D3D12 device is needed here.
//!   GPU destinations (decompressing straight into buffers and textures) use the same streams
//!   through `fe_rhi_d3d12` users.
//! - GDeflate chunks are decompressed by DirectStorage ([`ReadData::decompressed`]).
//! - Completion: every request is followed by a status entry (one slot per read in flight)
//!   and a set-event; a completion thread wakes on the event and delivers finished reads.
//! - `dstorage.dll` and `dstoragecore.dll` (Microsoft's redistributable runtime, version
//!   [`DLL_VERSION`]) are loaded at runtime. Without them [`DirectStorageBackend::new`] fails
//!   cleanly and the scheduler falls back to the thread backend.
//!
//! [`ReadData::decompressed`]: crate::sched::ReadData::decompressed

use std::any::Any;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use direct_storage::runtime_loaded::{DStorageGetFactory, DStorageSetConfiguration};
use direct_storage::{
    DSTORAGE_COMPRESSION_FORMAT_GDEFLATE, DSTORAGE_COMPRESSION_FORMAT_NONE, DSTORAGE_CONFIGURATION,
    DSTORAGE_DESTINATION, DSTORAGE_DESTINATION_MEMORY, DSTORAGE_PRIORITY, DSTORAGE_PRIORITY_HIGH,
    DSTORAGE_PRIORITY_LOW, DSTORAGE_PRIORITY_NORMAL, DSTORAGE_PRIORITY_REALTIME,
    DSTORAGE_QUEUE_DESC, DSTORAGE_REQUEST, DSTORAGE_REQUEST_DESTINATION_MEMORY,
    DSTORAGE_REQUEST_OPTIONS, DSTORAGE_REQUEST_SOURCE_FILE, DSTORAGE_SOURCE, DSTORAGE_SOURCE_FILE,
    IDStorageFactory, IDStorageFile, IDStorageQueue1, IDStorageStatusArray,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::LibraryLoader::{LoadLibraryW, SetDllDirectoryW};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::core::{HSTRING, PCSTR};

use crate::sched::{Backend, BackendDone, BackendRead, IoPriority};

/// The DirectStorage runtime version this backend is built and tested against.
pub const DLL_VERSION: &str = "1.2.2";
/// Reads kept in flight (DirectStorage batches many small requests well).
pub const QUEUE_DEPTH: usize = 64;
/// The staging buffer this backend asks for: no single request may decompress to more
/// (`E_DSTORAGE_REQUEST_TOO_LARGE`). Larger reads go to a small thread fallback and are
/// decompressed on the CPU.
pub const STAGING_BUFFER: u32 = 64 * 1024 * 1024;
/// DirectStorage's default, assumed when the size cannot be set (it is fixed once the
/// process has created a queue).
const DEFAULT_STAGING_BUFFER: u32 = 32 * 1024 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A file opened through DirectStorage.
struct DsFile {
    file: IDStorageFile,
    /// The same file for the oversize fallback.
    fallback: Arc<dyn Any + Send + Sync>,
}

// SAFETY: DirectStorage objects are free-threaded COM objects (the DirectStorage
// documentation: "all DirectStorage interfaces are thread safe").
unsafe impl Send for DsFile {}
// SAFETY: as above.
unsafe impl Sync for DsFile {}

struct InFlight {
    slot: u32,
    /// The destination; DirectStorage writes into it until the slot completes.
    buffer: Vec<u8>,
    decompressed: bool,
    done: BackendDone,
}

struct State {
    free: Vec<u32>,
    in_flight: Vec<InFlight>,
    shutdown: bool,
}

struct Shared {
    status: IDStorageStatusArray,
    event: HANDLE,
    state: Mutex<State>,
    idle: Condvar,
}

// SAFETY: free-threaded DirectStorage objects and a Win32 event handle (usable from any
// thread); the mutable state is behind the mutex.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

/// The DirectStorage backend.
pub struct DirectStorageBackend {
    factory: IDStorageFactory,
    queues: Vec<IDStorageQueue1>,
    shared: Arc<Shared>,
    completion: Mutex<Option<JoinHandle<()>>>,
    /// Reads too large for the staging buffer.
    oversize: crate::sched::ThreadBackend,
    /// The largest request DirectStorage accepts here.
    staging: u32,
}

// SAFETY: free-threaded DirectStorage objects; see `Shared`.
unsafe impl Send for DirectStorageBackend {}
// SAFETY: as above.
unsafe impl Sync for DirectStorageBackend {}

impl std::fmt::Debug for DirectStorageBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectStorageBackend")
            .field("queue_depth", &QUEUE_DEPTH)
            .finish_non_exhaustive()
    }
}

fn ds_priority(priority: IoPriority) -> DSTORAGE_PRIORITY {
    match priority {
        IoPriority::Critical => DSTORAGE_PRIORITY_REALTIME,
        IoPriority::High => DSTORAGE_PRIORITY_HIGH,
        IoPriority::Normal => DSTORAGE_PRIORITY_NORMAL,
        IoPriority::Background => DSTORAGE_PRIORITY_LOW,
    }
}

/// Whether the DirectStorage runtime can be loaded (from `dll_dir` if given, else the usual DLL
/// search path: the executable's directory first).
pub fn available(dll_dir: Option<&Path>) -> bool {
    load_runtime(dll_dir).is_ok()
}

fn load_runtime(dll_dir: Option<&Path>) -> Result<(), String> {
    if let Some(dir) = dll_dir {
        // SAFETY: a valid wide string; affects later LoadLibrary searches of this process only.
        unsafe { SetDllDirectoryW(&HSTRING::from(dir.as_os_str())) }
            .map_err(|e| format!("SetDllDirectory {}: {e}", dir.display()))?;
    }
    for dll in ["dstoragecore.dll", "dstorage.dll"] {
        // SAFETY: loads a library by name; the module stays loaded for the process (the
        // bindings load it again by name).
        unsafe { LoadLibraryW(&HSTRING::from(dll)) }.map_err(|e| format!("{dll}: {e}"))?;
    }
    Ok(())
}

impl DirectStorageBackend {
    /// Loads the runtime and creates the queues; fails (without panicking) if the DLLs are
    /// missing or DirectStorage is unusable.
    pub fn new(dll_dir: Option<&Path>) -> Result<DirectStorageBackend, String> {
        load_runtime(dll_dir)?;
        let config = DSTORAGE_CONFIGURATION::default();
        // SAFETY: called before the factory is created, as DirectStorage requires; plain data.
        let _ = unsafe { DStorageSetConfiguration(&config) };
        // SAFETY: the runtime is loaded (checked above), so the bindings find the export.
        let factory: IDStorageFactory =
            unsafe { DStorageGetFactory() }.map_err(|e| format!("DStorageGetFactory: {e}"))?;
        // SAFETY: plain call; DirectStorage refuses it once the process has a queue, and then
        // the default (or an earlier backend's size, at least the default) applies.
        let staging = match unsafe { factory.SetStagingBufferSize(STAGING_BUFFER) } {
            Ok(()) => STAGING_BUFFER,
            Err(_) => DEFAULT_STAGING_BUFFER,
        };
        let mut queues = Vec::new();
        for priority in IoPriority::ALL {
            let name = std::ffi::CString::new(format!("fe-io-{priority:?}")).unwrap_or_default();
            let desc = DSTORAGE_QUEUE_DESC {
                SourceType: DSTORAGE_REQUEST_SOURCE_FILE,
                Capacity: 1024,
                Priority: ds_priority(priority),
                Name: PCSTR(name.as_ptr().cast()),
                // Memory destinations only: no device.
                Device: std::mem::ManuallyDrop::new(None),
            };
            // SAFETY: a valid description; the name outlives the call.
            let queue: IDStorageQueue1 =
                unsafe { factory.CreateQueue(&desc) }.map_err(|e| format!("CreateQueue: {e}"))?;
            queues.push(queue);
        }
        // SAFETY: plain creation call; the name is null.
        let status: IDStorageStatusArray =
            unsafe { factory.CreateStatusArray(QUEUE_DEPTH as u32, PCSTR::null()) }
                .map_err(|e| format!("CreateStatusArray: {e}"))?;
        // SAFETY: an unnamed auto-reset event, closed in `Drop`.
        let event = unsafe { CreateEventW(None, false, false, None) }
            .map_err(|e| format!("CreateEvent: {e}"))?;
        let shared = Arc::new(Shared {
            status,
            event,
            state: Mutex::new(State {
                free: (0..QUEUE_DEPTH as u32).rev().collect(),
                in_flight: Vec::new(),
                shutdown: false,
            }),
            idle: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        let completion = std::thread::Builder::new()
            .name("fe-io-dstorage".into())
            .spawn(move || complete_loop(&worker))
            .map_err(|e| e.to_string())?;
        Ok(DirectStorageBackend {
            factory,
            queues,
            shared,
            completion: Mutex::new(Some(completion)),
            oversize: crate::sched::ThreadBackend::new(2, false),
            staging,
        })
    }
}

fn complete_loop(shared: &Shared) {
    loop {
        // SAFETY: a valid event handle owned by `Shared`.
        unsafe { WaitForSingleObject(shared.event, 5) };
        let (finished, stop) = {
            let mut state = lock(&shared.state);
            let mut finished = Vec::new();
            let mut i = 0;
            while i < state.in_flight.len() {
                // SAFETY: the slot index is within the array's capacity.
                if unsafe { shared.status.IsComplete(state.in_flight[i].slot) } {
                    let item = state.in_flight.swap_remove(i);
                    // SAFETY: as above; the slot is complete.
                    let result = unsafe { shared.status.GetHResult(item.slot) };
                    state.free.push(item.slot);
                    finished.push((item, result));
                } else {
                    i += 1;
                }
            }
            if state.in_flight.is_empty() {
                shared.idle.notify_all();
            }
            (finished, state.shutdown && state.in_flight.is_empty())
        };
        for (item, result) in finished {
            (item.done)(match result {
                Ok(()) => Ok((item.buffer, item.decompressed)),
                Err(e) => Err(format!("DirectStorage: {e}")),
            });
        }
        if stop {
            return;
        }
    }
}

impl Backend for DirectStorageBackend {
    fn name(&self) -> &'static str {
        "directstorage"
    }

    fn open(&self, path: &Path) -> std::io::Result<(Arc<dyn Any + Send + Sync>, u64)> {
        let size = std::fs::metadata(path)?.len();
        // SAFETY: a valid wide path string.
        let file: IDStorageFile =
            unsafe { self.factory.OpenFile(&HSTRING::from(path.as_os_str())) }
                .map_err(|e| std::io::Error::other(format!("DirectStorage OpenFile: {e}")))?;
        let (fallback, _) = self.oversize.open(path)?;
        Ok((Arc::new(DsFile { file, fallback }), size))
    }

    fn queue_depth(&self) -> usize {
        QUEUE_DEPTH
    }

    fn submit(&self, read: BackendRead, done: BackendDone) {
        let Some(file) = read.handle.downcast_ref::<DsFile>() else {
            return done(Err("file not opened by the DirectStorage backend".into()));
        };
        let out_len = read.gdeflate_size.unwrap_or(read.len);
        if out_len > u64::from(self.staging) {
            // Stored bytes through the fallback; the scheduler's user decompresses on the CPU.
            let fallback = BackendRead {
                handle: Arc::clone(&file.fallback),
                offset: read.offset,
                len: read.len,
                priority: read.priority,
                gdeflate_size: None,
            };
            return self.oversize.submit(fallback, done);
        }
        let (Ok(size), Ok(out_size)) = (u32::try_from(read.len), u32::try_from(out_len)) else {
            return done(Err("DirectStorage requests are limited to 4 GiB".into()));
        };
        let mut buffer = vec![0u8; out_len as usize];
        let mut options = DSTORAGE_REQUEST_OPTIONS::default();
        options.set_SourceType(DSTORAGE_REQUEST_SOURCE_FILE);
        options.set_DestinationType(DSTORAGE_REQUEST_DESTINATION_MEMORY);
        options.set_CompressionFormat(if read.gdeflate_size.is_some() {
            DSTORAGE_COMPRESSION_FORMAT_GDEFLATE
        } else {
            DSTORAGE_COMPRESSION_FORMAT_NONE
        });
        let request = DSTORAGE_REQUEST {
            Options: options,
            Source: DSTORAGE_SOURCE {
                File: std::mem::ManuallyDrop::new(DSTORAGE_SOURCE_FILE {
                    // SAFETY: a borrowed copy of the interface pointer, never released through
                    // this copy (ManuallyDrop); the file outlives the request (the scheduler
                    // holds it until completion).
                    Source: unsafe { direct_storage::readonly_copy(&file.file) },
                    Offset: read.offset,
                    Size: size,
                }),
            },
            Destination: DSTORAGE_DESTINATION {
                Memory: DSTORAGE_DESTINATION_MEMORY {
                    Buffer: buffer.as_mut_ptr().cast(),
                    Size: out_size,
                },
            },
            UncompressedSize: out_size,
            CancellationTag: 0,
            Name: PCSTR::null(),
        };
        let queue = &self.queues[read.priority as usize];
        let mut state = lock(&self.shared.state);
        let Some(slot) = state.free.pop() else {
            drop(state);
            return done(Err("DirectStorage status slots exhausted".into()));
        };
        // The buffer's heap allocation does not move when the Vec does.
        state.in_flight.push(InFlight {
            slot,
            buffer,
            decompressed: read.gdeflate_size.is_some(),
            done,
        });
        // SAFETY: a fully initialized request whose destination stays alive in `in_flight`
        // until its status slot completes; the slot is ours until then.
        unsafe {
            queue.EnqueueRequest(&request);
            queue.EnqueueStatus(&self.shared.status, slot);
            queue.EnqueueSetEvent(self.shared.event);
            queue.Submit();
        }
    }
}

impl Drop for DirectStorageBackend {
    fn drop(&mut self) {
        {
            let mut state = lock(&self.shared.state);
            state.shutdown = true;
            while !state.in_flight.is_empty() {
                state = self
                    .shared
                    .idle
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }
        // SAFETY: a valid event handle; wakes the completion thread so it sees the shutdown.
        let _ = unsafe { SetEvent(self.shared.event) };
        if let Some(thread) = lock(&self.completion).take() {
            let _ = thread.join();
        }
        for queue in &self.queues {
            // SAFETY: no request is in flight any more.
            unsafe { queue.Close() };
        }
        // SAFETY: the completion thread has exited; nothing waits on the event.
        let _ = unsafe { CloseHandle(self.shared.event) };
    }
}

#[cfg(test)]
#[path = "dstorage_tests.rs"]
mod tests;
