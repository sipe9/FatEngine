//! Async asset loading: reference-counted [`Handle`]s whose loads run as jobs on the engine job
//! system (`fe_core::jobs`).
//!
//! - **Deduplicated:** while any handle to an asset is alive, loading its GUID again returns the
//!   same handle (a cache of weak references). Once every handle is dropped the asset is freed,
//!   and a later load reads it again (also how a failed load is retried).
//! - **Dependencies:** after an asset decodes, the assets it declares
//!   ([`LoadableAsset::dependencies`]) are loaded too, and its handle becomes ready only once they
//!   are. A failed dependency fails its dependents with the chain of GUIDs.
//! - **Never blocking jobs:** completion is callback-driven (a counter per asset), so no job waits
//!   for another. Only callers of [`Handle::wait`] block, never a worker.
//! - **Robust:** a panicking decoder fails its handle instead of leaving waiters hanging.

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use fe_asset::Guid;
use fe_asset::manifest::AssetKind;
use fe_asset::material::MaterialAsset;
use fe_asset::mesh::MeshAsset;
use fe_asset::scene::SceneAsset;
use fe_asset::texture::TextureAsset;
use fe_core::jobs::{JobSystem, Priority};

use crate::asset::{Dependency, LoadableAsset};
use crate::sched::IoPriority;
use crate::source::{AssetSource, Finish};

/// Why an asset could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IoError {
    /// No asset with this GUID (or name) in the source.
    NotFound(String),
    Read {
        origin: String,
        error: String,
    },
    /// The cooked bytes did not decode (stale or foreign data).
    Cooked {
        origin: String,
        error: String,
    },
    /// The GUID names an asset of another kind than requested.
    WrongKind {
        guid: Guid,
        expected: AssetKind,
        found: AssetKind,
    },
    /// A dependency of `guid` failed.
    Dependency {
        guid: Guid,
        error: Box<IoError>,
    },
    /// The source or decoder panicked.
    Panicked {
        guid: Guid,
        message: String,
    },
    /// The source failed in its own way (e.g. cook-on-the-fly).
    Source(String),
    /// The read was cancelled (or its scheduler shut down) before it delivered.
    Cancelled,
    /// A read marked `drop_if_late` was still queued at its deadline.
    DeadlineMissed,
}

impl fmt::Display for IoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IoError::NotFound(what) => write!(f, "asset {what} not found"),
            IoError::Read { origin, error } => write!(f, "cannot read {origin}: {error}"),
            IoError::Cooked { origin, error } => write!(f, "{origin}: {error}"),
            IoError::WrongKind {
                guid,
                expected,
                found,
            } => write!(f, "asset {guid} is a {found:?}, expected a {expected:?}"),
            IoError::Dependency { guid, error } => write!(f, "dependency of {guid}: {error}"),
            IoError::Panicked { guid, message } => {
                write!(f, "loading {guid} panicked: {message}")
            }
            IoError::Source(message) => f.write_str(message),
            IoError::Cancelled => f.write_str("read cancelled"),
            IoError::DeadlineMissed => f.write_str("read dropped: deadline passed while queued"),
        }
    }
}

impl std::error::Error for IoError {}

/// Where a handle's load is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadState {
    /// Reading, decoding, or waiting for dependencies.
    Loading,
    /// The asset and every dependency are loaded.
    Ready,
    Failed,
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".to_owned())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

type Waiter = Box<dyn FnOnce(Result<(), IoError>) + Send>;

enum State<T> {
    Loading(Vec<Waiter>),
    Ready(Arc<T>),
    Failed(IoError),
}

struct Slot<T> {
    guid: Guid,
    state: Mutex<State<T>>,
    done: Condvar,
    /// Dependencies, kept alive as long as this asset is.
    deps: Mutex<Vec<Arc<dyn AnySlot>>>,
}

impl<T> Slot<T> {
    fn new(guid: Guid) -> Slot<T> {
        Slot {
            guid,
            state: Mutex::new(State::Loading(Vec::new())),
            done: Condvar::new(),
            deps: Mutex::new(Vec::new()),
        }
    }

    fn failed(guid: Guid, error: IoError) -> Slot<T> {
        Slot {
            state: Mutex::new(State::Failed(error)),
            ..Slot::new(guid)
        }
    }

