//! The I/O scheduler (runtime-io-and-packaging.md: I/O scheduler): every read the engine makes
//! goes through one queue that decides what the storage device works on next.
//!
//! - **Priorities:** [`IoPriority::Critical`] (blocking loads) before `High` (visible pages)
//!   before `Normal` (streaming) before `Background` (prefetch). Within a priority, the
//!   earliest deadline goes first, then submission order.
//! - **Bounded queue depth:** at most [`Backend::queue_depth`] reads are in flight, so a
//!   critical request that arrives behind a flood of background reads waits for one read to
//!   finish, not for the flood.
//! - **Deadlines:** a read that completes after its deadline counts as a miss; one marked
//!   `drop_if_late` that is still queued at its deadline is not read at all
//!   ([`IoError::DeadlineMissed`]): speculative work that is useless late.
//! - **Cancellation:** [`Ticket::cancel`] removes a queued read (it is never issued) or
//!   discards an in-flight one's result. The callback runs exactly once either way.
//! - **Backends:** [`ThreadBackend`] (positional reads on dedicated I/O threads, optionally
//!   unbuffered; every platform) and DirectStorage on Win64 (`crate::dstorage`), which also
//!   decompresses GDeflate.
//!
//! Callbacks run on I/O threads: they must be quick (the asset loader's spawns a job).

use std::any::Any;
use std::cmp::Ordering as CmpOrdering;
use std::collections::BinaryHeap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Instant;

use crate::IoError;

/// How urgent a read is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IoPriority {
    /// Something is blocked on it (a map load, a missing texture on screen).
    Critical,
    /// Needed for the current view (visible geometry and texture pages).
    High,
    /// Streaming ahead of need.
    Normal,
    /// Prefetch; may wait indefinitely.
    Background,
}

impl IoPriority {
    pub const ALL: [IoPriority; 4] = [
        IoPriority::Critical,
        IoPriority::High,
        IoPriority::Normal,
        IoPriority::Background,
    ];

    fn index(self) -> usize {
        self as usize
    }
}

/// A file opened by the scheduler's backend.
pub struct IoFile {
    path: PathBuf,
    size: u64,
    handle: Arc<dyn Any + Send + Sync>,
}

impl std::fmt::Debug for IoFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IoFile")
            .field("path", &self.path)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl IoFile {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn size(&self) -> u64 {
        self.size
    }
}

/// One read.
#[derive(Debug, Clone)]
pub struct ReadRequest {
    pub file: Arc<IoFile>,
    pub offset: u64,
    /// Bytes to read (stored size for compressed chunks).
    pub len: u64,
    pub priority: IoPriority,
    pub deadline: Option<Instant>,
    /// Do not read at all if still queued at the deadline.
    pub drop_if_late: bool,
    /// The bytes are a GDeflate stream of this uncompressed size: backends that can decompress
    /// it (DirectStorage) return the uncompressed bytes.
    pub gdeflate_size: Option<u64>,
}

impl ReadRequest {
    pub fn new(file: Arc<IoFile>, offset: u64, len: u64, priority: IoPriority) -> ReadRequest {
        ReadRequest {
            file,
            offset,
            len,
            priority,
            deadline: None,
            drop_if_late: false,
            gdeflate_size: None,
        }
    }
}

/// What a read produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadData {
    pub bytes: Vec<u8>,
    /// A GDeflate request came back decompressed (otherwise the stored bytes).
    pub decompressed: bool,
}

/// The completion callback of a read.
pub type ReadDone = Box<dyn FnOnce(Result<ReadData, IoError>) + Send>;

/// What [`Ticket::cancel`] achieved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    /// Still queued: the read never happens.
    NotStarted,
    /// In flight: the read finishes but its result is dropped.
    Discarded,
    /// Already completed (the callback ran with the result).
    TooLate,
}

