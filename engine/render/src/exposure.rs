//! Exposure and tonemapping (M6.8, lighting-and-shadows.md).
//!
//! **Auto exposure:** each frame the GPU bins the scene color's luminance (divided by the
//! exposure it was written with) into a histogram of [`HISTOGRAM_BINS`] bins over
//! `log2` nits from [`HISTOGRAM_MIN_LOG2`] to [`HISTOGRAM_MAX_LOG2`], with the sum of each pixel's
//! position inside its bin, so the mean is exact rather than quantized. The renderer reads it back
//! a few frames later ([`AutoExposure::target`]): the mean log luminance of the pixels between the
//! `low` and `high` percentiles is the scene's average, and the exposure maps it to middle grey
//! (0.18, times `2^compensation`), within `min_ev100..=max_ev100`. The exposure then adapts
//! towards it ([`AutoExposure::adapt`]) by a fixed fraction per frame, faster brightening than
//! darkening; the first measurement is taken as it is.
//!
//! **Tonemapping** ([`Tonemapper`]): AgX (Sobotka's, with the polynomial fit of the log
//! encoding's contrast curve used by Blender and three.js) or ACES (Hill's fit of the RRT and
//! sRGB ODT), then sRGB encoding, in the resolve pass. [`tonemap`] is the CPU reference of the
//! shader. `None` clamps (the renderer's default, which GPU tests read colours through).
//!
//! **HDR tone curves** (M6.12, [`hdr_tonemap`]): on an HDR display AgX and ACES keep their shape
//! but reach the display's peak instead of paper white: `peak · T(c / s)`, the curve's white
//! raised to the peak and its input scaled by `s` ([`hdr_curve_scale`]) so that middle grey lands
//! where the SDR curve puts it, at the same nits. In log-log the curve moves up and right, and the
//! extra headroom holds `log2 s` more stops of highlights. With the peak at paper white it is the
//! SDR curve. `None` keeps the plain display mapping ([`display_nits`]).

use crate::lighting::exposure_from_ev100;

/// Histogram bins and their range in `log2` of luminance (nits).
pub const HISTOGRAM_BINS: u32 = 128;
pub const HISTOGRAM_MIN_LOG2: f32 = -12.0;
pub const HISTOGRAM_MAX_LOG2: f32 = 20.0;
/// Each pixel adds its position inside its bin, in this many steps, to the bin's sum.
pub const HISTOGRAM_FRACTION: u32 = 1024;

/// Middle grey: what the scene's average luminance is exposed to.
pub const MIDDLE_GREY: f32 = 0.18;

/// How the resolve pass maps pre-exposed linear scene color to the display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tonemapper {
    /// Clamp to [0, 1] (no tone curve).
    #[default]
    None,
    Agx,
    Aces,
}

impl Tonemapper {
    pub fn as_str(self) -> &'static str {
        match self {
            Tonemapper::None => "none",
            Tonemapper::Agx => "agx",
            Tonemapper::Aces => "aces",
        }
    }

    /// The value the shader switches on (`ResolveParams::tonemap`).
    pub fn shader_value(self) -> u32 {
        match self {
            Tonemapper::None => 0,
            Tonemapper::Agx => 1,
            Tonemapper::Aces => 2,
        }
    }
}

impl std::str::FromStr for Tonemapper {
    type Err = String;

    fn from_str(s: &str) -> Result<Tonemapper, String> {
        match s {
            "none" => Ok(Tonemapper::None),
            "agx" => Ok(Tonemapper::Agx),
            "aces" => Ok(Tonemapper::Aces),
            other => Err(format!("tonemapper is agx, aces or none, not '{other}'")),
        }
    }
}

/// The resolve pass's tone curve on linear Rec. 709 `c` (before sRGB encoding): the CPU
/// reference of `tonemap` in `Scene.hlsl`.
pub fn tonemap(kind: Tonemapper, c: [f32; 3]) -> [f32; 3] {
    match kind {
        Tonemapper::None => c.map(|v| v.clamp(0.0, 1.0)),
        Tonemapper::Agx => agx(c),
        Tonemapper::Aces => aces(c),
    }
}

