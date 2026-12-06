//! `--stability-report` (GI v2 step 0, `docs/research/gi-v2-design.md`): the temporal
//! instability metric of every frame of a run, by tick, as JSON. The renderer measures how much
//! the picture changes by itself, each frame against the previous one reprojected through the
//! motion vectors; `fe gi-stability` runs camera paths (`--camera-path`) with GI on and off and
//! compares.

use std::collections::BTreeMap;

/// Report format identifier.
pub(crate) const FORMAT: &str = "fe.stability";
pub(crate) const VERSION: u32 = 1;

/// One measured frame, as the scene renderer reports it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Sample {
    /// The scene renderer's frame number.
    pub frame: u32,
    /// Mean change per measured pixel, over 0..255 of the tone-mapped value.
    pub change: f64,
    /// Fraction of the pixels measured (the rest were off screen last frame).
    pub measured: f64,
}

/// Frames of one run: which tick each presented frame showed, and the measurements as they
/// arrive (a few frames late).
#[derive(Debug, Default)]
pub(crate) struct StabilityRecorder {
    /// Scene renderer frame → tick, for frames not yet measured.
    ticks: BTreeMap<u32, u64>,
    /// (tick, change, measured), in arrival order.
    frames: Vec<(u64, f64, f64)>,
}

/// Frames waiting for their measurement before they are forgotten (a frame without TAA is
/// never measured).
const PENDING_LIMIT: usize = 64;

impl StabilityRecorder {
    /// The frame `frame` showed tick `tick`.
    pub(crate) fn presented(&mut self, frame: u32, tick: u64) {
        self.ticks.insert(frame, tick);
        while self.ticks.len() > PENDING_LIMIT {
            self.ticks.pop_first();
        }
    }

    /// Measurements that came back.
    pub(crate) fn measured(&mut self, samples: impl IntoIterator<Item = Sample>) {
        for s in samples {
            if let Some(tick) = self.ticks.remove(&s.frame) {
                self.frames.push((tick, s.change, s.measured));
            }
        }
    }

    pub(crate) fn report(&self, context: serde_json::Value) -> serde_json::Value {
        let frames: Vec<serde_json::Value> = self
            .frames
            .iter()
            .map(|&(tick, change, measured)| {
                serde_json::json!({ "tick": tick, "change": change, "measured": measured })
            })
            .collect();
        serde_json::json!({
            "format": FORMAT,
            "version": VERSION,
            "context": context,
            "frames": frames,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(frame: u32, change: f64) -> Sample {
        Sample {
            frame,
            change,
            measured: 1.0,
        }
    }

    #[test]
    fn measurements_are_reported_by_the_tick_their_frame_showed() {
        let mut r = StabilityRecorder::default();
        r.presented(7, 100);
        r.presented(8, 101);
        r.presented(9, 101);
        r.measured([sample(8, 0.5), sample(7, 0.25), sample(42, 9.0)]);
        let report = r.report(serde_json::json!({}));
        assert_eq!(report["format"], FORMAT);
        let frames = report["frames"].as_array().expect("frames");
        assert_eq!(frames.len(), 2, "frame 42 was never presented");
        assert_eq!(frames[0]["tick"], 101);
        assert_eq!(frames[0]["change"], 0.5);
        assert_eq!(frames[1]["tick"], 100);
    }

    #[test]
    fn unmeasured_frames_are_forgotten() {
        let mut r = StabilityRecorder::default();
        for frame in 0..1000 {
            r.presented(frame, u64::from(frame));
        }
        assert_eq!(r.ticks.len(), PENDING_LIMIT);
        r.measured([sample(0, 1.0), sample(999, 1.0)]);
        assert_eq!(r.frames, vec![(999, 1.0, 1.0)]);
    }
}