/// Counters of a scheduler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IoStats {
    pub submitted: u64,
    pub completed: u64,
    pub failed: u64,
    pub cancelled: u64,
    /// Not read because they were still queued at their deadline.
    pub dropped_late: u64,
    /// Completed after their deadline.
    pub deadline_misses: u64,
    /// Bytes read from storage.
    pub bytes: u64,
    pub peak_in_flight: u64,
    /// Completed reads per priority.
    pub completed_by_priority: [u64; 4],
}

// ---------------------------------------------------------------------------------------------
// Backends

/// A read handed to a backend.
#[derive(Clone)]
pub struct BackendRead {
    pub handle: Arc<dyn Any + Send + Sync>,
    pub offset: u64,
    pub len: u64,
    pub priority: IoPriority,
    pub gdeflate_size: Option<u64>,
}

impl std::fmt::Debug for BackendRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackendRead")
            .field("offset", &self.offset)
            .field("len", &self.len)
            .field("priority", &self.priority)
            .field("gdeflate_size", &self.gdeflate_size)
            .finish_non_exhaustive()
    }
}

/// The completion of a backend read: the bytes and whether they were decompressed.
pub type BackendDone = Box<dyn FnOnce(Result<(Vec<u8>, bool), String>) + Send>;

/// Something that performs reads.
pub trait Backend: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    /// Opens a file for reading: (backend handle, size).
    fn open(&self, path: &Path) -> std::io::Result<(Arc<dyn Any + Send + Sync>, u64)>;
    /// Reads the scheduler keeps in flight.
    fn queue_depth(&self) -> usize;
    /// Starts a read; `done` runs once, on any thread.
    fn submit(&self, read: BackendRead, done: BackendDone);
}

/// I/O threads of the portable backend: enough reads in flight to keep an NVMe drive busy.
pub const DEFAULT_IO_THREADS: usize = 8;

#[cfg(windows)]
const NO_BUFFERING: u32 = 0x2000_0000;
/// Sector alignment unbuffered reads use (offset, length and buffer address).
const SECTOR: u64 = 4096;

/// Positional reads on dedicated I/O threads: portable, and as many reads in flight as threads.
/// With `unbuffered` (Windows), reads bypass the OS file cache, which measures the device.
pub struct ThreadBackend {
    sender: Mutex<Option<mpsc::Sender<(BackendRead, BackendDone)>>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    count: usize,
    unbuffered: bool,
}

impl std::fmt::Debug for ThreadBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThreadBackend")
            .field("threads", &self.count)
            .field("unbuffered", &self.unbuffered)
            .finish()
    }
}

/// Fills `buf` from `offset` until it is full or the file ends. With `sector_aligned` (an
/// unbuffered handle), a short read means end of file: continuing would read at an unaligned
/// offset, which unbuffered handles reject.
fn read_at(
    file: &std::fs::File,
    buf: &mut [u8],
    offset: u64,
    sector_aligned: bool,
) -> std::io::Result<usize> {
    let mut done = 0;
    while done < buf.len() {
        if sector_aligned && !(done as u64).is_multiple_of(SECTOR) {
            break;
        }
        #[cfg(windows)]
        let n =
            std::os::windows::fs::FileExt::seek_read(file, &mut buf[done..], offset + done as u64)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, &mut buf[done..], offset + done as u64)?;
        if n == 0 {
            break;
        }
        done += n;
    }
    Ok(done)
}