fn mul_rows(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| m[r][0] * v[0] + m[r][1] * v[1] + m[r][2] * v[2])
}

/// AgX: into the AgX working space, a log2 encoding over [−12.47, 4.03] EV around middle grey,
/// the contrast curve, back out, and the display's 2.2 power.
fn agx(c: [f32; 3]) -> [f32; 3] {
    // Rows of the inset matrix (and its inverse).
    const INSET: [[f32; 3]; 3] = [
        [0.842_479_06, 0.078_433_6, 0.079_223_745],
        [0.042_328_242, 0.878_468_6, 0.079_166_13],
        [0.042_375_654, 0.078_433_6, 0.879_143],
    ];
    const OUTSET: [[f32; 3]; 3] = [
        [1.196_879, -0.098_020_88, -0.099_029_74],
        [-0.052_896_85, 1.151_903_1, -0.098_961_18],
        [-0.052_971_635, -0.098_043_45, 1.151_073_7],
    ];
    const MIN_EV: f32 = -12.473_93;
    const MAX_EV: f32 = 4.026_069;
    let v = mul_rows(&INSET, c.map(|x| x.max(0.0)));
    let v = v.map(|x| {
        let e = x.max(1e-10).log2().clamp(MIN_EV, MAX_EV);
        let x = (e - MIN_EV) / (MAX_EV - MIN_EV);
        let x2 = x * x;
        let x4 = x2 * x2;
        15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x
            - 0.002_32
    });
    mul_rows(&OUTSET, v).map(|x| x.max(0.0).powf(2.2).clamp(0.0, 1.0))
}

/// ACES: Hill's fit (sRGB to the ACES working space, RRT + ODT, back to sRGB).
fn aces(c: [f32; 3]) -> [f32; 3] {
    const INPUT: [[f32; 3]; 3] = [
        [0.59719, 0.35458, 0.04823],
        [0.07600, 0.90834, 0.01566],
        [0.02840, 0.13383, 0.83777],
    ];
    const OUTPUT: [[f32; 3]; 3] = [
        [1.60475, -0.53108, -0.07367],
        [-0.10208, 1.10813, -0.00605],
        [-0.00327, -0.07276, 1.07602],
    ];
    let v = mul_rows(&INPUT, c.map(|x| x.max(0.0)));
    let v = v.map(|x| {
        (x * (x + 0.024_578_6) - 0.000_090_537) / (x * (0.983_729 * x + 0.432_951) + 0.238_081)
    });
    mul_rows(&OUTPUT, v).map(|x| x.clamp(0.0, 1.0))
}

/// What the display gets (M6.8): SDR (sRGB, tonemapped), or HDR through the Windows compositor
/// as scRGB (linear half floats, 1.0 = 80 nits) or HDR10 (PQ, Rec. 2020).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HdrOutput {
    #[default]
    Off,
    ScRgb,
    Hdr10,
}

impl std::str::FromStr for HdrOutput {
    type Err = String;

    fn from_str(s: &str) -> Result<HdrOutput, String> {
        match s {
            "off" => Ok(HdrOutput::Off),
            "scrgb" => Ok(HdrOutput::ScRgb),
            "hdr10" => Ok(HdrOutput::Hdr10),
            other => Err(format!("HDR output is off, scrgb or hdr10, not '{other}'")),
        }
    }
}

impl HdrOutput {
    pub fn as_str(self) -> &'static str {
        match self {
            HdrOutput::Off => "off",
            HdrOutput::ScRgb => "scrgb",
            HdrOutput::Hdr10 => "hdr10",
        }
    }
}

/// The display output (`GpuPresenter::set_output`): the mode, the luminance of SDR white (and
/// of middle grey's 0.18 times it) and the display's peak, in nits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayOutput {
    pub mode: HdrOutput,
    pub paper_white: f32,
    pub peak: f32,
}

