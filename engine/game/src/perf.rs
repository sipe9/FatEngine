//! `--perf-report`: CPU frame times and per-pass GPU timings of a run as JSON (TESTING.md →
//! Performance gate; aggregated across runs by `fe perf`).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

/// Frames at the start of a run that are not measured (shader/pipeline warm-up, first
/// allocations, window activation).
pub(crate) const WARMUP_FRAMES: u64 = 120;
/// Frames left out at the start of each frame label's samples (`gpu_pass_ms_by_label`).
pub(crate) const LABEL_SKIP_FRAMES: usize = 60;
/// Perf report format identifier.
pub(crate) const FORMAT: &str = "fe.perf";
pub(crate) const VERSION: u32 = 1;

/// Samples of one run, after warm-up.
#[derive(Debug, Default)]
pub(crate) struct PerfRecorder {
    frames: u64,
    last_present: Option<Instant>,
    cpu_ms: Vec<f64>,
    interval_ms: Vec<f64>,
    streaming: Option<StreamingSamples>,
    vt_streaming: Option<VtSamples>,
}

/// Virtual texture streaming over a run (after warm-up, M5.6): runs of frames whose read-back
/// feedback found requested tiles missing (judged when read back, so a frame whose tiles
/// landed before its readback counts as caught up), and the counters.
#[derive(Debug, Default)]
struct VtSamples {
    catchups: Vec<(u32, f64)>,
    open: Option<(u32, Instant)>,
    behind_frames: u64,
    last: fe_render::vtex_stream::VtStats,
    start: Option<fe_render::vtex_stream::VtStats>,
}

/// Virtual geometry streaming over a run (after warm-up): how long it stays behind the camera.
#[derive(Debug, Default)]
struct StreamingSamples {
    /// Stand-in stretches so far, closed ones only: (frames, milliseconds).
    catchups: Vec<(u32, f64)>,
    /// The open stretch: its frames and when it started.
    open: Option<(u32, Instant)>,
    stand_in_frames: u64,
    /// The latest counters.
    last: fe_render::vgeo_stream::StreamStats,
    /// Counters at the end of warm-up (loads during the run are the difference).
    start: Option<fe_render::vgeo_stream::StreamStats>,
}