    /// Completes the load once (later calls are ignored), then runs the waiters, outside the
    /// lock: they may complete other slots.
    fn complete(&self, result: Result<Arc<T>, IoError>) {
        let outcome = result.as_ref().map(|_| ()).map_err(Clone::clone);
        let waiters = {
            let mut state = lock(&self.state);
            if !matches!(*state, State::Loading(_)) {
                return;
            }
            let new = match result {
                Ok(asset) => State::Ready(asset),
                Err(e) => State::Failed(e),
            };
            match std::mem::replace(&mut *state, new) {
                State::Loading(waiters) => waiters,
                State::Ready(_) | State::Failed(_) => Vec::new(),
            }
        };
        self.done.notify_all();
        for waiter in waiters {
            waiter(outcome.clone());
        }
    }
}

/// A slot of any asset type: what dependents and the cache hold.
trait AnySlot: Send + Sync {
    /// Runs `waiter` when the load completes (immediately, if it has).
    fn on_complete(&self, waiter: Waiter);
    fn kind(&self) -> AssetKind;
    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync>;
}

impl<T: LoadableAsset> AnySlot for Slot<T> {
    fn on_complete(&self, waiter: Waiter) {
        let outcome = {
            let mut state = lock(&self.state);
            match &mut *state {
                State::Loading(waiters) => {
                    waiters.push(waiter);
                    return;
                }
                State::Ready(_) => Ok(()),
                State::Failed(e) => Err(e.clone()),
            }
        };
        waiter(outcome);
    }

    fn kind(&self) -> AssetKind {
        T::KIND
    }

    fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
        self
    }
}

/// A reference-counted handle to an asset being loaded or loaded. Cheap to clone; the asset
/// lives while any handle (or a dependent asset) does.
pub struct Handle<T> {
    slot: Arc<Slot<T>>,
}

impl<T> Clone for Handle<T> {
    fn clone(&self) -> Self {
        Handle {
            slot: Arc::clone(&self.slot),
        }
    }
}

impl<T: LoadableAsset> fmt::Debug for Handle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handle")
            .field("kind", &T::KIND)
            .field("guid", &self.slot.guid)
            .field("state", &self.state())
            .finish()
    }
}

impl<T: LoadableAsset> Handle<T> {
    pub fn guid(&self) -> Guid {
        self.slot.guid
    }

    pub fn state(&self) -> LoadState {
        match &*lock(&self.slot.state) {
            State::Loading(_) => LoadState::Loading,
            State::Ready(_) => LoadState::Ready,
            State::Failed(_) => LoadState::Failed,
        }
    }

    pub fn is_ready(&self) -> bool {
        self.state() == LoadState::Ready
    }

    /// The asset, once it and its dependencies are loaded.
    pub fn get(&self) -> Option<Arc<T>> {
        match &*lock(&self.slot.state) {
            State::Ready(asset) => Some(Arc::clone(asset)),
            State::Loading(_) | State::Failed(_) => None,
        }
    }

    /// Why the load failed, if it did.
    pub fn error(&self) -> Option<IoError> {
        match &*lock(&self.slot.state) {
            State::Failed(e) => Some(e.clone()),
            State::Loading(_) | State::Ready(_) => None,
        }
    }

    /// Blocks until the load completes. Never call it from a job (it would hold a worker).
    pub fn wait(&self) -> Result<Arc<T>, IoError> {
        let mut state = lock(&self.slot.state);
        loop {
            match &*state {
                State::Ready(asset) => return Ok(Arc::clone(asset)),
                State::Failed(e) => return Err(e.clone()),
                State::Loading(_) => {
                    state = self
                        .slot
                        .done
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
    }

    /// [`Handle::wait`] for at most `timeout`; `None` if still loading.
    pub fn wait_timeout(&self, timeout: Duration) -> Option<Result<Arc<T>, IoError>> {
        let state = lock(&self.slot.state);
        let (state, _) = self
            .slot
            .done
            .wait_timeout_while(state, timeout, |s| matches!(s, State::Loading(_)))
            .unwrap_or_else(PoisonError::into_inner);
        match &*state {
            State::Ready(asset) => Some(Ok(Arc::clone(asset))),
            State::Failed(e) => Some(Err(e.clone())),
            State::Loading(_) => None,
        }
    }
}

/// Loader counters since creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LoaderStats {
    /// Calls to [`AssetLoader::load`], dependencies included.
    pub requests: u64,
    /// Requests answered by a live handle.
    pub cache_hits: u64,
    /// Reads from the source.
    pub reads: u64,
    pub bytes: u64,
    pub failed: u64,
}

struct Inner {
    source: Arc<dyn AssetSource>,
    jobs: Arc<JobSystem>,
    cache: Mutex<HashMap<Guid, Weak<dyn AnySlot>>>,
    requests: AtomicU64,
    cache_hits: AtomicU64,
    reads: AtomicU64,
    bytes: AtomicU64,
    failed: AtomicU64,
    inserts: AtomicUsize,
}

impl fmt::Debug for Inner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AssetLoader")
            .field("workers", &self.jobs.worker_count())
            .field("cached", &lock(&self.cache).len())
            .finish_non_exhaustive()
    }
}

