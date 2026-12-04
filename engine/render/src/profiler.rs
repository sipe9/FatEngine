//! GPU pass timings from timestamp queries (renderer.md: per-pass GPU timestamps to Tracy and
//! perf JSON). One query range per frame in flight; a frame's results are read when its slot
//! comes around again (the GPU has finished it by then).

use std::collections::{BTreeMap, VecDeque};

use fe_rhi::{QueueKind, Result};
use fe_rhi_d3d12::{CommandList, Device, TimestampPool};

/// Samples kept per pass for the rolling statistics.
const WINDOW: usize = 240;

/// Timing of one pass.
#[derive(Debug, Clone, PartialEq)]
pub struct PassTiming {
    pub name: String,
    pub last_ms: f64,
    pub median_ms: f64,
    pub p95_ms: f64,
    pub samples: usize,
}

#[derive(Debug, Default)]
struct Slot {
    /// (pass name, query index of its begin timestamp); end is index + 1.
    scopes: Vec<(String, u32)>,
    pending: bool,
    /// The frame's label (`Scene::frame_label`, M6.9): recorded samples are also kept under
    /// `label|pass`.
    label: Option<String>,
}

/// The timing of a whole frame (M7.9): from its first pass's start to its last pass's end, so
/// passes the GPU overlaps count once (their own timings each include the overlap).
pub const FRAME_SCOPE: &str = "frame";

/// Separates a frame label from the pass name in [`GpuProfiler::recorded`] keys.
pub const LABEL_SEPARATOR: char = '|';

/// Per-pass GPU timings for frames recorded on the graphics queue.
#[derive(Debug)]
pub struct GpuProfiler {
    pool: TimestampPool,
    frequency: f64,
    max_scopes: u32,
    slots: Vec<Slot>,
    current: usize,
    windows: BTreeMap<String, VecDeque<f64>>,
    /// Every sample since recording started (perf reports), if enabled.
    recorded: Option<BTreeMap<String, Vec<f64>>>,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

impl GpuProfiler {
    pub fn new(device: &Device, frames_in_flight: usize, max_scopes: u32) -> Result<GpuProfiler> {
        let slots = frames_in_flight.max(1);
        let pool = device
            .create_timestamp_pool(slots as u32 * max_scopes * 2, "fe.gpu_profiler.timestamps")?;
        Ok(GpuProfiler {
            pool,
            frequency: device.timestamp_frequency(QueueKind::Graphics)? as f64,
            max_scopes,
            slots: (0..slots).map(|_| Slot::default()).collect(),
            current: 0,
            windows: BTreeMap::new(),
            recorded: None,
        })
    }

    /// Keeps every sample from now on (for `--perf-report`).
    pub fn record_all(&mut self) {
        self.recorded.get_or_insert_with(BTreeMap::new);
    }

    /// Starts frame `slot` (the presenter's frame-in-flight index, whose previous use the GPU
    /// has finished) with the frame's `label`, if any: harvests that slot's previous timings.
    pub fn begin_frame(&mut self, slot: usize, label: Option<&str>) {
        self.current = slot % self.slots.len();
        let base = self.current as u32 * self.max_scopes * 2;
        let slot_state = std::mem::take(&mut self.slots[self.current]);
        if slot_state.pending && !slot_state.scopes.is_empty() {
            let used = slot_state.scopes.len() as u32 * 2;
            let ticks = self.pool.read(base, used);
            // The frame's span, from the first pass's start to the last one's end (`frame`,
            // M7.9): passes that overlap on the GPU count once.
            let first = (0..slot_state.scopes.len()).map(|i| ticks[i * 2]).min();
            let last = (0..slot_state.scopes.len()).map(|i| ticks[i * 2 + 1]).max();
            let span = first.zip(last).map(|(a, b)| b.saturating_sub(a));
            let frame = span.map(|t| (FRAME_SCOPE.to_owned(), t));
            let scopes = slot_state.scopes.iter().enumerate().map(|(i, (name, _))| {
                (name.clone(), ticks[i * 2 + 1].saturating_sub(ticks[i * 2]))
            });
            for (name, t) in scopes.chain(frame) {
                let name = &name;
                let ms = t as f64 * 1000.0 / self.frequency;
                let window = self.windows.entry(name.clone()).or_default();
                if window.len() == WINDOW {
                    window.pop_front();
                }
                window.push_back(ms);
                if let Some(all) = &mut self.recorded {
                    all.entry(name.clone()).or_default().push(ms);
                    if let Some(label) = &slot_state.label {
                        all.entry(format!("{label}{LABEL_SEPARATOR}{name}"))
                            .or_default()
                            .push(ms);
                    }
                }
            }
        }
        self.slots[self.current].label = label.map(str::to_owned);
    }

    /// Opens a timed pass (also a PIX/RenderDoc event). Close it with [`GpuProfiler::end`].
    pub fn begin(&mut self, list: &mut CommandList, name: &str) {
        let slot = &mut self.slots[self.current];
        if slot.scopes.len() as u32 >= self.max_scopes {
            list.begin_event(name);
            return;
        }
        let index = self.current as u32 * self.max_scopes * 2 + slot.scopes.len() as u32 * 2;
        slot.scopes.push((name.to_owned(), index));
        list.begin_event(name);
        list.write_timestamp(&self.pool, index);
    }

    /// Closes the most recently opened pass.
    pub fn end(&mut self, list: &mut CommandList) {
        if let Some(&(_, index)) = self.slots[self.current].scopes.last() {
            list.write_timestamp(&self.pool, index + 1);
        }
        list.end_event();
    }

    /// Resolves this frame's timestamps (record at the end of the frame's last command list).
    pub fn end_frame(&mut self, list: &mut CommandList) {
        let slot = &mut self.slots[self.current];
        if slot.scopes.is_empty() {
            return;
        }
        let base = self.current as u32 * self.max_scopes * 2;
        list.resolve_timestamps(&self.pool, base, slot.scopes.len() as u32 * 2);
        slot.pending = true;
    }

    /// Rolling statistics per pass, by name.
    pub fn timings(&self) -> Vec<PassTiming> {
        self.windows
            .iter()
            .map(|(name, window)| {
                let mut sorted: Vec<f64> = window.iter().copied().collect();
                sorted.sort_by(f64::total_cmp);
                PassTiming {
                    name: name.clone(),
                    last_ms: window.back().copied().unwrap_or(0.0),
                    median_ms: percentile(&sorted, 0.5),
                    p95_ms: percentile(&sorted, 0.95),
                    samples: window.len(),
                }
            })
            .collect()
    }

    /// Every recorded sample per pass (empty unless [`GpuProfiler::record_all`] was called),
    /// and those of labelled frames again under `label|pass`.
    pub fn recorded(&self) -> BTreeMap<String, Vec<f64>> {
        self.recorded.clone().unwrap_or_default()
    }
}