/// Summary statistics of a sample set (milliseconds).
pub(crate) fn summarize(values: &[f64]) -> serde_json::Value {
    if values.is_empty() {
        return serde_json::json!({ "samples": 0 });
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let at = |p: f64| sorted[((sorted.len() - 1) as f64 * p).round() as usize];
    serde_json::json!({
        "samples": sorted.len(),
        "mean": sorted.iter().sum::<f64>() / sorted.len() as f64,
        "median": at(0.5),
        "p95": at(0.95),
        "min": sorted[0],
        "max": sorted[sorted.len() - 1],
    })
}

impl PerfRecorder {
    /// Records one presented frame (CPU time from frame start to present done).
    /// Records a presented frame: `cpu` is its CPU work (without pacing sleep or waits for the
    /// GPU).
    pub(crate) fn record(&mut self, cpu: Duration, presented: Instant) {
        self.frames += 1;
        let last = self.last_present.replace(presented);
        if self.frames <= WARMUP_FRAMES {
            return;
        }
        self.cpu_ms.push(cpu.as_secs_f64() * 1000.0);
        if let Some(last) = last {
            self.interval_ms
                .push((presented - last).as_secs_f64() * 1000.0);
        }
    }

    /// Records the streaming counters after a presented frame. Each frame reads back the page
    /// requests of an earlier one; a run of read-back frames that drew coarser stand-ins
    /// (`StreamStats::stand_ins`: pages not resident when they rendered) is one *catch-up*.
    /// The report gives their lengths in frames and milliseconds, the measure of how fast
    /// streaming follows a camera cut (virtual-geometry.md: performance targets). Scenes
    /// without streamed pages record nothing.
    pub(crate) fn record_streaming(
        &mut self,
        stats: &fe_render::vgeo_stream::StreamStats,
        presented: Instant,
    ) {
        if stats.pages == 0 || self.frames <= WARMUP_FRAMES {
            return;
        }
        let s = self.streaming.get_or_insert_with(StreamingSamples::default);
        s.start.get_or_insert(*stats);
        s.last = *stats;
        if stats.stand_ins == 0 {
            if let Some((frames, since)) = s.open.take() {
                s.catchups
                    .push((frames, (presented - since).as_secs_f64() * 1000.0));
            }
        } else {
            s.stand_in_frames += 1;
            match &mut s.open {
                Some((frames, _)) => *frames += 1,
                None => s.open = Some((1, presented)),
            }
        }
    }

    /// Records the virtual texture streaming counters after a presented frame (scenes without
    /// virtual textures record nothing).
    pub(crate) fn record_vt_streaming(
        &mut self,
        stats: &fe_render::vtex_stream::VtStats,
        presented: Instant,
    ) {
        if stats.tiles == 0 || self.frames <= WARMUP_FRAMES {
            return;
        }
        let s = self.vt_streaming.get_or_insert_with(VtSamples::default);
        s.start.get_or_insert(*stats);
        s.last = *stats;
        if stats.missing == 0 {
            if let Some((frames, since)) = s.open.take() {
                s.catchups
                    .push((frames, (presented - since).as_secs_f64() * 1000.0));
            }
        } else {
            s.behind_frames += 1;
            match &mut s.open {
                Some((frames, _)) => *frames += 1,
                None => s.open = Some((1, presented)),
            }
        }
    }

    /// The report. GPU samples lag the CPU by the frames in flight; their warm-up share is
    /// dropped the same way.
    pub(crate) fn report(
        &self,
        context: serde_json::Value,
        gpu: Option<serde_json::Value>,
        gpu_samples: &BTreeMap<String, Vec<f64>>,
    ) -> serde_json::Value {
        let sep = fe_render::profiler::LABEL_SEPARATOR;
        let passes: serde_json::Map<String, serde_json::Value> = gpu_samples
            .iter()
            .filter(|(name, _)| !name.contains(sep))
            .map(|(name, samples)| {
                let skip = (WARMUP_FRAMES as usize).min(samples.len());
                ((*name).to_owned(), summarize(&samples[skip..]))
            })
            .collect();
        // Labelled frames (a scripted camera's shots): each label's first frames (the cut, and
        // warm-up for the first) are left out, up to half its samples.
        let mut by_label = serde_json::Map::new();
        for (key, samples) in gpu_samples {
            if let Some((label, pass)) = key.split_once(sep) {
                let skip = LABEL_SKIP_FRAMES.min(samples.len() / 2);
                let entry = by_label
                    .entry(label.to_owned())
                    .or_insert_with(|| serde_json::json!({}));
                entry[pass] = summarize(&samples[skip..]);
            }
        }
        serde_json::json!({
            "format": FORMAT,
            "version": VERSION,
            "context": context,
            "gpu": gpu,
            "warmup_frames": WARMUP_FRAMES,
            "frames": self.frames,
            "cpu_frame_ms": summarize(&self.cpu_ms),
            "frame_interval_ms": summarize(&self.interval_ms),
            "gpu_pass_ms": passes,
            "gpu_pass_ms_by_label": by_label,
            "streaming": self.streaming.as_ref().map(StreamingSamples::report),
            "vt_streaming": self.vt_streaming.as_ref().map(VtSamples::report),
        })
    }
}

impl VtSamples {
    fn report(&self) -> serde_json::Value {
        let frames: Vec<f64> = self.catchups.iter().map(|c| f64::from(c.0)).collect();
        let ms: Vec<f64> = self.catchups.iter().map(|c| c.1).collect();
        let start = self.start.unwrap_or_default();
        serde_json::json!({
            "catchups": self.catchups.len(),
            "catchup_frames": summarize(&frames),
            "catchup_ms": summarize(&ms),
            "behind_frames": self.behind_frames,
            "open_catchup_frames": self.open.map(|o| o.0),
            "tiles": self.last.tiles,
            "slots": self.last.slots,
            "resident": self.last.resident,
            "loads": self.last.loads - start.loads,
            "evictions": self.last.evictions - start.evictions,
            "failures": self.last.failures,
            "dropped": self.last.dropped - start.dropped,
        })
    }
}

impl StreamingSamples {
    fn report(&self) -> serde_json::Value {
        let frames: Vec<f64> = self.catchups.iter().map(|c| f64::from(c.0)).collect();
        let ms: Vec<f64> = self.catchups.iter().map(|c| c.1).collect();
        let start = self.start.unwrap_or_default();
        serde_json::json!({
            "catchups": self.catchups.len(),
            "catchup_frames": summarize(&frames),
            "catchup_ms": summarize(&ms),
            "stand_in_frames": self.stand_in_frames,
            // Still catching up when the run ended.
            "open_catchup_frames": self.open.map(|o| o.0),
            "pages": self.last.pages,
            "slots": self.last.slots,
            "resident": self.last.resident,
            "loads": self.last.loads - start.loads,
            "evictions": self.last.evictions - start.evictions,
            "failures": self.last.failures,
            "dropped": self.last.dropped - start.dropped,
        })
    }
}

/// Writes `report` to `path` (pretty JSON).
pub(crate) fn write(path: &Path, report: &serde_json::Value) -> std::io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = serde_json::to_string_pretty(report).expect("perf report serialization");
    text.push('\n');
    std::fs::write(path, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries() {
        let s = summarize(&[4.0, 1.0, 3.0, 2.0, 100.0]);
        assert_eq!(s["samples"], 5);
        assert_eq!(s["median"], 3.0);
        assert_eq!(s["min"], 1.0);
        assert_eq!(s["max"], 100.0);
        assert_eq!(s["p95"], 100.0);
        assert_eq!(summarize(&[])["samples"], 0);
    }

    #[test]
    fn warmup_frames_are_not_measured() {
        let mut perf = PerfRecorder::default();
        let start = Instant::now();
        for i in 0..(WARMUP_FRAMES + 10) {
            let t = start + Duration::from_millis(i * 16);
            perf.record(Duration::from_millis(2), t + Duration::from_millis(2));
        }
        let gpu = BTreeMap::from([("upload".to_owned(), vec![0.5; WARMUP_FRAMES as usize + 4])]);
        let report = perf.report(serde_json::json!({}), None, &gpu);
        assert_eq!(report["frames"], WARMUP_FRAMES + 10);
        assert_eq!(report["cpu_frame_ms"]["samples"], 10);
        assert_eq!(report["frame_interval_ms"]["samples"], 10);
        assert_eq!(report["gpu_pass_ms"]["upload"]["samples"], 4);
        assert!((report["cpu_frame_ms"]["median"].as_f64().unwrap() - 2.0).abs() < 1e-9);
        assert!(
            report["streaming"].is_null(),
            "no streamed pages, no streaming report"
        );
    }

    #[test]
    fn labelled_frames_get_their_own_pass_statistics() {
        let perf = PerfRecorder::default();
        let gpu = BTreeMap::from([
            ("vsm-mark".to_owned(), vec![0.1; 300]),
            ("static|vsm-mark".to_owned(), vec![0.1; 200]),
            ("dusk|light-cull".to_owned(), vec![0.6; 100]),
        ]);
        let report = perf.report(serde_json::json!({}), None, &gpu);
        assert!(report["gpu_pass_ms"].get("static|vsm-mark").is_none());
        let by_label = &report["gpu_pass_ms_by_label"];
        assert_eq!(
            by_label["static"]["vsm-mark"]["samples"],
            200 - LABEL_SKIP_FRAMES,
            "each label's first frames are left out"
        );
        assert_eq!(
            by_label["dusk"]["light-cull"]["samples"], 50,
            "at most half"
        );
    }

    #[test]
    fn streaming_catchups_are_runs_of_stand_in_frames() {
        use fe_render::vgeo_stream::StreamStats;
        let mut perf = PerfRecorder::default();
        let start = Instant::now();
        let settled = StreamStats {
            pages: 100,
            slots: 50,
            ..StreamStats::default()
        };
        let behind = StreamStats {
            stand_ins: 3,
            ..settled
        };
        // Warm-up (ignored, even unsettled), then: 2 behind, settled, 3 behind, settled,
        // 1 behind until the end.
        let pattern = [false, false, true, false, false, false, true, false];
        let total = WARMUP_FRAMES as usize + pattern.len();
        for i in 0..total {
            let t = start + Duration::from_millis(i as u64 * 10);
            perf.record(Duration::ZERO, t);
            let ok = i < WARMUP_FRAMES as usize || pattern[i - WARMUP_FRAMES as usize];
            perf.record_streaming(if ok { &settled } else { &behind }, t);
        }
        let report = perf.report(serde_json::json!({}), None, &BTreeMap::new());
        let s = &report["streaming"];
        assert_eq!(s["catchups"], 2);
        assert_eq!(s["catchup_frames"]["max"], 3.0);
        assert_eq!(s["catchup_frames"]["min"], 2.0);
        assert_eq!(
            s["catchup_ms"]["max"], 30.0,
            "from the first behind frame to settled"
        );
        assert_eq!(s["stand_in_frames"], 6);
        assert_eq!(s["open_catchup_frames"], 1);
        assert_eq!(s["pages"], 100);
    }
}