/// Reads `len` bytes at `offset` with sector-aligned offset, length and buffer (unbuffered
/// handles require all three), then copies the requested range out.
fn read_aligned(file: &std::fs::File, offset: u64, len: u64) -> std::io::Result<Vec<u8>> {
    let start = offset / SECTOR * SECTOR;
    let end = (offset + len).div_ceil(SECTOR) * SECTOR;
    let span = (end - start) as usize;
    let mut raw = vec![0u8; span + SECTOR as usize];
    let skew = raw.as_ptr().align_offset(SECTOR as usize);
    let got = read_at(file, &mut raw[skew..skew + span], start, true)?;
    let from = (offset - start) as usize;
    if got < from + len as usize {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    Ok(raw[skew + from..skew + from + len as usize].to_vec())
}

impl ThreadBackend {
    pub fn new(threads: usize, unbuffered: bool) -> ThreadBackend {
        let count = threads.max(1);
        let (sender, receiver) = mpsc::channel::<(BackendRead, BackendDone)>();
        let receiver = Arc::new(Mutex::new(receiver));
        let handles = (0..count)
            .map(|i| {
                let receiver = Arc::clone(&receiver);
                std::thread::Builder::new()
                    .name(format!("fe-io-{i}"))
                    .spawn(move || {
                        loop {
                            let next = lock(&receiver).recv();
                            let Ok((read, done)) = next else { break };
                            let result = match read.handle.downcast_ref::<(std::fs::File, bool)>() {
                                Some((file, unbuffered)) => {
                                    let bytes = if *unbuffered {
                                        read_aligned(file, read.offset, read.len)
                                    } else {
                                        let mut buf = vec![0u8; read.len as usize];
                                        read_at(file, &mut buf, read.offset, false).and_then(|n| {
                                            if n == buf.len() {
                                                Ok(buf)
                                            } else {
                                                Err(std::io::ErrorKind::UnexpectedEof.into())
                                            }
                                        })
                                    };
                                    bytes.map(|b| (b, false)).map_err(|e| e.to_string())
                                }
                                None => Err("file not opened by this backend".to_owned()),
                            };
                            done(result);
                        }
                    })
                    .expect("spawn an I/O thread")
            })
            .collect();
        ThreadBackend {
            sender: Mutex::new(Some(sender)),
            threads: Mutex::new(handles),
            count,
            unbuffered,
        }
    }
}

impl Backend for ThreadBackend {
    fn name(&self) -> &'static str {
        if self.unbuffered {
            "threads-unbuffered"
        } else {
            "threads"
        }
    }

    fn open(&self, path: &Path) -> std::io::Result<(Arc<dyn Any + Send + Sync>, u64)> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        let unbuffered = self.unbuffered && cfg!(windows);
        #[cfg(windows)]
        if unbuffered {
            std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, NO_BUFFERING);
        }
        let file = options.open(path)?;
        let size = file.metadata()?.len();
        Ok((Arc::new((file, unbuffered)), size))
    }

    fn queue_depth(&self) -> usize {
        self.count
    }

    fn submit(&self, read: BackendRead, done: BackendDone) {
        let sent = lock(&self.sender).as_ref().map(|s| s.send((read, done)));
        if let Some(Err(mpsc::SendError((_, done)))) = sent {
            done(Err("the I/O threads have stopped".into()));
        }
    }
}