/// Loads cooked assets from an [`AssetSource`] on a job system.
#[derive(Debug, Clone)]
pub struct AssetLoader {
    inner: Arc<Inner>,
}

impl AssetLoader {
    pub fn new(source: Arc<dyn AssetSource>, jobs: Arc<JobSystem>) -> AssetLoader {
        AssetLoader {
            inner: Arc::new(Inner {
                source,
                jobs,
                cache: Mutex::new(HashMap::new()),
                requests: AtomicU64::new(0),
                cache_hits: AtomicU64::new(0),
                reads: AtomicU64::new(0),
                bytes: AtomicU64::new(0),
                failed: AtomicU64::new(0),
                inserts: AtomicUsize::new(0),
            }),
        }
    }

    /// Where `guid`'s cooked bytes are stored uncompressed in a file, if they are (see
    /// [`AssetSource::in_place`]).
    pub fn in_place(&self, guid: Guid) -> Option<crate::source::InPlace> {
        self.inner.source.in_place(guid)
    }

    /// Starts loading the asset with `guid` (and its dependencies) and returns its handle at
    /// once; a live handle to it is returned instead if there is one.
    pub fn load<T: LoadableAsset>(&self, guid: Guid) -> Handle<T> {
        Inner::load(&self.inner, guid, IoPriority::Normal)
    }

    /// [`AssetLoader::load`] at an I/O priority (dependencies inherit it). A live handle is
    /// returned as it is, whatever priority it was loaded at.
    pub fn load_with_priority<T: LoadableAsset>(
        &self,
        guid: Guid,
        priority: IoPriority,
    ) -> Handle<T> {
        Inner::load(&self.inner, guid, priority)
    }

    pub fn stats(&self) -> LoaderStats {
        let i = &self.inner;
        LoaderStats {
            requests: i.requests.load(Ordering::Relaxed),
            cache_hits: i.cache_hits.load(Ordering::Relaxed),
            reads: i.reads.load(Ordering::Relaxed),
            bytes: i.bytes.load(Ordering::Relaxed),
            failed: i.failed.load(Ordering::Relaxed),
        }
    }

    /// Forgets `guid`, so the next load reads it from the source again (hot reload of a changed
    /// asset). Handles already given out keep the asset they have. `true` if it was cached.
    pub fn evict(&self, guid: Guid) -> bool {
        lock(&self.inner.cache)
            .remove(&guid)
            .is_some_and(|w| w.strong_count() > 0)
    }

    /// Assets with a live handle (loading, loaded or failed).
    pub fn live_assets(&self) -> usize {
        lock(&self.inner.cache)
            .values()
            .filter(|w| w.strong_count() > 0)
            .count()
    }
}

