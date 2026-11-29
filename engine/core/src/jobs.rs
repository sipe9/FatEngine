//! Job system (docs/features/core.md): a work-stealing thread pool used by every engine system.
//!
//! - **Workers** own a local deque (work-stealing via `crossbeam-deque`) and take work in this
//!   order: High injector → own deque → steal from other workers → Normal → Background.
//!   High-priority work therefore starts at the next job boundary.
//! - **Waiting helps:** a thread waiting for jobs (worker or not) executes queued jobs meanwhile,
//!   so nested waits never deadlock and no thread idles while work exists.
//! - **Scoped jobs** ([`JobSystem::scope`]) may borrow from the caller's stack; the scope
//!   returns only after every job spawned in it finished. [`JobSystem::parallel_for`],
//!   [`JobSystem::parallel_for_mut`] and [`JobGraph`] are built on scopes.
//! - **Panics** in jobs are caught and re-raised in the thread that waits (the scope caller);
//!   the pool stays usable.
//! - No fibers in v1.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_deque::{Injector, Steal, Stealer, Worker};

/// Scheduling class of a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// Frame-critical work; started before anything else at the next job boundary.
    High,
    /// Default.
    Normal,
    /// Streaming decompression, asset processing, anything that may wait.
    Background,
}

impl Priority {
    const fn index(self) -> usize {
        match self {
            Priority::High => 0,
            Priority::Normal => 1,
            Priority::Background => 2,
        }
    }
}

type Task = Box<dyn FnOnce() + Send + 'static>;
type PanicPayload = Box<dyn Any + Send + 'static>;

/// Counts outstanding jobs and keeps the first panic among them.
#[derive(Debug, Default)]
pub struct Counter {
    remaining: AtomicUsize,
    panic: Mutex<Option<PanicPayload>>,
}

impl Counter {
    fn add(&self, n: usize) {
        self.remaining.fetch_add(n, Ordering::AcqRel);
    }

    fn done(&self) {
        self.remaining.fetch_sub(1, Ordering::AcqRel);
    }

    fn record_panic(&self, payload: PanicPayload) {
        let mut slot = self.panic.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            *slot = Some(payload);
        }
    }

    fn take_panic(&self) -> Option<PanicPayload> {
        self.panic
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Whether all counted jobs have finished.
    pub fn is_done(&self) -> bool {
        self.remaining.load(Ordering::Acquire) == 0
    }
}

/// Handle to a detached job spawned with [`JobSystem::spawn`].
#[derive(Debug, Clone)]
pub struct JobHandle {
    counter: Arc<Counter>,
}

impl JobHandle {
    pub fn is_done(&self) -> bool {
        self.counter.is_done()
    }
}

/// Counters for profiling and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct JobStats {
    pub executed: u64,
    pub stolen: u64,
}

#[derive(Debug, Default)]
struct SleepState {
    shutdown: bool,
}