impl Default for DisplayOutput {
    fn default() -> DisplayOutput {
        DisplayOutput {
            mode: HdrOutput::Off,
            paper_white: 200.0,
            peak: 1000.0,
        }
    }
}

/// scRGB's 1.0 in nits.
pub const SCRGB_NITS: f32 = 80.0;

/// HDR display mapping of pre-exposed linear `c` (the CPU reference of `display_nits` in
/// `Scene.hlsl`): 1.0 at paper white, luminance above it rolled off smoothly towards the peak
/// (`paper + (peak − paper)(1 − e^{−(L − paper)/(peak − paper)})`), colours scaled with it.
pub fn display_nits(c: [f32; 3], output: &DisplayOutput) -> [f32; 3] {
    let nits = c.map(|v| v.max(0.0) * output.paper_white);
    let l = 0.2126 * nits[0] + 0.7152 * nits[1] + 0.0722 * nits[2];
    let (paper, peak) = (
        output.paper_white,
        output.peak.max(output.paper_white + 1.0),
    );
    if l <= paper {
        return nits;
    }
    let range = peak - paper;
    let mapped = paper + range * (1.0 - (-(l - paper) / range).exp());
    nits.map(|v| v * mapped / l)
}

/// The input scale `s` of the HDR tone curve `peak · T(c / s)` (M6.12): the one that keeps middle
/// grey's luminance where the SDR curve puts it, `peak · T(g / s) = paper · T(g)`. 1 without a
/// tone curve or headroom. Found by bisection on `log2 s` (the curves increase with their input).
pub fn hdr_curve_scale(kind: Tonemapper, output: &DisplayOutput) -> f32 {
    let ratio = output.peak / output.paper_white;
    if kind == Tonemapper::None || ratio.is_nan() || ratio <= 1.0 + 1e-4 {
        return 1.0;
    }
    let luminance = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let target = luminance(tonemap(kind, [MIDDLE_GREY; 3])) / ratio;
    let (mut lo, mut hi) = (0.0f32, 24.0f32);
    for _ in 0..48 {
        let mid = 0.5 * (lo + hi);
        let grey = luminance(tonemap(kind, [MIDDLE_GREY / mid.exp2(); 3]));
        if grey > target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    (0.5 * (lo + hi)).exp2()
}

/// What an HDR display gets for pre-exposed linear `c`, in nits (M6.12; the CPU reference of the
/// resolve pass in HDR modes): the tone curve shaped to the peak, `peak · T(c / s)` with `s` from
/// [`hdr_curve_scale`], or the plain display mapping ([`display_nits`]) without a tone curve.
pub fn hdr_tonemap(kind: Tonemapper, c: [f32; 3], output: &DisplayOutput) -> [f32; 3] {
    if kind == Tonemapper::None {
        return display_nits(c, output);
    }
    let scale = hdr_curve_scale(kind, output);
    let peak = output.peak.max(output.paper_white);
    tonemap(kind, c.map(|v| v / scale)).map(|v| v * peak)
}

/// Rows of the Rec. 709 to Rec. 2020 primaries conversion (linear).
pub const REC709_TO_REC2020: [[f32; 3]; 3] = [
    [0.627_404, 0.329_283, 0.043_313],
    [0.069_097, 0.919_540, 0.011_362],
    [0.016_391, 0.088_013, 0.895_595],
];

/// SMPTE ST 2084 (PQ): nits to the signal in [0, 1].
pub fn pq_encode(nits: f32) -> f32 {
    const M1: f32 = 0.159_301_76;
    const M2: f32 = 78.843_75;
    const C1: f32 = 0.835_937_5;
    const C2: f32 = 18.851_563;
    const C3: f32 = 18.687_5;
    let y = (nits / 10_000.0).clamp(0.0, 1.0).powf(M1);
    ((C1 + C2 * y) / (1.0 + C3 * y)).powf(M2)
}

/// Auto exposure settings (`Scene::auto_exposure`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutoExposure {
    /// The exposure stays within these EV100s (darker scenes: lower EV, brighter exposure).
    pub min_ev100: f32,
    pub max_ev100: f32,
    /// EV added to the exposure (positive: brighter).
    pub compensation: f32,
    /// The pixels between these fractions of the histogram (darkest first) set the average.
    pub low: f32,
    pub high: f32,
    /// Fraction of the remaining difference in EV closed per frame, brightening and darkening.
    pub speed_up: f32,
    pub speed_down: f32,
}