impl Drop for ThreadBackend {
    fn drop(&mut self) {
        lock(&self.sender).take();
        for handle in lock(&self.threads).drain(..) {
            let _ = handle.join();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The scheduler

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

const QUEUED: u8 = 0;
const IN_FLIGHT: u8 = 1;
const DONE: u8 = 2;

struct Pending {
    request: ReadRequest,
    seq: u64,
    state: AtomicU8,
    done: Mutex<Option<ReadDone>>,
}

impl Pending {
    /// Runs the callback if nobody has (exactly once overall).
    fn deliver(&self, result: Result<ReadData, IoError>) -> bool {
        let done = lock(&self.done).take();
        match done {
            Some(done) => {
                done(result);
                true
            }
            None => false,
        }
    }
}

/// Heap order: priority, then deadline, then submission order.
struct Queued(Arc<Pending>);

impl Queued {
    /// Larger is served first: higher priority, earlier deadline (none = last), lower seq.
    fn key(
        &self,
    ) -> (
        std::cmp::Reverse<IoPriority>,
        std::cmp::Reverse<Instant>,
        std::cmp::Reverse<u64>,
    ) {
        let r = &self.0.request;
        (
            std::cmp::Reverse(r.priority),
            std::cmp::Reverse(r.deadline.unwrap_or_else(far_future)),
            std::cmp::Reverse(self.0.seq),
        )
    }
}

fn far_future() -> Instant {
    // A fixed, very distant instant: deadlines are compared, never waited for.
    static FAR: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *FAR.get_or_init(|| Instant::now() + std::time::Duration::from_secs(10 * 365 * 24 * 3600))
}

impl PartialEq for Queued {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}
impl Eq for Queued {}
impl PartialOrd for Queued {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}
impl Ord for Queued {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        self.key().cmp(&other.key())
    }
}

struct QueueState {
    heap: BinaryHeap<Queued>,
    in_flight: usize,
    shutdown: bool,
    next_seq: u64,
}

struct Shared {
    backend: Box<dyn Backend>,
    queue: Mutex<QueueState>,
    wake: Condvar,
    submitted: AtomicU64,
    completed: AtomicU64,
    failed: AtomicU64,
    cancelled: AtomicU64,
    dropped_late: AtomicU64,
    deadline_misses: AtomicU64,
    bytes: AtomicU64,
    peak_in_flight: AtomicU64,
    by_priority: [AtomicU64; 4],
}

/// A handle to a submitted read.
#[derive(Clone)]
pub struct Ticket {
    pending: Arc<Pending>,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ticket")
            .field("seq", &self.pending.seq)
            .finish_non_exhaustive()
    }
}

impl Ticket {
    /// Cancels the read; its callback gets [`IoError::Cancelled`] unless it already ran.
    pub fn cancel(&self) -> CancelOutcome {
        let state = self.pending.state.load(Ordering::Acquire);
        if state == DONE || !self.pending.deliver(Err(IoError::Cancelled)) {
            return CancelOutcome::TooLate;
        }
        self.shared.cancelled.fetch_add(1, Ordering::Relaxed);
        if state == QUEUED
            && self
                .pending
                .state
                .compare_exchange(QUEUED, DONE, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            CancelOutcome::NotStarted
        } else {
            CancelOutcome::Discarded
        }
    }

    pub fn is_done(&self) -> bool {
        self.pending.state.load(Ordering::Acquire) == DONE || lock(&self.pending.done).is_none()
    }
}

/// The I/O scheduler: one queue in front of a backend.
pub struct IoScheduler {
    shared: Arc<Shared>,
    dispatcher: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for IoScheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IoScheduler")
            .field("backend", &self.shared.backend.name())
            .field("queue_depth", &self.shared.backend.queue_depth())
            .finish_non_exhaustive()
    }
}

impl IoScheduler {
    pub fn new(backend: Box<dyn Backend>) -> IoScheduler {
        let shared = Arc::new(Shared {
            backend,
            queue: Mutex::new(QueueState {
                heap: BinaryHeap::new(),
                in_flight: 0,
                shutdown: false,
                next_seq: 0,
            }),
            wake: Condvar::new(),
            submitted: AtomicU64::new(0),
            completed: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            cancelled: AtomicU64::new(0),
            dropped_late: AtomicU64::new(0),
            deadline_misses: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            peak_in_flight: AtomicU64::new(0),
            by_priority: Default::default(),
        });
        let worker = Arc::clone(&shared);
        let dispatcher = std::thread::Builder::new()
            .name("fe-io-sched".into())
            .spawn(move || dispatch(&worker))
            .expect("spawn the I/O dispatcher");
        IoScheduler {
            shared,
            dispatcher: Some(dispatcher),
        }
    }

