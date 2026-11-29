//! `--perf-report`: CPU frame times and per-pass GPU timings of a run as JSON (TESTING.md →
//! Performance gate; aggregated across runs by `fe perf`).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

/// Frames at the start of a run that are not measured (shader/pipeline warm-up, first
/// allocations, window activation).
pub(crate) const WARMUP_FRAMES: u64 = 120;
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
    pub(crate) fn record(&mut self, frame_start: Instant, presented: Instant) {
        self.frames += 1;
        let last = self.last_present.replace(presented);
        if self.frames <= WARMUP_FRAMES {
            return;
        }
        self.cpu_ms
            .push((presented - frame_start).as_secs_f64() * 1000.0);
        if let Some(last) = last {
            self.interval_ms
                .push((presented - last).as_secs_f64() * 1000.0);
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
        let passes: serde_json::Map<String, serde_json::Value> = gpu_samples
            .iter()
            .map(|(name, samples)| {
                let skip = (WARMUP_FRAMES as usize).min(samples.len());
                ((*name).to_owned(), summarize(&samples[skip..]))
            })
            .collect();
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
    use std::time::Duration;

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
            perf.record(t, t + Duration::from_millis(2));
        }
        let gpu = BTreeMap::from([("upload".to_owned(), vec![0.5; WARMUP_FRAMES as usize + 4])]);
        let report = perf.report(serde_json::json!({}), None, &gpu);
        assert_eq!(report["frames"], WARMUP_FRAMES + 10);
        assert_eq!(report["cpu_frame_ms"]["samples"], 10);
        assert_eq!(report["frame_interval_ms"]["samples"], 10);
        assert_eq!(report["gpu_pass_ms"]["upload"]["samples"], 4);
        assert!((report["cpu_frame_ms"]["median"].as_f64().unwrap() - 2.0).abs() < 1e-9);
    }
}