impl Default for AutoExposure {
    fn default() -> AutoExposure {
        AutoExposure {
            min_ev100: -4.0,
            max_ev100: 20.0,
            compensation: 0.0,
            low: 0.5,
            high: 0.95,
            // About 1.5 s and 3 s to close most of a step at 60 frames per second.
            speed_up: 0.05,
            speed_down: 0.025,
        }
    }
}

/// The EV100 of an exposure multiplier ([`exposure_from_ev100`]'s inverse).
pub fn ev100_from_exposure(exposure: f32) -> f32 {
    (1.0 / (1.2 * exposure.max(1e-30))).log2()
}

impl AutoExposure {
    /// Whether the values are usable: finite, `min ≤ max`, `0 ≤ low < high ≤ 1`, speeds in
    /// (0, 1].
    pub fn is_valid(&self) -> bool {
        [self.min_ev100, self.max_ev100, self.compensation]
            .iter()
            .all(|v| v.is_finite())
            && self.min_ev100 <= self.max_ev100
            && (0.0..1.0).contains(&self.low)
            && self.low < self.high
            && self.high <= 1.0
            && self.speed_up > 0.0
            && self.speed_up <= 1.0
            && self.speed_down > 0.0
            && self.speed_down <= 1.0
    }

    /// The scene's average luminance (nits) from a histogram (counts, then each bin's sum of
    /// in-bin positions), if it holds any pixels.
    pub fn average_luminance(&self, counts: &[u32], sums: &[u32]) -> Option<f32> {
        let total: u64 = counts.iter().map(|&c| u64::from(c)).sum();
        if total == 0 {
            return None;
        }
        let (lo, hi) = (
            self.low as f64 * total as f64,
            self.high as f64 * total as f64,
        );
        let width = f64::from(HISTOGRAM_MAX_LOG2 - HISTOGRAM_MIN_LOG2) / f64::from(HISTOGRAM_BINS);
        let (mut below, mut weight, mut log_sum) = (0.0f64, 0.0f64, 0.0f64);
        for (bin, (&count, &sum)) in counts.iter().zip(sums).enumerate() {
            if count == 0 {
                continue;
            }
            let n = f64::from(count);
            // The part of this bin's pixels inside the percentile window.
            let inside = ((below + n).min(hi) - below.max(lo)).max(0.0);
            below += n;
            if inside > 0.0 {
                let position = f64::from(sum) / (n * f64::from(HISTOGRAM_FRACTION));
                let log2 = f64::from(HISTOGRAM_MIN_LOG2) + (bin as f64 + position) * width;
                weight += inside;
                log_sum += inside * log2;
            }
        }
        (weight > 0.0).then(|| (log_sum / weight).exp2() as f32)
    }

    /// The exposure that maps `average` nits to middle grey, compensated and clamped.
    pub fn target(&self, average: f32) -> f32 {
        let exposure = MIDDLE_GREY * self.compensation.exp2() / average.max(1e-12);
        let ev = ev100_from_exposure(exposure).clamp(self.min_ev100, self.max_ev100);
        exposure_from_ev100(ev)
    }

