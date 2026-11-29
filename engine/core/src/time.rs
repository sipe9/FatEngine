//! Tick-based simulation time.
//!
//! Networking rule N3 (docs/features/networking.md): simulation uses the fixed tick as its only
//! time base, never wall-clock time.

/// Index of a fixed simulation step, counted from 0 at simulation start.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tick(pub u64);

impl Tick {
    /// The first tick.
    pub const ZERO: Tick = Tick(0);

    /// The following tick.
    #[must_use]
    pub const fn next(self) -> Tick {
        Tick(self.0 + 1)
    }
}

/// A fixed simulation step rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixedStep {
    rate_hz: u32,
}

impl FixedStep {
    /// Creates a step rate; `None` if `rate_hz` is zero.
    pub const fn new(rate_hz: u32) -> Option<FixedStep> {
        if rate_hz == 0 {
            None
        } else {
            Some(FixedStep { rate_hz })
        }
    }

    /// Steps per second.
    pub const fn rate_hz(self) -> u32 {
        self.rate_hz
    }

    /// Length of one step in seconds.
    pub fn dt(self) -> f64 {
        1.0 / f64::from(self.rate_hz)
    }

    /// Simulated time at the start of `tick`, in seconds.
    pub fn time_at(self, tick: Tick) -> f64 {
        // Computed from the tick index (not accumulated) so it never drifts.
        tick.0 as f64 / f64::from(self.rate_hz)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_rate_is_rejected() {
        assert_eq!(FixedStep::new(0), None);
    }

    #[test]
    fn dt_and_time_are_consistent() {
        let step = FixedStep::new(60).expect("valid rate");
        assert_eq!(step.rate_hz(), 60);
        assert!((step.dt() - 1.0 / 60.0).abs() < 1e-15);
        assert_eq!(step.time_at(Tick(120)), 2.0);
    }

    #[test]
    fn ticks_advance() {
        assert_eq!(Tick::ZERO.next().next(), Tick(2));
    }
}
