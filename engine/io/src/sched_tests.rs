//! I/O scheduler tests: ordering, depth, cancellation and deadlines against a gated backend
//! (reads complete only when the test says so), and real reads through the thread backend.

use std::any::Any;
use std::path::Path;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::IoError;
use crate::sched::{
    Backend, BackendDone, BackendRead, CancelOutcome, IoPriority, IoScheduler, ReadData,
    ReadRequest,
};

type Held = Arc<Mutex<Vec<(u64, BackendDone)>>>;

/// Records submissions and holds them until released.
struct Gate {
    depth: usize,
    held: Held,
}

impl Backend for Gate {
    fn name(&self) -> &'static str {
        "gate"
    }
    fn open(&self, _: &Path) -> std::io::Result<(Arc<dyn Any + Send + Sync>, u64)> {
        Ok((Arc::new(()), 1 << 30))
    }
    fn queue_depth(&self) -> usize {
        self.depth
    }
    fn submit(&self, read: BackendRead, done: BackendDone) {
        self.held.lock().unwrap().push((read.offset, done));
    }
}

fn gate(depth: usize) -> (IoScheduler, Held) {
    let held: Held = Arc::default();
    let sched = IoScheduler::new(Box::new(Gate {
        depth,
        held: Arc::clone(&held),
    }));
    (sched, held)
}

/// Waits until the backend holds `n` reads.
fn wait_held(held: &Held, n: usize) {
    let start = Instant::now();
    while held.lock().unwrap().len() < n {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "backend never got {n} reads"
        );
        std::thread::yield_now();
    }
}

/// Completes the oldest held read; returns its offset.
fn release(held: &Held) -> u64 {
    let (offset, done) = held.lock().unwrap().remove(0);
    done(Ok((vec![offset as u8; 4], false)));
    offset
}

type Results = Arc<Mutex<Vec<(u64, Result<ReadData, IoError>)>>>;

fn submit(
    sched: &IoScheduler,
    results: &Results,
    offset: u64,
    priority: IoPriority,
    deadline: Option<Instant>,
) -> crate::Ticket {
    let file = sched.open(Path::new("gate")).expect("open");
    let mut request = ReadRequest::new(file, offset, 4, priority);
    request.deadline = deadline;
    let results = Arc::clone(results);
    sched.read(request, move |r| results.lock().unwrap().push((offset, r)))
}

#[test]
fn priority_then_deadline_then_arrival_order() {
    let (sched, held) = gate(1);
    let results: Results = Arc::default();
    // The first read occupies the single slot; the rest queue up.
    submit(&sched, &results, 0, IoPriority::Background, None);
    wait_held(&held, 1);
    let now = Instant::now();
    submit(&sched, &results, 1, IoPriority::Background, None);
    submit(&sched, &results, 2, IoPriority::Normal, None);
    submit(&sched, &results, 3, IoPriority::High, None);
    submit(
        &sched,
        &results,
        4,
        IoPriority::High,
        Some(now + Duration::from_secs(60)),
    );
    submit(
        &sched,
        &results,
        5,
        IoPriority::High,
        Some(now + Duration::from_secs(10)),
    );
    submit(&sched, &results, 6, IoPriority::Critical, None);
    submit(&sched, &results, 7, IoPriority::Normal, None);
    let mut order = Vec::new();
    for k in 0..8 {
        wait_held(&held, 1);
        order.push(release(&held));
        if k < 7 {
            wait_held(&held, 1);
        }
    }
    // Critical; High by deadline (10 s, 60 s, none); Normal FIFO; Background last.
    assert_eq!(order, [0, 6, 5, 4, 3, 2, 7, 1]);
    let stats = sched.stats();
    assert_eq!(
        (stats.submitted, stats.completed, stats.peak_in_flight),
        (8, 8, 1)
    );
    assert_eq!(stats.completed_by_priority, [1, 3, 2, 2]);
}

#[test]
fn queue_depth_bounds_reads_in_flight() {
    let (sched, held) = gate(3);
    let results: Results = Arc::default();
    for i in 0..10 {
        submit(&sched, &results, i, IoPriority::Normal, None);
    }
    wait_held(&held, 3);
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(held.lock().unwrap().len(), 3, "never more than the depth");
    assert_eq!(sched.outstanding(), 10);
    for _ in 0..10 {
        wait_held(&held, 1);
        release(&held);
    }
    assert_eq!(sched.stats().peak_in_flight, 3);
}

#[test]
fn cancellation_before_during_and_after() {
    let (sched, held) = gate(1);
    let results: Results = Arc::default();
    let first = submit(&sched, &results, 0, IoPriority::Normal, None);
    wait_held(&held, 1);
    let queued = submit(&sched, &results, 1, IoPriority::Normal, None);
    // Queued: never issued, the callback says so at once.
    assert_eq!(queued.cancel(), CancelOutcome::NotStarted);
    assert!(matches!(
        results.lock().unwrap().last(),
        Some((1, Err(IoError::Cancelled)))
    ));
    // In flight: the result is dropped when it arrives.
    assert_eq!(first.cancel(), CancelOutcome::Discarded);
    release(&held);
    // Done: too late.
    let last = submit(&sched, &results, 2, IoPriority::Normal, None);
    wait_held(&held, 1);
    release(&held);
    let start = Instant::now();
    while !last.is_done() {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::yield_now();
    }
    assert_eq!(last.cancel(), CancelOutcome::TooLate);
    std::thread::sleep(Duration::from_millis(20));
    let r = results.lock().unwrap();
    // Exactly one callback per read: 1 cancelled, 0 cancelled (result dropped), 2 delivered.
    let offsets: Vec<u64> = r.iter().map(|(o, _)| *o).collect();
    assert_eq!(offsets, [1, 0, 2]);
    assert!(matches!(r[1].1, Err(IoError::Cancelled)));
    assert!(matches!(&r[2].1, Ok(d) if d.bytes == vec![2; 4]));
    assert_eq!(
        held.lock().unwrap().len(),
        0,
        "the cancelled queued read was never submitted"
    );
    assert_eq!(sched.stats().cancelled, 2);
}