    /// One frame of adaptation from `current` towards `target` (exposure multipliers), in EV.
    pub fn adapt(&self, current: f32, target: f32) -> f32 {
        let (now, goal) = (ev100_from_exposure(current), ev100_from_exposure(target));
        // A lower EV is a brighter exposure.
        let speed = if goal < now {
            self.speed_up
        } else {
            self.speed_down
        };
        exposure_from_ev100(now + (goal - now) * speed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A histogram of `pixels` at luminance `l` each (as the shader bins them).
    fn histogram(samples: &[(f32, u32)]) -> (Vec<u32>, Vec<u32>) {
        let mut counts = vec![0u32; HISTOGRAM_BINS as usize];
        let mut sums = vec![0u32; HISTOGRAM_BINS as usize];
        for &(l, n) in samples {
            let t = (l.log2() - HISTOGRAM_MIN_LOG2) / (HISTOGRAM_MAX_LOG2 - HISTOGRAM_MIN_LOG2)
                * HISTOGRAM_BINS as f32;
            let bin = (t.floor() as i64).clamp(0, i64::from(HISTOGRAM_BINS) - 1) as usize;
            let position = (t - bin as f32).clamp(0.0, 1.0);
            counts[bin] += n;
            sums[bin] += n * (position * HISTOGRAM_FRACTION as f32) as u32;
        }
        (counts, sums)
    }

    #[test]
    fn a_uniform_scene_is_exposed_to_middle_grey() {
        let auto = AutoExposure::default();
        let (counts, sums) = histogram(&[(1234.0, 1000)]);
        let average = auto.average_luminance(&counts, &sums).expect("pixels");
        assert!((average / 1234.0 - 1.0).abs() < 2e-3, "{average}");
        let exposure = auto.target(average);
        assert!((exposure * 1234.0 / MIDDLE_GREY - 1.0).abs() < 3e-3);
        // Compensation brightens by its EV; the clamp holds the EV range.
        let brighter = AutoExposure {
            compensation: 1.0,
            ..auto
        }
        .target(average);
        assert!((brighter / exposure - 2.0).abs() < 1e-3);
        let dark = auto.target(1e-6);
        assert!((ev100_from_exposure(dark) - auto.min_ev100).abs() < 1e-4);
        assert_eq!(auto.average_luminance(&[0; 128], &[0; 128]), None);
    }

    #[test]
    fn percentiles_ignore_the_extremes() {
        let auto = AutoExposure {
            low: 0.1,
            high: 0.9,
            ..AutoExposure::default()
        };
        // 5% black, 5% a blinding sun: the average is the middle 80%'s.
        let (counts, sums) = histogram(&[(0.0001, 50), (100.0, 900), (1e6, 50)]);
        let average = auto.average_luminance(&counts, &sums).expect("pixels");
        assert!((average / 100.0 - 1.0).abs() < 2e-3, "{average}");
    }

    #[test]
    fn adaptation_closes_the_gap_faster_when_brightening() {
        let auto = AutoExposure::default();
        let (a, b) = (exposure_from_ev100(10.0), exposure_from_ev100(14.0));
        let darker = ev100_from_exposure(auto.adapt(a, b));
        let brighter = ev100_from_exposure(auto.adapt(b, a));
        assert!((darker - (10.0 + 4.0 * auto.speed_down)).abs() < 1e-4);
        assert!((brighter - (14.0 - 4.0 * auto.speed_up)).abs() < 1e-4);
        let mut e = a;
        for _ in 0..400 {
            e = auto.adapt(e, b);
        }
        assert!((ev100_from_exposure(e) - 14.0).abs() < 0.01);
    }

    #[test]
    fn hdr_mapping_keeps_sdr_and_rolls_off_to_the_peak() {
        let out = DisplayOutput {
            mode: HdrOutput::Hdr10,
            paper_white: 200.0,
            peak: 1000.0,
        };
        assert_eq!(display_nits([0.5, 0.25, 1.0], &out), [100.0, 50.0, 200.0]);
        let bright = display_nits([100.0; 3], &out);
        assert!(bright[0] <= 1000.0 && bright[0] > 990.0, "{bright:?}");
        let mut last = 0.0;
        for i in 0..100 {
            let v = display_nits([0.05 * 1.1f32.powi(i); 3], &out)[1];
            assert!(v >= last * (1.0 - 1e-4), "{v} after {last}");
            last = v;
        }
        // PQ: 0 → 0, 100 nits → 0.508, 10,000 → 1.
        assert!(pq_encode(0.0) < 1e-6);
        assert!((pq_encode(100.0) - 0.508).abs() < 1e-3);
        assert!((pq_encode(10_000.0) - 1.0).abs() < 1e-5);
        // The primaries conversion keeps white.
        for row in REC709_TO_REC2020 {
            assert!((row.iter().sum::<f32>() - 1.0).abs() < 1e-4);
        }
    }

    #[test]
    fn hdr_tone_curves_keep_middle_grey_and_reach_the_peak() {
        let out = DisplayOutput {
            mode: HdrOutput::ScRgb,
            paper_white: 200.0,
            peak: 1000.0,
        };
        let sdr = DisplayOutput { peak: 200.0, ..out };
        let lum = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        for kind in [Tonemapper::Agx, Tonemapper::Aces] {
            let s = hdr_curve_scale(kind, &out);
            // Two to three stops of extra highlights for five times the headroom.
            assert!((2.0..10.0).contains(&s), "{kind:?}: scale {s}");
            // Middle grey at the SDR curve's nits.
            let grey = lum(hdr_tonemap(kind, [MIDDLE_GREY; 3], &out));
            let grey_sdr = lum(tonemap(kind, [MIDDLE_GREY; 3])) * out.paper_white;
            assert!(
                (grey / grey_sdr - 1.0).abs() < 1e-3,
                "{kind:?}: {grey} vs {grey_sdr}"
            );
            // Monotonic, bounded by the peak, and reaching it.
            let mut last = -1.0f32;
            for i in 0..250 {
                let y = hdr_tonemap(kind, [1e-4 * 1.1f32.powi(i); 3], &out)[1];
                assert!(
                    y >= last - 1e-3 && y <= out.peak,
                    "{kind:?}: {y} after {last}"
                );
                last = y;
            }
            assert!(last > 0.95 * out.peak, "{kind:?}: highlights reach {last}");
            // Highlights the SDR curve has all but flattened still differ.
            let a = hdr_tonemap(kind, [4.0; 3], &out)[1];
            let b = hdr_tonemap(kind, [16.0; 3], &out)[1];
            assert!(b > a * 1.15, "{kind:?}: {a} and {b}");
            // No headroom: the SDR curve at paper white.
            assert_eq!(hdr_curve_scale(kind, &sdr), 1.0);
            let c = [0.7, 0.3, 0.1];
            let expected = tonemap(kind, c).map(|v| v * 200.0);
            assert_eq!(hdr_tonemap(kind, c, &sdr), expected);
        }
        // No tone curve: the display mapping.
        assert_eq!(
            hdr_tonemap(Tonemapper::None, [3.0, 1.0, 0.2], &out),
            display_nits([3.0, 1.0, 0.2], &out)
        );
    }

    #[test]
    fn tone_curves_are_monotonic_and_bounded() {
        for kind in [Tonemapper::Agx, Tonemapper::Aces] {
            let mut last = -1.0f32;
            for i in 0..200 {
                let x = 1e-4 * 1.1f32.powi(i);
                let y = tonemap(kind, [x; 3])[1];
                assert!(
                    y >= last - 1e-6 && (0.0..=1.0).contains(&y),
                    "{kind:?} {x}: {y}"
                );
                last = y;
            }
            assert!(
                tonemap(kind, [0.0; 3])[0] < 0.01,
                "{kind:?}: black stays black"
            );
            assert!(
                tonemap(kind, [1000.0; 3])[0] > 0.95,
                "{kind:?}: highlights reach white"
            );
            // Middle grey lands mid-range.
            let grey = tonemap(kind, [MIDDLE_GREY; 3])[1];
            assert!((0.1..0.35).contains(&grey), "{kind:?}: {grey}");
        }
        assert_eq!(tonemap(Tonemapper::None, [2.0, 0.5, -1.0]), [1.0, 0.5, 0.0]);
        assert_eq!("agx".parse::<Tonemapper>(), Ok(Tonemapper::Agx));
        assert_eq!("hdr10".parse::<HdrOutput>(), Ok(HdrOutput::Hdr10));
        assert!("filmic".parse::<Tonemapper>().is_err());
    }
}