impl Inner {
    fn load<T: LoadableAsset>(this: &Arc<Inner>, guid: Guid, priority: IoPriority) -> Handle<T> {
        this.requests.fetch_add(1, Ordering::Relaxed);
        let slot = {
            let mut cache = lock(&this.cache);
            if let Some(live) = cache.get(&guid).and_then(Weak::upgrade) {
                this.cache_hits.fetch_add(1, Ordering::Relaxed);
                let found = live.kind();
                return match live.into_any().downcast::<Slot<T>>() {
                    Ok(slot) => Handle { slot },
                    Err(_) => Handle {
                        slot: Arc::new(Slot::failed(
                            guid,
                            IoError::WrongKind {
                                guid,
                                expected: T::KIND,
                                found,
                            },
                        )),
                    },
                };
            }
            let slot = Arc::new(Slot::<T>::new(guid));
            let weak: Weak<dyn AnySlot> = Arc::downgrade(&(Arc::clone(&slot) as Arc<dyn AnySlot>));
            cache.insert(guid, weak);
            // Forget dead entries now and then, so the map stays the size of the live set.
            if this.inserts.fetch_add(1, Ordering::Relaxed) % 256 == 255 {
                cache.retain(|_, w| w.strong_count() > 0);
            }
            slot
        };
        fe_core::stat_add!("io.loads", 1);
        let job_slot = Arc::clone(&slot);
        let inner = Arc::clone(this);
        // Detached: completion is reported through the slot. The first job only starts the
        // read (a scheduler returns at once); decoding runs as a second job when it lands.
        let _ = this.jobs.spawn(Priority::Background, move || {
            let guid = job_slot.guid;
            let (decode_inner, decode_slot) = (Arc::clone(&inner), Arc::clone(&job_slot));
            let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                inner.source.load_async(
                    guid,
                    priority,
                    Box::new(move |finish: Finish| {
                        let jobs = Arc::clone(&decode_inner.jobs);
                        let _ = jobs.spawn(Priority::Background, move || {
                            Inner::run(&decode_inner, &decode_slot, finish, priority);
                        });
                    }),
                );
            }));
            if let Err(payload) = started {
                inner.failed.fetch_add(1, Ordering::Relaxed);
                job_slot.complete(Err(IoError::Panicked {
                    guid,
                    message: panic_message(payload.as_ref()),
                }));
            }
        });
        Handle { slot }
    }

    /// The decode job: finish the read and decode, then wait (by callbacks) for the
    /// dependencies.
    fn run<T: LoadableAsset>(
        this: &Arc<Inner>,
        slot: &Arc<Slot<T>>,
        finish: Finish,
        priority: IoPriority,
    ) {
        fe_core::profile_scope!("load asset");
        let guid = slot.guid;
        let fetched = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            this.fetch::<T>(guid, finish)
        }));
        let asset = match fetched {
            Ok(Ok(asset)) => Arc::new(asset),
            Ok(Err(e)) => {
                this.failed.fetch_add(1, Ordering::Relaxed);
                slot.complete(Err(e));
                return;
            }
            Err(payload) => {
                this.failed.fetch_add(1, Ordering::Relaxed);
                let message = panic_message(payload.as_ref());
                slot.complete(Err(IoError::Panicked { guid, message }));
                return;
            }
        };
        let deps = asset.dependencies();
        if deps.is_empty() {
            slot.complete(Ok(asset));
            return;
        }
        let dep_slots: Vec<Arc<dyn AnySlot>> = deps
            .iter()
            .map(|&d| Inner::load_dependency(this, d, priority))
            .collect();
        *lock(&slot.deps) = dep_slots.clone();
        let remaining = Arc::new(AtomicUsize::new(dep_slots.len()));
        let first_error: Arc<Mutex<Option<IoError>>> = Arc::new(Mutex::new(None));
        for dep in dep_slots {
            let (slot, asset, remaining, first_error) = (
                Arc::clone(slot),
                Arc::clone(&asset),
                Arc::clone(&remaining),
                Arc::clone(&first_error),
            );
            dep.on_complete(Box::new(move |outcome| {
                if let Err(e) = outcome {
                    lock(&first_error).get_or_insert(IoError::Dependency {
                        guid: slot.guid,
                        error: Box::new(e),
                    });
                }
                if remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
                    let error = lock(&first_error).take();
                    slot.complete(match error {
                        Some(e) => Err(e),
                        None => Ok(asset),
                    });
                }
            }));
        }
    }

    fn fetch<T: LoadableAsset>(&self, guid: Guid, finish: Finish) -> Result<T, crate::IoError> {
        let cooked = finish()?;
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.bytes
            .fetch_add(cooked.bytes.len() as u64, Ordering::Relaxed);
        if cooked.kind != T::KIND {
            return Err(IoError::WrongKind {
                guid,
                expected: T::KIND,
                found: cooked.kind,
            });
        }
        T::decode(&cooked.bytes).map_err(|e| IoError::Cooked {
            origin: cooked.origin,
            error: e.to_string(),
        })
    }

    fn load_dependency(
        this: &Arc<Inner>,
        dep: Dependency,
        priority: IoPriority,
    ) -> Arc<dyn AnySlot> {
        match dep {
            Dependency::Scene(g) => Inner::load::<SceneAsset>(this, g, priority).slot,
            Dependency::Mesh(g) => Inner::load::<MeshAsset>(this, g, priority).slot,
            Dependency::Material(g) => Inner::load::<MaterialAsset>(this, g, priority).slot,
            Dependency::Texture(g) => Inner::load::<TextureAsset>(this, g, priority).slot,
        }
    }
}