#[test]
fn late_speculative_reads_are_dropped_and_late_completions_counted() {
    let (sched, held) = gate(1);
    let results: Results = Arc::default();
    submit(
        &sched,
        &results,
        0,
        IoPriority::Normal,
        Some(Instant::now() + Duration::from_millis(5)),
    );
    wait_held(&held, 1);
    let file = sched.open(Path::new("gate")).expect("open");
    let mut speculative = ReadRequest::new(file, 1, 4, IoPriority::Background);
    speculative.deadline = Some(Instant::now() + Duration::from_millis(5));
    speculative.drop_if_late = true;
    let r = Arc::clone(&results);
    sched.read(speculative, move |x| r.lock().unwrap().push((1, x)));
    std::thread::sleep(Duration::from_millis(30));
    release(&held); // completes after its deadline: a miss
    let start = Instant::now();
    while results.lock().unwrap().len() < 2 {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::yield_now();
    }
    let r = results.lock().unwrap();
    assert!(
        r.iter()
            .any(|(o, x)| *o == 1 && matches!(x, Err(IoError::DeadlineMissed)))
    );
    let stats = sched.stats();
    assert_eq!((stats.dropped_late, stats.deadline_misses), (1, 1));
    assert_eq!(
        held.lock().unwrap().len(),
        0,
        "the late read was never issued"
    );
}

#[test]
fn dropping_the_scheduler_cancels_queued_reads() {
    let (sched, held) = gate(1);
    let results: Results = Arc::default();
    for i in 0..4 {
        submit(&sched, &results, i, IoPriority::Normal, None);
    }
    wait_held(&held, 1);
    // Release the in-flight read from another thread once the drop has started.
    let h = Arc::clone(&held);
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        release(&h);
    });
    drop(sched);
    releaser.join().expect("releaser");
    let r = results.lock().unwrap();
    assert_eq!(r.len(), 4, "every callback ran");
    assert_eq!(
        r.iter()
            .filter(|(_, x)| matches!(x, Err(IoError::Cancelled)))
            .count(),
        3
    );
}

fn test_file(len: usize) -> (tempfile::TempDir, std::path::PathBuf, Vec<u8>) {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("data.bin");
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let bytes: Vec<u8> = (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    std::fs::write(&path, &bytes).expect("write");
    (dir, path, bytes)
}

#[test]
fn thread_backend_reads_exact_ranges_buffered_and_unbuffered() {
    let (_dir, path, bytes) = test_file(3 * 1024 * 1024 + 123);
    for unbuffered in [false, true] {
        let sched = IoScheduler::with_threads(4, unbuffered);
        let file = sched.open(&path).expect("open");
        assert_eq!(file.size(), bytes.len() as u64);
        let (sender, receiver) = mpsc::channel();
        let ranges: Vec<(u64, u64)> = (0..200u64)
            .map(|i| {
                let offset = (i * 15_731) % (bytes.len() as u64 - 70_000);
                (offset, 1 + (i * 977) % 65_536)
            })
            .collect();
        for (k, (offset, len)) in ranges.iter().enumerate() {
            let sender = sender.clone();
            let priority = IoPriority::ALL[k % 4];
            sched.read(
                ReadRequest::new(Arc::clone(&file), *offset, *len, priority),
                move |r| {
                    let _ = sender.send((k, r));
                },
            );
        }
        drop(sender);
        let mut seen = 0;
        for (k, r) in receiver {
            let (offset, len) = ranges[k];
            let data = r.expect("read");
            assert_eq!(
                data.bytes,
                bytes[offset as usize..(offset + len) as usize],
                "range {k} (unbuffered {unbuffered})"
            );
            seen += 1;
        }
        assert_eq!(seen, ranges.len());
        let stats = sched.stats();
        assert!(stats.peak_in_flight <= 4);
        assert_eq!(stats.completed, 200);
        // The very end of a file whose size is not a sector multiple (unbuffered: the aligned
        // span runs past the end).
        let tail = ReadRequest::new(
            Arc::clone(&file),
            bytes.len() as u64 - 5_000,
            5_000,
            IoPriority::Normal,
        );
        let data = sched.read_blocking(tail).expect("tail");
        assert_eq!(
            data.bytes,
            bytes[bytes.len() - 5_000..],
            "tail (unbuffered {unbuffered})"
        );
        // Reading past the end is an error, not a short read.
        let past = ReadRequest::new(
            Arc::clone(&file),
            bytes.len() as u64 - 10,
            20,
            IoPriority::Normal,
        );
        assert!(matches!(
            sched.read_blocking(past),
            Err(IoError::Read { .. })
        ));
    }
}