    /// The best backend this machine offers: DirectStorage where available (Win64), else
    /// [`ThreadBackend`] with [`DEFAULT_IO_THREADS`] reads in flight.
    pub fn best_available() -> IoScheduler {
        let dir = std::env::var_os("FE_DSTORAGE_DIR").map(PathBuf::from);
        let scheduler = match IoScheduler::direct_storage(dir.as_deref()) {
            Ok(scheduler) => scheduler,
            Err(reason) => {
                tracing::info!(%reason, "DirectStorage unavailable, reading on I/O threads");
                IoScheduler::with_threads(DEFAULT_IO_THREADS, false)
            }
        };
        tracing::info!(backend = scheduler.backend_name(), "I/O scheduler ready");
        scheduler
    }

    /// A scheduler over DirectStorage (Win64), loading its runtime from `dll_dir` if given
    /// (otherwise the executable's directory and the DLL search path).
    pub fn direct_storage(dll_dir: Option<&Path>) -> Result<IoScheduler, String> {
        #[cfg(windows)]
        {
            crate::dstorage::DirectStorageBackend::new(dll_dir)
                .map(|backend| IoScheduler::new(Box::new(backend)))
        }
        #[cfg(not(windows))]
        {
            let _ = dll_dir;
            Err("DirectStorage is Windows-only".into())
        }
    }

    /// A scheduler over [`ThreadBackend`] (`threads` reads in flight).
    pub fn with_threads(threads: usize, unbuffered: bool) -> IoScheduler {
        IoScheduler::new(Box::new(ThreadBackend::new(threads, unbuffered)))
    }

    pub fn backend_name(&self) -> &'static str {
        self.shared.backend.name()
    }

    pub fn open(&self, path: &Path) -> Result<Arc<IoFile>, IoError> {
        let (handle, size) = self.shared.backend.open(path).map_err(|e| IoError::Read {
            origin: path.display().to_string(),
            error: e.to_string(),
        })?;
        Ok(Arc::new(IoFile {
            path: path.to_path_buf(),
            size,
            handle,
        }))
    }

    /// Queues a read; `done` runs once with the result (or [`IoError::Cancelled`] /
    /// [`IoError::DeadlineMissed`]).
    pub fn read(
        &self,
        request: ReadRequest,
        done: impl FnOnce(Result<ReadData, IoError>) + Send + 'static,
    ) -> Ticket {
        let mut queue = lock(&self.shared.queue);
        let seq = queue.next_seq;
        queue.next_seq += 1;
        let pending = Arc::new(Pending {
            request,
            seq,
            state: AtomicU8::new(QUEUED),
            done: Mutex::new(Some(Box::new(done))),
        });
        self.shared.submitted.fetch_add(1, Ordering::Relaxed);
        if queue.shutdown {
            drop(queue);
            pending.state.store(DONE, Ordering::Release);
            pending.deliver(Err(IoError::Cancelled));
        } else {
            queue.heap.push(Queued(Arc::clone(&pending)));
            drop(queue);
            self.shared.wake.notify_all();
        }
        Ticket {
            pending,
            shared: Arc::clone(&self.shared),
        }
    }

    /// Reads and waits (tools and tests).
    pub fn read_blocking(&self, request: ReadRequest) -> Result<ReadData, IoError> {
        let (sender, receiver) = mpsc::channel();
        self.read(request, move |r| {
            let _ = sender.send(r);
        });
        receiver.recv().unwrap_or(Err(IoError::Cancelled))
    }

    pub fn stats(&self) -> IoStats {
        let s = &self.shared;
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        IoStats {
            submitted: get(&s.submitted),
            completed: get(&s.completed),
            failed: get(&s.failed),
            cancelled: get(&s.cancelled),
            dropped_late: get(&s.dropped_late),
            deadline_misses: get(&s.deadline_misses),
            bytes: get(&s.bytes),
            peak_in_flight: get(&s.peak_in_flight),
            completed_by_priority: std::array::from_fn(|i| get(&s.by_priority[i])),
        }
    }

    /// Reads queued and in flight.
    pub fn outstanding(&self) -> usize {
        let q = lock(&self.shared.queue);
        q.heap.len() + q.in_flight
    }
}

