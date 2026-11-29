//! Named engine statistics: cheap (relaxed atomics), always on, snapshotted per frame.
//!
//! - **Counters** accumulate during a frame and are reset at [`end_frame`]; the snapshot
//!   reports the value of the last finished frame (e.g. ticks run, events handled).
//! - **Gauges** hold the last value set (e.g. CPU time of the frame, draw commands).
//!
//! ```ignore
//! fe_core::stat_add!("frame.events", events.len() as i64);
//! fe_core::stat_set!("frame.cpu_us", cpu.as_micros() as i64);
//! ```
//!
//! Exposed to agents and tests by the `engine_stats` tool, and later written to perf JSON.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

/// How a statistic behaves across frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Counter,
    Gauge,
}

/// One statistic. Obtain with [`register`] (or the macros, which cache the handle).
#[derive(Debug)]
pub struct Stat {
    pub name: &'static str,
    pub kind: Kind,
    current: AtomicI64,
    last_frame: AtomicI64,
}

impl Stat {
    pub fn add(&self, n: i64) {
        self.current.fetch_add(n, Ordering::Relaxed);
    }

    pub fn set(&self, v: i64) {
        self.current.store(v, Ordering::Relaxed);
    }

    /// Value of the last finished frame.
    pub fn last_frame(&self) -> i64 {
        self.last_frame.load(Ordering::Relaxed)
    }
}

fn registry() -> &'static Mutex<BTreeMap<&'static str, &'static Stat>> {
    static REGISTRY: OnceLock<Mutex<BTreeMap<&'static str, &'static Stat>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Returns the statistic called `name`, creating it on first use. Statistics live for the
/// whole process (they are leaked intentionally; there are few and they are tiny).
///
/// Panics if `name` was registered before with a different kind (a programming error).
pub fn register(name: &'static str, kind: Kind) -> &'static Stat {
    let mut stats = registry().lock().unwrap_or_else(PoisonError::into_inner);
    let stat = *stats.entry(name).or_insert_with(|| {
        Box::leak(Box::new(Stat {
            name,
            kind,
            current: AtomicI64::new(0),
            last_frame: AtomicI64::new(0),
        }))
    });
    assert_eq!(
        stat.kind, kind,
        "statistic '{name}' registered with two kinds"
    );
    stat
}

/// Closes the current frame: counters publish and reset, gauges publish.
pub fn end_frame() {
    let stats = registry().lock().unwrap_or_else(PoisonError::into_inner);
    for stat in stats.values() {
        let value = match stat.kind {
            Kind::Counter => stat.current.swap(0, Ordering::Relaxed),
            Kind::Gauge => stat.current.load(Ordering::Relaxed),
        };
        stat.last_frame.store(value, Ordering::Relaxed);
    }
}

/// `(name, kind, last-frame value)` for every statistic, sorted by name.
pub fn snapshot() -> Vec<(&'static str, Kind, i64)> {
    let stats = registry().lock().unwrap_or_else(PoisonError::into_inner);
    stats
        .values()
        .map(|s| (s.name, s.kind, s.last_frame()))
        .collect()
}

/// Adds to a per-frame counter.
#[macro_export]
macro_rules! stat_add {
    ($name:literal, $n:expr) => {{
        static STAT: ::std::sync::OnceLock<&'static $crate::stats::Stat> =
            ::std::sync::OnceLock::new();
        STAT.get_or_init(|| $crate::stats::register($name, $crate::stats::Kind::Counter))
            .add($n);
    }};
}

/// Sets a gauge.
#[macro_export]
macro_rules! stat_set {
    ($name:literal, $v:expr) => {{
        static STAT: ::std::sync::OnceLock<&'static $crate::stats::Stat> =
            ::std::sync::OnceLock::new();
        STAT.get_or_init(|| $crate::stats::register($name, $crate::stats::Kind::Gauge))
            .set($v);
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(name: &str) -> Option<i64> {
        snapshot()
            .into_iter()
            .find(|(n, _, _)| *n == name)
            .map(|(_, _, v)| v)
    }

    #[test]
    fn counters_reset_per_frame_and_gauges_persist() {
        // Unique names: the registry is process-global and tests run in parallel.
        for _ in 0..3 {
            crate::stat_add!("test.stats.counter", 2);
        }
        crate::stat_set!("test.stats.gauge", 7);
        end_frame();
        assert_eq!(value("test.stats.counter"), Some(6));
        assert_eq!(value("test.stats.gauge"), Some(7));

        end_frame();
        assert_eq!(value("test.stats.counter"), Some(0), "counter reset");
        assert_eq!(value("test.stats.gauge"), Some(7), "gauge kept");
    }

    #[test]
    #[should_panic(expected = "two kinds")]
    fn kind_mismatch_is_a_programming_error() {
        register("test.stats.mismatch", Kind::Counter);
        register("test.stats.mismatch", Kind::Gauge);
    }
}