struct Shared {
    id: usize,
    injectors: [Injector<Task>; 3],
    stealers: Vec<Stealer<Task>>,
    /// Jobs queued anywhere and not started yet (sleep decisions).
    pending: AtomicUsize,
    sleepers: AtomicUsize,
    sleep: Mutex<SleepState>,
    wake: Condvar,
    executed: AtomicU64,
    stolen: AtomicU64,
    shutting_down: AtomicBool,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("id", &self.id)
            .field("workers", &self.stealers.len())
            .field("pending", &self.pending.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

thread_local! {
    /// The local deque of the worker running on this thread: (system id, worker index, deque).
    static LOCAL: RefCell<Option<(usize, usize, Worker<Task>)>> = const { RefCell::new(None) };
    /// How many jobs this thread is currently running *inside a wait* (helping), nested.
    static HELP_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Beyond this helping depth a waiting thread only runs its own most recent jobs (LIFO local
/// pops: its own children). Unrestricted stealing while nested would let unrelated work pile
/// up on one stack without bound.
const MAX_HELP_DEPTH: u32 = 8;

/// Idle iterations (half busy-spin, half yield) before a worker parks.
const IDLE_SPINS: u32 = 256;

/// Worker stack size: deep engine jobs (and nested helping) need headroom. Reserved address
/// space, committed on demand.
const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

fn next_system_id() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Shared {
    /// This thread's worker index if it is a worker of this system.
    fn local_index(&self) -> Option<usize> {
        LOCAL.with(|l| {
            l.borrow()
                .as_ref()
                .and_then(|(sys, idx, _)| (*sys == self.id).then_some(*idx))
        })
    }

    fn push(&self, priority: Priority, task: Task) {
        let mut task = Some(task);
        if priority == Priority::Normal {
            LOCAL.with(|l| {
                if let Some((sys, _, deque)) = l.borrow().as_ref()
                    && *sys == self.id
                    && let Some(t) = task.take()
                {
                    deque.push(t);
                }
            });
        }
        if let Some(t) = task {
            self.injectors[priority.index()].push(t);
        }
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self.sleepers.load(Ordering::SeqCst) > 0 {
            // Taking the lock orders us with a worker that is between its final check and
            // its wait, so the notification cannot be lost.
            let _guard = self.sleep.lock().unwrap_or_else(PoisonError::into_inner);
            self.wake.notify_one();
        }
    }

    fn steal_from_injector(&self, priority: Priority) -> Option<Task> {
        let injector = &self.injectors[priority.index()];
        loop {
            let attempt = LOCAL.with(|l| match l.borrow().as_ref() {
                Some((sys, _, deque)) if *sys == self.id => injector.steal_batch_and_pop(deque),
                _ => injector.steal(),
            });
            match attempt {
                Steal::Success(task) => return Some(task),
                Steal::Empty => return None,
                Steal::Retry => {}
            }
        }
    }

    fn steal_from_workers(&self, me: Option<usize>) -> Option<Task> {
        let count = self.stealers.len();
        let start = me.map_or(0, |i| i + 1);
        for offset in 0..count {
            let victim = (start + offset) % count;
            if Some(victim) == me {
                continue;
            }
            loop {
                match self.stealers[victim].steal() {
                    Steal::Success(task) => {
                        self.stolen.fetch_add(1, Ordering::Relaxed);
                        return Some(task);
                    }
                    Steal::Empty => break,
                    Steal::Retry => {}
                }
            }
        }
        None
    }

    fn pop_local(&self) -> Option<Task> {
        LOCAL.with(|l| match l.borrow().as_ref() {
            Some((sys, _, deque)) if *sys == self.id => deque.pop(),
            _ => None,
        })
    }

    fn find_task(&self) -> Option<Task> {
        let me = self.local_index();
        self.steal_from_injector(Priority::High)
            .or_else(|| self.pop_local())
            .or_else(|| self.steal_from_workers(me))
            .or_else(|| self.steal_from_injector(Priority::Normal))
            .or_else(|| self.steal_from_injector(Priority::Background))
    }

    fn execute(&self, task: Task) {
        self.pending.fetch_sub(1, Ordering::SeqCst);
        crate::profile_scope!("job");
        task(); // never unwinds: every queued task catches its own panics
        self.executed.fetch_add(1, Ordering::Relaxed);
    }

    /// Runs one queued job if there is one (worker main loop).
    fn try_run_one(&self) -> bool {
        match self.find_task() {
            Some(task) => {
                self.execute(task);
                true
            }
            None => false,
        }
    }

    /// Runs one job from inside a wait, with bounded nesting (see `MAX_HELP_DEPTH`).
    fn try_help(&self) -> bool {
        let depth = HELP_DEPTH.get();
        let task = if depth < MAX_HELP_DEPTH {
            self.find_task()
        } else {
            self.pop_local()
        };
        match task {
            Some(task) => {
                HELP_DEPTH.set(depth + 1);
                self.execute(task);
                HELP_DEPTH.set(depth);
                true
            }
            None => false,
        }
    }

    /// Blocks until `counter` reaches zero, running other jobs meanwhile.
    fn wait(&self, counter: &Counter) {
        let mut idle_spins = 0u32;
        while !counter.is_done() {
            if self.try_help() {
                idle_spins = 0;
            } else if idle_spins < 64 {
                idle_spins += 1;
                std::hint::spin_loop();
            } else {
                // The remaining jobs run on other threads; back off politely.
                std::thread::yield_now();
            }
        }
    }

    fn worker_loop(&self) {
        loop {
            if self.try_run_one() {
                continue;
            }
            // Spin a little before sleeping: producers usually push again within microseconds,
            // and a sleeping worker costs every push a lock + wake-up syscall.
            let mut found = false;
            for spin in 0..IDLE_SPINS {
                if self.pending.load(Ordering::Relaxed) > 0 && self.try_run_one() {
                    found = true;
                    break;
                }
                if spin < IDLE_SPINS / 2 {
                    std::hint::spin_loop();
                } else {
                    std::thread::yield_now();
                }
            }
            if found {
                continue;
            }
            let guard = self.sleep.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.shutdown {
                return;
            }
            self.sleepers.fetch_add(1, Ordering::SeqCst);
            if self.pending.load(Ordering::SeqCst) == 0 {
                // The timeout is a safety net only; pushes notify sleepers.
                let _ = self
                    .wake
                    .wait_timeout(guard, Duration::from_millis(50))
                    .unwrap_or_else(PoisonError::into_inner);
            }
            self.sleepers.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// A pool of worker threads.
#[derive(Debug)]
pub struct JobSystem {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl JobSystem {
    /// A pool with `workers` threads (at least 1).
    pub fn new(workers: usize) -> JobSystem {
        let workers = workers.max(1);
        let deques: Vec<Worker<Task>> = (0..workers).map(|_| Worker::new_lifo()).collect();
        let shared = Arc::new(Shared {
            id: next_system_id(),
            injectors: [Injector::new(), Injector::new(), Injector::new()],
            stealers: deques.iter().map(Worker::stealer).collect(),
            pending: AtomicUsize::new(0),
            sleepers: AtomicUsize::new(0),
            sleep: Mutex::new(SleepState::default()),
            wake: Condvar::new(),
            executed: AtomicU64::new(0),
            stolen: AtomicU64::new(0),
            shutting_down: AtomicBool::new(false),
        });
        let threads = deques
            .into_iter()
            .enumerate()
            .map(|(index, deque)| {
                let shared = Arc::clone(&shared);
                std::thread::Builder::new()
                    .name(format!("fe-worker-{index}"))
                    .stack_size(WORKER_STACK_BYTES)
                    .spawn(move || {
                        crate::profile::set_thread_name(&format!("fe-worker-{index}"));
                        LOCAL.with(|l| *l.borrow_mut() = Some((shared.id, index, deque)));
                        shared.worker_loop();
                        LOCAL.with(|l| *l.borrow_mut() = None);
                    })
                    .expect("spawn job worker thread")
            })
            .collect();
        JobSystem { shared, threads }
    }

    /// One worker per core, minus `reserved` threads (main, render, I/O), at least 1.
    pub fn with_reserved(reserved: usize) -> JobSystem {
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        JobSystem::new(cores.saturating_sub(reserved).max(1))
    }

    pub fn worker_count(&self) -> usize {
        self.threads.len()
    }

    pub fn stats(&self) -> JobStats {
        JobStats {
            executed: self.shared.executed.load(Ordering::Relaxed),
            stolen: self.shared.stolen.load(Ordering::Relaxed),
        }
    }

    /// Spawns a detached job. A panic in it is kept and re-raised by [`JobSystem::wait`].
    pub fn spawn<F>(&self, priority: Priority, f: F) -> JobHandle
    where
        F: FnOnce() + Send + 'static,
    {
        let counter = Arc::new(Counter::default());
        counter.add(1);
        let task_counter = Arc::clone(&counter);
        self.shared.push(
            priority,
            Box::new(move || {
                if let Err(payload) = panic::catch_unwind(AssertUnwindSafe(f)) {
                    task_counter.record_panic(payload);
                }
                task_counter.done();
            }),
        );
        JobHandle { counter }
    }

    /// Waits for a detached job, running other jobs meanwhile; re-raises its panic.
    pub fn wait(&self, handle: &JobHandle) {
        self.shared.wait(&handle.counter);
        if let Some(payload) = handle.counter.take_panic() {
            panic::resume_unwind(payload);
        }
    }

    /// Runs `op` with a [`Scope`] whose jobs may borrow anything that outlives the call.
    /// Returns after all jobs spawned in the scope finished (also if `op` or a job panicked;
    /// the first panic is then re-raised here).
    pub fn scope<'scope, OP, R>(&self, op: OP) -> R
    where
        OP: FnOnce(&Scope<'scope>) -> R,
    {
        let scope = Scope {
            shared: Arc::clone(&self.shared),
            counter: Arc::new(Counter::default()),
            _invariant: PhantomData,
        };
        let result = panic::catch_unwind(AssertUnwindSafe(|| op(&scope)));
        self.shared.wait(&scope.counter);
        if let Some(payload) = scope.counter.take_panic() {
            panic::resume_unwind(payload);
        }
        match result {
            Ok(value) => value,
            Err(payload) => panic::resume_unwind(payload),
        }
    }

    /// Calls `f(index, item)` for every item, in parallel chunks of `chunk` items.
    pub fn parallel_for<T, F>(&self, items: &[T], chunk: usize, f: F)
    where
        T: Sync,
        F: Fn(usize, &T) + Sync,
    {
        let chunk = chunk.max(1);
        let f = &f;
        self.scope(|s| {
            for (c, part) in items.chunks(chunk).enumerate() {
                s.spawn(move |_| {
                    for (i, item) in part.iter().enumerate() {
                        f(c * chunk + i, item);
                    }
                });
            }
        });
    }

    /// Calls `f(index, item)` for every item with mutable access, in parallel chunks.
    pub fn parallel_for_mut<T, F>(&self, items: &mut [T], chunk: usize, f: F)
    where
        T: Send,
        F: Fn(usize, &mut T) + Sync,
    {
        let chunk = chunk.max(1);
        let f = &f;
        self.scope(|s| {
            for (c, part) in items.chunks_mut(chunk).enumerate() {
                s.spawn(move |_| {
                    for (i, item) in part.iter_mut().enumerate() {
                        f(c * chunk + i, item);
                    }
                });
            }
        });
    }
}

impl Drop for JobSystem {
    fn drop(&mut self) {
        self.shared.shutting_down.store(true, Ordering::SeqCst);
        // Drain remaining work first so detached jobs are not silently dropped.
        while self.shared.try_run_one() {}
        {
            let mut state = self
                .shared
                .sleep
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.shutdown = true;
            self.shared.wake.notify_all();
        }
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// Raw pointer that may cross threads; used only for the scope pointer, whose referent
/// outlives every job of the scope.
struct SendPtr<T>(*const T);

// SAFETY: the pointee is a `Scope`, which is `Sync`; the pointer is only dereferenced while
// the scope is alive (`JobSystem::scope` waits for all jobs before returning).
unsafe impl<T: Sync> Send for SendPtr<T> {}

/// Spawns jobs that may borrow data living at least `'scope`.
#[derive(Debug)]
pub struct Scope<'scope> {
    shared: Arc<Shared>,
    counter: Arc<Counter>,
    /// Invariant in `'scope`, like `std::thread::Scope`.
    _invariant: PhantomData<fn(&'scope ()) -> &'scope ()>,
}

impl<'scope> Scope<'scope> {
    /// Spawns a Normal-priority job in this scope.
    pub fn spawn<F>(&self, f: F)
    where
        F: FnOnce(&Scope<'scope>) + Send + 'scope,
    {
        self.spawn_with_priority(Priority::Normal, f);
    }

    /// Spawns a job with an explicit priority in this scope.
    pub fn spawn_with_priority<F>(&self, priority: Priority, f: F)
    where
        F: FnOnce(&Scope<'scope>) + Send + 'scope,
    {
        self.counter.add(1);
        let counter = Arc::clone(&self.counter);
        let scope = SendPtr(self as *const Scope<'scope>);
        let task: Box<dyn FnOnce() + Send + 'scope> = Box::new(move || {
            let scope = scope;
            // SAFETY: `JobSystem::scope` does not return (so the `Scope` on its stack stays
            // alive) until `counter` reaches zero, which happens only below, after `f`.
            let scope_ref = unsafe { &*scope.0 };
            if let Err(payload) = panic::catch_unwind(AssertUnwindSafe(|| f(scope_ref))) {
                counter.record_panic(payload);
            }
            counter.done();
        });
        // SAFETY: the task may borrow data living `'scope`. The scope call waits until every
        // job finished before returning, so no job outlives those borrows; erasing the
        // lifetime to store the task in the shared queues is therefore sound.
        let task: Task =
            unsafe { std::mem::transmute::<Box<dyn FnOnce() + Send + 'scope>, Task>(task) };
        self.shared.push(priority, task);
    }
}

/// Identifies a node of a [`JobGraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(usize);

type NodeJob<'g> = Box<dyn FnOnce() + Send + 'g>;

/// A dependency graph of jobs. Nodes may only depend on nodes added before them, so graphs are
/// acyclic by construction. Running executes every node after all its dependencies, in
/// parallel where possible. If a node panics, its dependents do not run and the panic is
/// re-raised by [`JobGraph::run`].
#[derive(Default)]
pub struct JobGraph<'g> {
    jobs: Vec<NodeJob<'g>>,
    deps: Vec<Vec<usize>>,
}

impl std::fmt::Debug for JobGraph<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobGraph")
            .field("nodes", &self.jobs.len())
            .field("deps", &self.deps)
            .finish()
    }
}

struct GraphRun<'g> {
    jobs: Vec<Mutex<Option<NodeJob<'g>>>>,
    remaining: Vec<AtomicUsize>,
    dependents: Vec<Vec<usize>>,
}

fn run_node<'s, 'g: 's>(scope: &Scope<'s>, run: &'s GraphRun<'g>, index: usize) {
    let job = run.jobs[index]
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(job) = job {
        job();
    }
    for &dependent in &run.dependents[index] {
        if run.remaining[dependent].fetch_sub(1, Ordering::AcqRel) == 1 {
            scope.spawn(move |s| run_node(s, run, dependent));
        }
    }
}

impl<'g> JobGraph<'g> {
    pub fn new() -> JobGraph<'g> {
        JobGraph {
            jobs: Vec::new(),
            deps: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.jobs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    /// Adds a node that runs after all of `deps`.
    pub fn add<F>(&mut self, deps: &[NodeId], f: F) -> NodeId
    where
        F: FnOnce() + Send + 'g,
    {
        let id = self.jobs.len();
        assert!(
            deps.iter().all(|d| d.0 < id),
            "JobGraph dependencies must be added before their dependents"
        );
        let mut deps: Vec<usize> = deps.iter().map(|d| d.0).collect();
        deps.sort_unstable();
        deps.dedup();
        self.jobs.push(Box::new(f));
        self.deps.push(deps);
        NodeId(id)
    }

    /// Runs the graph on `system` and returns when every node finished.
    pub fn run(self, system: &JobSystem) {
        let count = self.jobs.len();
        let mut dependents = vec![Vec::new(); count];
        for (node, deps) in self.deps.iter().enumerate() {
            for &dep in deps {
                dependents[dep].push(node);
            }
        }
        let run = GraphRun {
            jobs: self.jobs.into_iter().map(|j| Mutex::new(Some(j))).collect(),
            remaining: self
                .deps
                .iter()
                .map(|d| AtomicUsize::new(d.len()))
                .collect(),
            dependents,
        };
        let run = &run;
        system.scope(|s| {
            for (index, deps) in self.deps.iter().enumerate() {
                if deps.is_empty() {
                    s.spawn(move |s| run_node(s, run, index));
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicI64;

    #[test]
    fn detached_jobs_complete_and_stats_count_them() {
        let system = JobSystem::new(4);
        let total = Arc::new(AtomicUsize::new(0));
        let handles: Vec<JobHandle> = (0..1000)
            .map(|_| {
                let total = Arc::clone(&total);
                system.spawn(Priority::Normal, move || {
                    total.fetch_add(1, Ordering::Relaxed);
                })
            })
            .collect();
        for handle in &handles {
            system.wait(handle);
        }
        assert_eq!(total.load(Ordering::Relaxed), 1000);
        // Stats are profiling counters, updated just after a job's completion is signalled,
        // so they may trail a returning wait by a moment.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while system.stats().executed < 1000 && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(system.stats().executed >= 1000);
    }

    #[test]
    fn many_tiny_scoped_jobs() {
        let system = JobSystem::new(8);
        let count = AtomicUsize::new(0);
        system.scope(|s| {
            for _ in 0..100_000 {
                s.spawn(|_| {
                    count.fetch_add(1, Ordering::Relaxed);
                });
            }
        });
        assert_eq!(count.load(Ordering::Relaxed), 100_000);
    }

    #[test]
    fn parallel_for_matches_sequential() {
        let system = JobSystem::new(4);
        let data: Vec<i64> = (0..10_000).collect();
        let sum = AtomicI64::new(0);
        system.parallel_for(&data, 128, |i, v| {
            assert_eq!(i as i64, *v);
            sum.fetch_add(*v, Ordering::Relaxed);
        });
        assert_eq!(sum.load(Ordering::Relaxed), data.iter().sum::<i64>());

        let mut squares = data.clone();
        system.parallel_for_mut(&mut squares, 100, |_, v| *v *= *v);
        assert!(squares.iter().zip(&data).all(|(s, d)| *s == d * d));
    }

    fn fib(system: &JobSystem, n: u64) -> u64 {
        if n < 2 {
            return n;
        }
        let (mut a, mut b) = (0, 0);
        system.scope(|s| {
            s.spawn(|_| a = fib(system, n - 1));
            b = fib(system, n - 2);
        });
        a + b
    }

    #[test]
    fn nested_waits_inside_jobs_do_not_deadlock() {
        // Few workers + deep nesting: only works if waiting threads help.
        let system = JobSystem::new(2);
        assert_eq!(fib(&system, 20), 6765);
    }

    #[test]
    fn panics_are_reraised_and_the_pool_survives() {
        let system = JobSystem::new(2);
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            system.scope(|s| {
                s.spawn(|_| panic!("job failed"));
                s.spawn(|_| {});
            });
        }));
        let payload = result.expect_err("scope must re-raise");
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"job failed"));

        let handle = system.spawn(Priority::Normal, || panic!("detached failed"));
        assert!(panic::catch_unwind(AssertUnwindSafe(|| system.wait(&handle))).is_err());

        let ok = AtomicUsize::new(0);
        system.scope(|s| {
            s.spawn(|_| {
                ok.fetch_add(1, Ordering::Relaxed);
            });
        });
        assert_eq!(ok.load(Ordering::Relaxed), 1, "pool still works");
    }

    #[test]
    fn high_priority_starts_before_queued_normal_work() {
        let system = JobSystem::new(1);
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let order = Arc::new(Mutex::new(Vec::new()));
        // Occupy the only worker until everything is queued.
        let blocker = {
            let gate = Arc::clone(&gate);
            system.spawn(Priority::Normal, move || {
                let (lock, cv) = &*gate;
                let mut open = lock.lock().expect("gate");
                while !*open {
                    open = cv.wait(open).expect("gate");
                }
            })
        };
        std::thread::sleep(Duration::from_millis(20)); // let the worker pick the blocker
        let mut handles = Vec::new();
        for i in 0..5 {
            let order = Arc::clone(&order);
            handles.push(system.spawn(Priority::Normal, move || {
                order.lock().expect("order").push(format!("n{i}"));
            }));
        }
        {
            let order = Arc::clone(&order);
            handles.push(system.spawn(Priority::High, move || {
                order.lock().expect("order").push("high".to_owned());
            }));
        }
        {
            let (lock, cv) = &*gate;
            *lock.lock().expect("gate") = true;
            cv.notify_all();
        }
        // Wait without helping (from this non-worker thread) so the worker decides the order.
        while !handles.iter().all(JobHandle::is_done) || !blocker.is_done() {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(order.lock().expect("order")[0], "high");
    }

    #[test]
    fn graph_respects_dependencies() {
        let system = JobSystem::new(4);
        let log = Mutex::new(Vec::new());
        let mut graph = JobGraph::new();
        let a = graph.add(&[], || log.lock().expect("log").push('a'));
        let b = graph.add(&[a], || log.lock().expect("log").push('b'));
        let c = graph.add(&[a], || log.lock().expect("log").push('c'));
        graph.add(&[b, c], || log.lock().expect("log").push('d'));
        graph.run(&system);
        let log = log.into_inner().expect("log");
        let pos = |ch| log.iter().position(|x| *x == ch).expect("ran");
        assert_eq!(log.len(), 4);
        assert!(pos('a') < pos('b') && pos('a') < pos('c'));
        assert!(pos('b') < pos('d') && pos('c') < pos('d'));
    }

    #[test]
    fn random_graphs_never_run_a_node_before_its_dependencies() {
        let system = JobSystem::new(8);
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..20 {
            let nodes = 300;
            let done: Vec<AtomicBool> = (0..nodes).map(|_| AtomicBool::new(false)).collect();
            let violations = AtomicUsize::new(0);
            let mut graph = JobGraph::new();
            let mut ids = Vec::new();
            for n in 0..nodes {
                let deps: Vec<usize> = if n == 0 {
                    Vec::new()
                } else {
                    (0..(next() % 4)).map(|_| (next() as usize) % n).collect()
                };
                let dep_ids: Vec<NodeId> = deps.iter().map(|d| ids[*d]).collect();
                let (done, violations) = (&done, &violations);
                ids.push(graph.add(&dep_ids, move || {
                    if deps.iter().any(|d| !done[*d].load(Ordering::Acquire)) {
                        violations.fetch_add(1, Ordering::Relaxed);
                    }
                    done[n].store(true, Ordering::Release);
                }));
            }
            graph.run(&system);
            assert_eq!(violations.load(Ordering::Relaxed), 0);
            assert!(done.iter().all(|d| d.load(Ordering::Relaxed)));
        }
    }

    #[test]
    fn graph_stops_downstream_of_a_panic() {
        let system = JobSystem::new(2);
        let ran_dependent = AtomicBool::new(false);
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            let mut graph = JobGraph::new();
            let a = graph.add(&[], || panic!("node failed"));
            graph.add(&[a], || ran_dependent.store(true, Ordering::Relaxed));
            graph.run(&system);
        }));
        assert!(result.is_err());
        assert!(!ran_dependent.load(Ordering::Relaxed));
    }

    /// Rough overhead numbers: `cargo test -p fe_core --release -- --ignored --nocapture bench`.
    /// (Tracked criterion benchmarks come with the perf runners, docs/TESTING.md.)
    #[test]
    #[ignore = "benchmark; run explicitly in release"]
    fn bench_job_overhead() {
        let system = JobSystem::with_reserved(1);
        let jobs = 1_000_000;
        let start = std::time::Instant::now();
        let count = AtomicUsize::new(0);
        system.scope(|s| {
            for _ in 0..jobs {
                s.spawn(|_| {
                    count.fetch_add(1, Ordering::Relaxed);
                });
            }
        });
        let elapsed = start.elapsed();
        assert_eq!(count.load(Ordering::Relaxed), jobs);
        println!(
            "{} workers: {jobs} scoped jobs in {:.1} ms ({:.0} ns/job)",
            system.worker_count(),
            elapsed.as_secs_f64() * 1e3,
            elapsed.as_nanos() as f64 / jobs as f64
        );

        let mut data: Vec<u64> = (0..10_000_000).collect();
        let start = std::time::Instant::now();
        system.parallel_for_mut(&mut data, 16_384, |_, v| *v = v.wrapping_mul(2_654_435_761));
        println!(
            "parallel_for_mut over 10M u64: {:.1} ms",
            start.elapsed().as_secs_f64() * 1e3
        );
        println!("stats: {:?}", system.stats());
    }

    #[test]
    fn dropping_the_system_finishes_queued_detached_jobs() {
        let total = Arc::new(AtomicUsize::new(0));
        {
            let system = JobSystem::new(2);
            for _ in 0..100 {
                let total = Arc::clone(&total);
                system.spawn(Priority::Background, move || {
                    total.fetch_add(1, Ordering::Relaxed);
                });
            }
        }
        assert_eq!(total.load(Ordering::Relaxed), 100);
    }
}