impl Drop for IoScheduler {
    fn drop(&mut self) {
        let drained: Vec<Queued> = {
            let mut q = lock(&self.shared.queue);
            q.shutdown = true;
            q.heap.drain().collect()
        };
        for item in drained {
            if item.0.state.swap(DONE, Ordering::AcqRel) == QUEUED {
                item.0.deliver(Err(IoError::Cancelled));
            }
        }
        self.shared.wake.notify_all();
        if let Some(d) = self.dispatcher.take() {
            let _ = d.join();
        }
        // Wait for in-flight reads so their callbacks never outlive the scheduler.
        let mut q = lock(&self.shared.queue);
        while q.in_flight > 0 {
            q = self
                .shared
                .wake
                .wait(q)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

fn dispatch(shared: &Arc<Shared>) {
    let depth = shared.backend.queue_depth().max(1);
    loop {
        let item = {
            let mut q = lock(&shared.queue);
            loop {
                if q.shutdown {
                    return;
                }
                if q.in_flight < depth
                    && let Some(item) = q.heap.pop()
                {
                    if item.0.state.load(Ordering::Acquire) != QUEUED {
                        continue; // cancelled while queued
                    }
                    let r = &item.0.request;
                    if r.drop_if_late && r.deadline.is_some_and(|d| Instant::now() > d) {
                        if item
                            .0
                            .state
                            .compare_exchange(QUEUED, DONE, Ordering::AcqRel, Ordering::Acquire)
                            .is_ok()
                        {
                            shared.dropped_late.fetch_add(1, Ordering::Relaxed);
                            item.0.deliver(Err(IoError::DeadlineMissed));
                        }
                        continue;
                    }
                    if item
                        .0
                        .state
                        .compare_exchange(QUEUED, IN_FLIGHT, Ordering::AcqRel, Ordering::Acquire)
                        .is_err()
                    {
                        continue;
                    }
                    q.in_flight += 1;
                    shared
                        .peak_in_flight
                        .fetch_max(q.in_flight as u64, Ordering::Relaxed);
                    break item;
                }
                q = shared.wake.wait(q).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let pending = item.0;
        let r = &pending.request;
        let read = BackendRead {
            handle: Arc::clone(&r.file.handle),
            offset: r.offset,
            len: r.len,
            priority: r.priority,
            gdeflate_size: r.gdeflate_size,
        };
        let completion = Arc::clone(shared);
        shared.backend.submit(
            read,
            Box::new(move |result| complete(&completion, &pending, result)),
        );
    }
}

fn complete(shared: &Shared, pending: &Pending, result: Result<(Vec<u8>, bool), String>) {
    pending.state.store(DONE, Ordering::Release);
    let r = &pending.request;
    match &result {
        Ok(_) => {
            shared.completed.fetch_add(1, Ordering::Relaxed);
            shared.bytes.fetch_add(r.len, Ordering::Relaxed);
            shared.by_priority[r.priority.index()].fetch_add(1, Ordering::Relaxed);
            fe_core::stat_add!("io.read_bytes", r.len as i64);
            if r.deadline.is_some_and(|d| Instant::now() > d) {
                shared.deadline_misses.fetch_add(1, Ordering::Relaxed);
            }
        }
        Err(_) => {
            shared.failed.fetch_add(1, Ordering::Relaxed);
        }
    }
    pending.deliver(
        result
            .map(|(bytes, decompressed)| ReadData {
                bytes,
                decompressed,
            })
            .map_err(|error| IoError::Read {
                origin: format!("{}@{}+{}", r.file.path.display(), r.offset, r.len),
                error,
            }),
    );
    {
        let mut q = lock(&shared.queue);
        q.in_flight -= 1;
    }
    shared.wake.notify_all();
}

#[cfg(test)]
#[path = "sched_tests.rs"]
mod tests;
